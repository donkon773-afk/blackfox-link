//! Правая панель BFCode, 8 вкладок:
//! изменения, файлы (правка, переход к строке, предпросмотр картинок, документов, таблиц и
//! архивов), терминалы, задачи с артефактами, браузер, git с PR и worktree, расширения и «Ещё»
//! (настройки, удалённый доступ, SSH, пресеты, расписание, расход токенов и диска).
//!
//! Всё, что читает диск или запускает git, выполняется в `State::jobs`.

use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use bflink_code::attachments::{
    classify, extract_archive, extract_document_text, list_archive, read_spreadsheet_preview, AttachmentKind,
};
use bflink_code::automation::{
    cleanup_orphan_scratch, cookies_path, disk_usage, list_windows, load_launch_targets, open_external,
    write_launch_template, AppAccessLevel, ScheduleJob, Viewport,
};
use bflink_code::git_ops;
use bflink_code::providers::{EnvPreset, SshProfile};
use bflink_code::session::{EntryKind, TaskStatus};
use bflink_code::util::{decode_text_bytes, fmt_bytes, new_id, sha256_hex};
use bflink_i18n::{tr, trs};
use eframe::egui::{
    self, pos2, text::LayoutJob, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Label, Layout,
    Margin, Rect, RichText, Sense, Stroke, TextFormat, Ui,
};

use super::feed::key;
use super::live::Kind;
use super::parts::{self, Glyph};
use super::{entries, highlight, restore, DockTab, State};
use crate::app::App;
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{mix, muted, pill, primary};

pub fn show(app: &mut App, ui: &mut Ui) {
    let id = egui::Id::unique("bfcode-dock");
    if let Some(tab) = tabs(ui, id, app.code.dock_tab) {
        app.code.dock_tab = tab;
    }
    let now = (app.code.dock_tab, app.code.active_working_dir());
    if app.code.dock_loaded.as_ref() != Some(&now) {
        opened(app, now.0, &now.1);
        app.code.dock_loaded = Some(now);
        motion::reset(ui.ctx(), id);
    }
    // содержимое новой вкладки поднимается на своё место, а не появляется рывком
    let t = motion::enter(ui.ctx(), id, Dur::Base);
    ui.add_space(8.0 + motion::offset(7.0) * (1.0 - t));
    ui.multiply_opacity(t);
    ui.push_id(app.code.dock_tab, |ui| match app.code.dock_tab {
        DockTab::Diff => show_diff(app, ui),
        DockTab::Files => show_files(app, ui),
        DockTab::Terminal => show_terminal(app, ui),
        DockTab::Tasks => show_tasks_artifacts(app, ui),
        DockTab::Browser => show_browser(app, ui),
        DockTab::Git => show_git(app, ui),
        DockTab::Extensions => super::extensions::show(app, ui),
        DockTab::More => show_more(app, ui),
    });
}

/// Вкладку открыли или сменилась папка: заказать то, что она показывает.
fn opened(app: &mut App, tab: DockTab, dir: &Path) {
    match tab {
        DockTab::Diff => app.code.refresh_git(),
        DockTab::Files if app.code.file_list.is_empty() => app.code.refresh_files(),
        DockTab::Git => {
            app.code.refresh_git();
            load_worktrees(app);
        }
        DockTab::Browser => app.code.launch_targets = load_launch_targets(dir),
        DockTab::More => measure_disk(app),
        _ => {}
    }
}

/// Полоса вкладок: восемь значков, подпись есть только у открытой — остальные назовёт
/// подсказка. Так они помещаются в одну строку и в узкой панели.
fn tabs(ui: &mut Ui, id: egui::Id, current: DockTab) -> Option<DockTab> {
    let items = [
        (DockTab::Diff, Glyph::Diff, tr("Изменения")),
        (DockTab::Files, Glyph::Folder, tr("Файлы")),
        (DockTab::Terminal, Glyph::Tool(Kind::Run), tr("Терминал")),
        (DockTab::Tasks, Glyph::Tool(Kind::Plan), tr("Задачи")),
        (DockTab::Browser, Glyph::Tool(Kind::Web), tr("Браузер")),
        (DockTab::Git, Glyph::Tool(Kind::Git), "Git"),
        (DockTab::Extensions, Glyph::Tool(Kind::Link), tr("Расширения")),
        (DockTab::More, Glyph::Sliders, tr("Ещё")),
    ];
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let font = FontId::proportional(12.5);
    let labels: Vec<_> = items
        .iter()
        .map(|(tab, _, text)| {
            let t = motion::toggle(ui.ctx(), id.with(text), *tab == current, Dur::Base);
            (t, ui.painter().layout_no_wrap(text.to_string(), font.clone(), theme::TEXT))
        })
        .collect();
    let text_width: f32 = labels.iter().map(|(t, g)| t * (g.size().x + 8.0)).sum();
    let cell = ((strip.width() - text_width) / items.len() as f32).clamp(20.0, 34.0);
    let mut picked = None;
    let mut x = strip.left();
    for ((tab, glyph, text), (t, galley)) in items.into_iter().zip(labels) {
        let rect = Rect::from_min_size(pos2(x, strip.top()), vec2(cell + t * (galley.size().x + 8.0), strip.height()));
        x = rect.right();
        let r = ui.interact(rect, id.with((text, "tab")), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let r = if tab == current { r } else { r.on_hover_text(text) };
        r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::Tab, ui.is_enabled(), tab == current, text));
        let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(theme::RADIUS_S), theme::BG3.gamma_multiply(t.max(hover * 0.55)));
        let color = mix(mix(theme::TEXT3, theme::TEXT, hover * 0.7), theme::ACCENT, t);
        parts::paint(p, Rect::from_center_size(pos2(rect.left() + cell * 0.5, rect.center().y), vec2(15.0, 15.0)), glyph, color);
        if t > 0.0 {
            let at = pos2(rect.left() + cell - 3.0, rect.center().y - galley.size().y * 0.5);
            p.with_clip_rect(rect).galley_with_override_text_color(at, galley, theme::TEXT.gamma_multiply(t));
        }
        if r.clicked() {
            picked = Some(tab);
        }
    }
    ui.painter().hline(strip.x_range(), strip.bottom() + 4.0, Stroke::new(1.0, theme::LINE));
    picked.filter(|t| *t != current)
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(parts::strong(ui, text, 13.0));
}

/// Кнопка «обновить» с крутящейся дугой, пока идёт опрос.
fn refresh_button(ui: &mut Ui, busy: bool) -> bool {
    if busy {
        ui.allocate_ui_with_layout(vec2(28.0, 26.0), Layout::centered_and_justified(egui::Direction::TopDown), |ui| {
            parts::spinner(ui, 14.0, theme::SIGNAL);
        });
        return false;
    }
    parts::icon_button(ui, Glyph::Refresh, tr("Обновить"), false).clicked()
}

/// Пустое место с пояснением вместо голой строки в углу.
fn empty(ui: &mut Ui, glyph: Glyph, text: &str) {
    ui.add_space((ui.available_height() * 0.18).clamp(16.0, 90.0));
    ui.vertical_centered(|ui| {
        parts::icon(ui, glyph, 26.0, theme::TEXT3.gamma_multiply(0.7));
        ui.add_space(4.0);
        ui.set_max_width(250.0);
        ui.add(Label::new(RichText::new(text).size(13.0).color(theme::TEXT3)).wrap());
    });
}

fn plate<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::BG2)
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

// ------------------------------------------------------------ изменения

/// Разница одного файла.
pub struct FileDiff {
    pub path: String,
    pub body: String,
    pub added: usize,
    pub removed: usize,
    /// Строка файла в списке: раскрытая остаётся раскрытой и после новых правок.
    id: u64,
    /// Содержимое: по нему хранится готовая разметка.
    key: u64,
}

impl FileDiff {
    fn new(path: &str, body: &str) -> Self {
        let stats = bflink_code::diff_stats(body);
        Self {
            path: path.to_string(),
            body: clip_lines(body, 1_500),
            added: stats.added,
            removed: stats.removed,
            id: key(("git-file", path)),
            key: key((path, body)),
        }
    }
}

/// Раскладывает вывод `git diff` по файлам.
pub fn split_diff(diff: &str) -> Vec<FileDiff> {
    let mut starts: Vec<usize> = Vec::new();
    let mut at = 0;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(at);
        }
        at += line.len();
    }
    starts.push(diff.len());
    let mut files: Vec<FileDiff> = starts
        .windows(2)
        .map(|w| {
            let part = &diff[w[0]..w[1]];
            // у удалённого файла новое имя — /dev/null, тогда берём старое
            let name = |mark: &str| {
                part.lines()
                    .take_while(|l| !l.starts_with("@@"))
                    .find_map(|l| l.strip_prefix(mark))
                    .map(|p| p.trim_matches('"'))
                    .filter(|p| *p != "/dev/null")
            };
            let header = part.lines().next().unwrap_or("");
            let path = name("+++ ")
                .or_else(|| name("--- "))
                .and_then(|p| p.split_once('/').map(|(_, p)| p))
                .or_else(|| header.rsplit(" b/").next())
                .unwrap_or(header)
                .trim();
            // заголовок уже показан строкой файла
            let body = part.find("\n@@").map_or(part, |i| &part[i + 1..]);
            FileDiff::new(path, body)
        })
        .collect();
    // файл, часть правок которого уже в индексе, приходит дважды
    for i in 1..files.len() {
        let same = files[..i].iter().filter(|f| f.path == files[i].path).count();
        if same > 0 {
            files[i].id = key(("git-file", &files[i].path, same));
        }
    }
    files
}

fn clip_lines(text: &str, max: usize) -> String {
    match text.match_indices('\n').nth(max) {
        Some((i, _)) => format!("{}\n…", &text[..i]),
        None => text.trim_end().to_string(),
    }
}

enum Restore {
    /// Вернуть файл к последнему коммиту.
    ToCommit(String),
    /// Вернуть ход или файл из контрольной точки; `true` — поверх чужих правок.
    Checkpoint((restore::Target, bool)),
}

fn show_diff(app: &mut App, ui: &mut Ui) {
    let busy = app.code.jobs.busy("git");
    let (added, removed) = app.code.git_files.iter().fold((0, 0), |s, f| (s.0 + f.added, s.1 + f.removed));
    let files = app.code.git_info.files.len();
    let again = std::cell::Cell::new(false);
    parts::split_row(ui, 26.0, |ui| again.set(refresh_button(ui, busy)), |ui| {
        if files > 0 {
            muted(ui, trs(format!("Изменено файлов: {files}")));
        }
        for (n, mark, color) in [(added, '+', theme::OK), (removed, '−', theme::ERR)] {
            if n > 0 {
                ui.label(RichText::new(format!("{mark}{n}")).size(12.5).color(color));
            }
        }
    });
    if again.get() {
        app.code.refresh_git();
    }
    let mut undo = None;
    let mut open_file = None;
    let State { store, look, active_id, git_files, git_info, restore: back, .. } = &mut app.code;
    let changes = store.get(active_id).map_or(&[][..], |s| &s.changes);
    // новых файлов `git diff` не показывает
    let fresh: Vec<&str> = git_info.files.iter().filter(|f| f.code == "??").map(|f| f.path.trim_matches('"')).collect();
    if changes.is_empty() && back.is_empty() && git_files.is_empty() && fresh.is_empty() {
        let text = if git_info.is_repo || busy {
            tr("Нет незакоммиченных изменений.")
        } else {
            tr("Правки агента появятся здесь. Папка не под git, поэтому видны только изменения этой сессии.")
        };
        return empty(ui, Glyph::Diff, text);
    }
    egui::ScrollArea::vertical().id_salt("scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        // контрольные точки есть и тогда, когда списка правок нет: вернуть ход можно всё равно
        if !back.is_empty() {
            heading(ui, tr("Ходы агента"));
            undo = back.turns(ui).map(Restore::Checkpoint);
            ui.add_space(8.0);
        }
        if !changes.is_empty() {
            heading(ui, tr("Изменения сессии"));
            for (i, ch) in changes.iter().enumerate().rev() {
                let id = key(("change", i, &ch.path, ch.timestamp));
                let stats = bflink_code::diff_stats(&ch.diff);
                if diff_row(ui, look, id, &ch.path, stats.added, stats.removed) {
                    parts::reveal(ui, egui::Id::unique(id), look.open.contains(&id), |ui| {
                        code_sheet(ui, |ui| look.md.diff(ui, id, &ch.diff));
                        ui.horizontal(|ui| {
                            if let Some(r) = back.file(ui, &ch.path, ch.timestamp) {
                                undo = Some(Restore::Checkpoint(r));
                            }
                            file_actions(ui, &ch.path, git_info.is_repo, &mut undo);
                        });
                    });
                }
            }
            ui.add_space(10.0);
        }
        if git_files.is_empty() && fresh.is_empty() {
            return;
        }
        heading(ui, tr("Не в коммите"));
        for f in git_files.iter() {
            if diff_row(ui, look, f.id, &f.path, f.added, f.removed) {
                parts::reveal(ui, egui::Id::unique(f.id), look.open.contains(&f.id), |ui| {
                    code_sheet(ui, |ui| look.md.diff(ui, f.key, &f.body));
                });
            }
        }
        for path in fresh {
            if new_file_row(ui, path) {
                open_file = Some(path.to_string());
            }
        }
    });
    if let Some(path) = open_file {
        // пути git считает от корня репозитория, а сессия бывает открыта и во вложенной папке
        let full = Path::new(&app.code.git_info.root).join(&path);
        open_file_preview(app, &path, &full);
        app.code.open_dock(DockTab::Files);
    }
    match undo {
        Some(Restore::ToCommit(path)) => {
            let dir = app.code.active_working_dir();
            if !restore::blocked(app, &dir) {
                git_action(app, move || git_ops::revert_file(&dir, &path).map(|_| String::new()));
            }
        }
        Some(Restore::Checkpoint((target, force))) => restore::start(app, target, force),
        None => {}
    }
}

/// Возврат файла к последнему коммиту.
fn file_actions(ui: &mut Ui, path: &str, repo: bool, out: &mut Option<Restore>) {
    if !repo {
        return;
    }
    let tip = tr("Файл станет таким, как в последнем коммите: пропадут все правки после него");
    if parts::quiet(ui, None, tr("Откатить файл (git)"), tip).clicked() {
        *out = Some(Restore::ToCommit(path.to_string()));
    }
}

/// Строка файла с долей правок. Возвращает `true`, если под ней нужно место для содержимого.
fn diff_row(ui: &mut Ui, look: &mut entries::Look, id: u64, path: &str, added: usize, removed: usize) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return look.open.contains(&id);
    }
    let r = r.on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), path));
    if r.clicked() {
        look.toggle(id);
    }
    let open = look.open.contains(&id);
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
    let turn = motion::toggle(ui.ctx(), r.id.with("turn"), open, Dur::Base);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), theme::BG3.gamma_multiply(hover * 0.7));
    let mid = rect.center().y;
    parts::paint(p, Rect::from_center_size(pos2(rect.left() + 9.0, mid), vec2(12.0, 12.0)), Glyph::Chevron(turn), theme::TEXT3);
    let mut end = rect.right() - 6.0;
    let small = FontId::proportional(12.0);
    for (n, mark, color) in [(removed, '−', theme::ERR), (added, '+', theme::OK)] {
        if n > 0 {
            end = p.text(pos2(end, mid), Align2::RIGHT_CENTER, format!("{mark}{n}"), small.clone(), color).left() - 6.0;
        }
    }
    path_label(ui, Rect::from_min_max(pos2(rect.left() + 19.0, rect.top()), pos2(end, rect.bottom())), path, theme::TEXT);
    r.on_hover_text(path);
    true
}

/// Файл, которого ещё нет в git: сравнивать его не с чем, по щелчку он открывается.
fn new_file_row(ui: &mut Ui, path: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(path);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), path));
    if ui.is_rect_visible(rect) {
        let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(6), theme::BG3.gamma_multiply(hover * 0.7));
        let at = pos2(rect.right() - 6.0, rect.center().y);
        let end = p.text(at, Align2::RIGHT_CENTER, tr("новый"), FontId::proportional(12.0), theme::OK).left() - 6.0;
        let mark = Rect::from_center_size(pos2(rect.left() + 9.0, rect.center().y), vec2(11.0, 11.0));
        parts::paint(p, mark, Glyph::Plus, theme::TEXT3);
        path_label(ui, Rect::from_min_max(pos2(rect.left() + 19.0, rect.top()), pos2(end, rect.bottom())), path, theme::TEXT);
    }
    r.clicked()
}

/// Имя файла целиком, папка перед ним — тише и сколько поместится.
fn path_label(ui: &Ui, rect: Rect, path: &str, color: Color32) {
    let (dir, name) = match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    };
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let end = p.text(rect.left_center(), Align2::LEFT_CENTER, name, FontId::proportional(13.0), color).right() + 7.0;
    if dir.is_empty() || rect.right() - end < 40.0 {
        return;
    }
    let mut job = LayoutJob::simple_singleline(dir.to_string(), FontId::proportional(11.5), theme::TEXT3);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - end);
    let galley = p.layout_job(job);
    p.galley(pos2(end, rect.center().y - galley.size().y * 0.5 + 0.5), galley, theme::TEXT3);
}

fn code_sheet(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(theme::BG_INPUT)
        .stroke(Stroke::new(1.0, theme::LINE))
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::symmetric(9, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

// ------------------------------------------------------------ файлы

/// Больше этого поле правки заметно тормозит: такой файл открывается только для чтения.
const EDIT_LIMIT: usize = 1_000_000;
const VIEW_LIMIT: usize = 6_000_000;
/// Подсветка пересчитывается с каждой нажатой клавишей.
const COLOR_LIMIT: usize = 64_000;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum View {
    #[default]
    Nothing,
    Loading,
    Edit,
    /// Строки без правки: документ, таблица, архив, слишком большой файл.
    Read,
    Archive,
    Image,
    /// Прочитать не вышло или показывать нечего; `text` — почему.
    Message,
}

/// Открытый файл.
#[derive(Default)]
pub struct Preview {
    pub path: PathBuf,
    pub view: View,
    pub text: String,
    /// Начала строк `text` для просмотра без правки.
    lines: Vec<usize>,
    dirty: bool,
    /// Отпечаток файла на диске, от которого идёт правка.
    loaded: Option<String>,
    /// Файл на диске уже другой, а здесь есть несохранённое: решает пользователь.
    conflict: bool,
    /// Перейти к этой строке, как только файл будет на экране.
    pub goto: Option<usize>,
    mark: Option<(usize, f64)>,
    color: Option<(u64, LayoutJob)>,
    /// Несохранённый текст других файлов: переход к соседнему файлу его не теряет.
    drafts: HashMap<PathBuf, Draft>,
}

struct Draft {
    text: String,
    loaded: Option<String>,
}

impl Preview {
    fn line(&self, i: usize) -> &str {
        let from = self.lines.get(i).copied().unwrap_or(self.text.len());
        let to = self.lines.get(i + 1).copied().unwrap_or(self.text.len());
        self.text[from..to].trim_end_matches(['\n', '\r'])
    }

    /// Черновики вместе с несохранённым текстом открытого файла.
    fn take_drafts(&mut self) -> HashMap<PathBuf, Draft> {
        let mut drafts = std::mem::take(&mut self.drafts);
        if self.dirty {
            let draft = Draft { text: std::mem::take(&mut self.text), loaded: self.loaded.take() };
            drafts.insert(std::mem::take(&mut self.path), draft);
        }
        drafts
    }
}

/// По отпечатку видно, менял ли кто-то файл на диске. `None` — файла нет или он не читается.
fn stamp(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > VIEW_LIMIT as u64 {
        return Some(format!("{}:{:?}", meta.len(), meta.modified().ok()));
    }
    fs::read(path).ok().map(|b| sha256_hex(&b))
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).filter(|i| *i < text.len()).collect()
}

/// Диапазон символов строки с номером `line` (с единицы).
fn line_chars(text: &str, line: usize) -> Range<usize> {
    let start = text.split('\n').take(line.saturating_sub(1)).map(|l| l.chars().count() + 1).sum::<usize>();
    let start = start.min(text.chars().count());
    let len = text.split('\n').nth(line.saturating_sub(1)).map_or(0, |l| l.trim_end_matches('\r').chars().count());
    start..start + len
}

pub(super) fn open_file_preview(app: &mut App, rel: &str, full: &Path) {
    let mut drafts = app.code.preview.take_drafts();
    app.code.selected_file = Some(rel.to_string());
    let draft = drafts.remove(full);
    let dirty = draft.is_some();
    app.code.preview = Preview {
        path: full.to_path_buf(),
        view: if dirty { View::Edit } else { View::Loading },
        dirty,
        loaded: draft.as_ref().and_then(|d| d.loaded.clone()),
        text: draft.map(|d| d.text).unwrap_or_default(),
        drafts,
        ..Preview::default()
    };
    app.code.look.thumbs.forget(full);
    app.code.jobs.forget("preview");
    if dirty {
        return recheck(app);
    }
    let (path, ctx) = (full.to_path_buf(), app.tx.ctx.clone());
    app.code.jobs.latest(&ctx, "preview", move || {
        // отпечаток раньше текста: правка между ними даст лишний вопрос, а не потерю
        let loaded = stamp(&path);
        let (view, text) = read_preview(&path);
        let lines = if view == View::Edit { Vec::new() } else { line_starts(&text) };
        Box::new(move |app: &mut App| {
            let p = &mut app.code.preview;
            (p.view, p.text, p.lines, p.loaded) = (view, text, lines, loaded);
        })
    });
}

/// Сверяет открытый файл с диском: его мог изменить агент, возврат хода или другая программа.
/// Нетронутый файл перечитывается, у файла с несохранёнными правками появляется вопрос.
pub(super) fn recheck(app: &mut App) {
    let p = &app.code.preview;
    if matches!(p.view, View::Nothing | View::Loading) {
        return;
    }
    let (path, loaded, dirty, ctx) = (p.path.clone(), p.loaded.clone(), p.dirty, app.tx.ctx.clone());
    app.code.jobs.latest(&ctx, "recheck", move || {
        let now = stamp(&path);
        if now == loaded {
            return Box::new(|_: &mut App| {});
        }
        let fresh = (!dirty).then(|| read_preview(&path));
        Box::new(move |app: &mut App| {
            let p = &mut app.code.preview;
            // за это время открыли другой файл или сохранили этот
            if p.path != path || p.loaded != loaded {
                return;
            }
            if p.dirty {
                p.conflict = true;
            } else if let Some((view, text)) = fresh {
                p.lines = if view == View::Edit { Vec::new() } else { line_starts(&text) };
                (p.view, p.text, p.loaded) = (view, text, now);
                app.code.look.thumbs.forget(&path);
            }
        })
    });
}

fn read_preview(path: &Path) -> (View, String) {
    let shown = |res: Result<String, String>, view| match res {
        Ok(text) => (view, text),
        Err(e) => (View::Message, e),
    };
    match classify(path).0 {
        AttachmentKind::Text => match fs::read(path) {
            Ok(b) if b.len() <= EDIT_LIMIT => (View::Edit, decode_text_bytes(&b)),
            Ok(b) => {
                let mut text = decode_text_bytes(&b[..b.len().min(VIEW_LIMIT)]);
                if b.len() > VIEW_LIMIT {
                    text.push_str("\n…");
                }
                (View::Read, text)
            }
            Err(e) => (View::Message, trs(format!("Ошибка: {e}"))),
        },
        AttachmentKind::Spreadsheet => {
            let res = read_spreadsheet_preview(path, None, 150).map(|sh| {
                let mut out = trs(format!("Листы: {} | Всего строк: {}\n\n", sh.sheets.join(", "), sh.total_rows));
                for r in sh.rows {
                    out.push_str(&r.join(" | "));
                    out.push('\n');
                }
                out
            });
            shown(res, View::Read)
        }
        AttachmentKind::Document => shown(extract_document_text(path, 20_000), View::Read),
        AttachmentKind::Archive => {
            let res = list_archive(path).map(|entries| {
                let rows = entries.iter().map(|e| format!("{} ({})", e.name, fmt_bytes(e.size)));
                rows.collect::<Vec<_>>().join("\n")
            });
            shown(res, View::Archive)
        }
        AttachmentKind::Image => (View::Image, String::new()),
        AttachmentKind::Binary => (View::Message, tr("Предпросмотр двоичного файла недоступен.").into()),
    }
}

fn show_files(app: &mut App, ui: &mut Ui) {
    let work_dir = app.code.active_working_dir();
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if refresh_button(ui, app.code.jobs.busy("files")) {
                app.code.refresh_files();
            }
            ui.add(
                egui::TextEdit::singleline(&mut app.code.file_filter)
                    .desired_width(f32::INFINITY)
                    .hint_text(tr("Фильтр…")),
            );
        });
    });
    if app.code.file_list.is_empty() {
        if !app.code.jobs.busy("files") {
            empty(ui, Glyph::Folder, tr("Папка пуста или не просканирована."));
        }
        return;
    }
    let opened = app.code.selected_file.is_some();
    // пока файл не открыт, список занимает всю высоту
    let full = ui.available_height();
    let share = motion::value(ui.ctx(), ui.scope_id().with("share"), if opened { 0.3 } else { 1.0 }, Dur::Slow);
    file_list(app, ui, &work_dir, (full * share).max(110.0));
    let Some(rel) = app.code.selected_file.clone() else { return };
    ui.add_space(4.0);
    ui.separator();
    file_header(app, ui, &rel);
    if app.code.preview.conflict {
        conflict(app, ui, &rel);
    }
    match app.code.preview.view {
        View::Nothing => {}
        View::Loading => {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| parts::spinner(ui, 20.0, theme::SIGNAL));
        }
        View::Edit => editor(app, ui, &rel),
        View::Read => read_only(app, ui),
        View::Archive => {
            let busy = app.code.jobs.busy("extract");
            if ui.add_enabled(!busy, egui::Button::new(tr("Распаковать в папку extracted/"))).clicked() {
                let (from, to, ctx) = (app.code.preview.path.clone(), work_dir.join("extracted"), app.tx.ctx.clone());
                app.code.jobs.always(&ctx, "extract", move || {
                    let res = extract_archive(&from, &to);
                    Box::new(move |app: &mut App| match res {
                        Ok(n) => {
                            app.code.note = trs(format!("Распаковано {n} файлов"));
                            app.code.refresh_files();
                        }
                        Err(e) => app.code.note = e,
                    })
                });
            }
            read_only(app, ui);
        }
        View::Image => {
            let size = vec2(ui.available_width(), (ui.available_height() - 8.0).clamp(120.0, 460.0));
            let path = app.code.preview.path.clone();
            entries::picture(ui, &mut app.code.look.thumbs, &path, size);
        }
        View::Message => muted(ui, app.code.preview.text.clone()),
    }
}

fn file_list(app: &mut App, ui: &mut Ui, work_dir: &Path, height: f32) {
    let filter = app.code.file_filter.trim().to_lowercase();
    let list = &app.code.file_list;
    let found: Vec<usize> = (0..list.len())
        .filter(|&i| filter.is_empty() || list[i].to_lowercase().contains(&filter))
        .collect();
    if found.is_empty() {
        muted(ui, tr("Таких файлов нет."));
        return;
    }
    let mut picked = None;
    egui::ScrollArea::vertical().id_salt("list").max_height(height).auto_shrink([false, true]).show_rows(
        ui,
        22.0,
        found.len(),
        |ui, rows| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for &i in &found[rows] {
                let rel = &list[i];
                let on = app.code.selected_file.as_deref() == Some(rel.as_str());
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                let r = r.on_hover_cursor(CursorIcon::PointingHand);
                r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::Button, ui.is_enabled(), on, rel));
                let fill = match (on, r.hovered() || r.has_focus()) {
                    (true, _) => theme::accent_soft(),
                    (_, true) => theme::BG3.gamma_multiply(0.6),
                    _ => Color32::TRANSPARENT,
                };
                ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
                path_label(ui, rect.shrink2(vec2(7.0, 0.0)), rel, if on { theme::TEXT } else { theme::TEXT2 });
                if r.clicked() {
                    picked = Some(rel.clone());
                }
            }
        },
    );
    if let Some(rel) = picked {
        let full = work_dir.join(&rel);
        open_file_preview(app, &rel, &full);
    }
}

fn file_header(app: &mut App, ui: &mut Ui, rel: &str) {
    ui.horizontal(|ui| {
        ui.set_height(28.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            if parts::icon_button(ui, Glyph::Cross, tr("Закрыть файл"), false).clicked() {
                close_file(app);
                return;
            }
            let path = app.code.preview.path.clone();
            if parts::icon_button(ui, Glyph::Tool(Kind::Web), tr("Открыть внешне"), false).clicked() {
                let _ = open_external(&path.to_string_lossy());
            }
            if matches!(app.code.preview.view, View::Edit | View::Read) {
                let field = egui::TextEdit::singleline(&mut app.code.file_goto_line).desired_width(38.0).hint_text(tr(":стр"));
                let r = ui.add(field).on_hover_text(tr("Перейти к строке"));
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    let line = app.code.file_goto_line.trim().trim_start_matches(':').parse::<usize>();
                    if let Ok(n) = line {
                        app.code.preview.goto = Some(n.max(1));
                    }
                }
            }
            if app.code.preview.dirty && primary(ui, true, tr("Сохранить")).clicked() {
                save_file(app, rel, false);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                path_label(ui, rect, rel, theme::TEXT);
                r.on_hover_text(rel);
            });
        });
    });
}

/// Файл изменён и здесь, и на диске: молча не пропадает ни то, ни другое.
fn conflict(app: &mut App, ui: &mut Ui, rel: &str) {
    let (mut reload, mut keep) = (false, false);
    parts::banner(ui, theme::WARN, |ui| {
        ui.vertical(|ui| {
            ui.label(tr("Файл на диске изменился, а здесь есть несохранённые правки. Ничего не записано."));
            ui.horizontal(|ui| {
                let tip = tr("Откроется то, что сейчас на диске. Ваши несохранённые правки пропадут.");
                reload = parts::quiet(ui, None, tr("Открыть с диска"), tip).clicked();
                let tip = tr("На диск запишется ваш текст. Чужие правки этого файла пропадут.");
                keep = parts::quiet(ui, None, tr("Записать мой текст"), tip).clicked();
            });
        });
    });
    if reload {
        app.code.preview.dirty = false;
        let path = app.code.preview.path.clone();
        open_file_preview(app, rel, &path);
    } else if keep {
        save_file(app, rel, true);
    }
}

pub(super) fn close_file(app: &mut App) {
    let drafts = app.code.preview.take_drafts();
    app.code.preview = Preview { drafts, ..Preview::default() };
    app.code.selected_file = None;
    app.code.jobs.forget("preview");
}

/// `force` — записать поверх чужих правок: пользователь уже видел вопрос.
fn save_file(app: &mut App, rel: &str, force: bool) {
    let p = &mut app.code.preview;
    // нетронутый текст мог устареть: запись вернула бы файлу старое содержимое
    if !p.dirty {
        return;
    }
    if !force && stamp(&p.path) != p.loaded {
        p.conflict = true;
        return;
    }
    match fs::write(&p.path, p.text.as_bytes()) {
        Ok(()) => {
            (p.dirty, p.conflict) = (false, false);
            p.loaded = Some(sha256_hex(p.text.as_bytes()));
            app.code.note = trs(format!("Сохранён {rel}"));
            app.code.refresh_git();
        }
        Err(e) => app.code.note = trs(format!("Ошибка сохранения: {e}")),
    }
}

fn editor(app: &mut App, ui: &mut Ui, rel: &str) {
    let ctx = ui.ctx().clone();
    let id = egui::Id::unique(("bfcode-editor", &app.code.preview.path));
    let save = ctx.memory(|m| m.has_focus(id)) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::S));
    let p = &mut app.code.preview;
    let goto = p.goto.take();
    if let Some(n) = goto {
        let chars = line_chars(&p.text, n);
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap_or_default();
        let at = |i: usize| egui::text::CCursor::new(i);
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(at(chars.start), at(chars.end))));
        state.store(&ctx, id);
        ctx.memory_mut(|m| m.request_focus(id));
        p.mark = Some((chars.start, ctx.input(|i| i.time)));
    }
    let lang = rel.rsplit(['.', '/']).next().unwrap_or("").to_ascii_lowercase();
    let Preview { text, color, mark, dirty, .. } = p;
    egui::ScrollArea::both().id_salt("editor").auto_shrink([false, false]).show(ui, |ui| {
        let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
            let job = colored(color, &lang, buf.as_str());
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let out = egui::TextEdit::multiline(text)
            .id(id)
            .code_editor()
            .frame(egui::Frame::NONE)
            .desired_width(f32::INFINITY)
            .layouter(&mut layouter)
            .show(ui);
        if out.response.changed() {
            *dirty = true;
        }
        let Some((char_at, since)) = *mark else { return };
        let row = out.galley.pos_from_cursor(egui::text::CCursor::new(char_at)).translate(out.galley_pos.to_vec2());
        let row = Rect::from_x_y_ranges(ui.clip_rect().x_range(), row.y_range());
        if goto.is_some() {
            ui.scroll_to_rect(row, Some(Align::Center));
        }
        flash(ui, row, since, mark);
    });
    if save {
        save_file(app, rel, false);
    }
}

/// Гаснущая полоса на строке, к которой перешли.
fn flash(ui: &Ui, row: Rect, since: f64, mark: &mut Option<(usize, f64)>) {
    let age = (ui.input(|i| i.time) - since) as f32 / 1.6;
    if age >= 1.0 {
        *mark = None;
        return;
    }
    ui.painter().rect_filled(row, CornerRadius::ZERO, theme::ACCENT.gamma_multiply(0.22 * (1.0 - age)));
    ui.ctx().request_repaint();
}

/// Раскрашенный текст. Пересчитывается, только когда он изменился.
fn colored(cache: &mut Option<(u64, LayoutJob)>, lang: &str, text: &str) -> LayoutJob {
    let stamp = key((lang, text));
    if let Some((old, job)) = cache {
        if *old == stamp {
            return job.clone();
        }
    }
    let font = FontId::monospace(12.5);
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let toks = if text.len() <= COLOR_LIMIT {
        highlight::highlight(lang, text)
    } else {
        vec![(0..text.len(), highlight::Tok::Plain)]
    };
    for (range, tok) in toks {
        job.append(&text[range], 0.0, TextFormat::simple(font.clone(), tok.color()));
    }
    *cache = Some((stamp, job.clone()));
    job
}

/// Длинный текст без правки: рисуются только видимые строки.
fn read_only(app: &mut App, ui: &mut Ui) {
    let p = &mut app.code.preview;
    let font = FontId::monospace(12.0);
    let row = ui.fonts_mut(|f| f.row_height(&font)).ceil() + 2.0;
    let mut area = egui::ScrollArea::both().id_salt("read").auto_shrink([false, false]);
    if let Some(n) = p.goto.take() {
        let line = n.min(p.lines.len()).saturating_sub(1);
        p.mark = Some((line, ui.input(|i| i.time)));
        area = area.vertical_scroll_offset((line as f32 * row - ui.available_height() * 0.4).max(0.0));
    }
    let numbers = p.view == View::Read;
    ui.spacing_mut().item_spacing.y = 0.0;
    area.show_rows(ui, row, p.lines.len(), |ui, rows| {
        for i in rows {
            // строка в мегабайт повесит раскладку и всё равно не прочитается
            let line: String = p.line(i).chars().take(2_000).collect();
            let text = if numbers { format!("{:>5}  {line}", i + 1) } else { line };
            let galley = ui.painter().layout_no_wrap(text, font.clone(), theme::TEXT2);
            let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x, row), Sense::hover());
            if let Some((_, since)) = p.mark.filter(|(at, _)| *at == i) {
                let band = Rect::from_x_y_ranges(ui.clip_rect().x_range(), rect.y_range());
                flash(ui, band, since, &mut p.mark);
            }
            ui.painter().galley(rect.min, galley, theme::TEXT2);
        }
    });
}

// ------------------------------------------------------------ терминал

/// Старое начало вывода отбрасывается: целиком его всё равно не прочитать.
const TERMINAL_KEEP: usize = 200_000;

fn show_terminal(app: &mut App, ui: &mut Ui) {
    let idx = app.code.active_term_tab.min(app.code.terminals.len().saturating_sub(1));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for i in 0..app.code.terminals.len() {
            let title = app.code.terminals[i].title.clone();
            if ui.selectable_label(i == idx, title).clicked() {
                app.code.active_term_tab = i;
            }
        }
        if parts::icon_button(ui, Glyph::Plus, tr("Новая вкладка терминала"), false).clicked() {
            let n = app.code.terminals.len() + 1;
            app.code.terminals.push(super::TerminalTab {
                id: n,
                title: format!("PS #{n}"),
                cmd_input: String::new(),
                output: String::new(),
                running: false,
            });
            app.code.active_term_tab = n - 1;
        }
    });
    let mut run: Option<(usize, String)> = None;
    let mut ask = None;
    let State { terminals, look, .. } = &mut app.code;
    let Some(tab) = terminals.get_mut(idx) else { return };
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let ready = !tab.running && !tab.cmd_input.trim().is_empty();
            if tab.running {
                parts::spinner(ui, 16.0, theme::SIGNAL);
            }
            let click = ui.add_enabled(ready, egui::Button::new("Run")).clicked();
            let field = egui::TextEdit::singleline(&mut tab.cmd_input)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace)
                .hint_text(tr("Команда PowerShell…"));
            let r = ui.add(field);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (click || enter) && ready {
                let command = std::mem::take(&mut tab.cmd_input).trim().to_string();
                tab.running = true;
                tab.output.push_str(&format!("> {command}\n"));
                run = Some((tab.id, command));
                r.request_focus();
            }
        });
    });
    if tab.output.is_empty() {
        empty(ui, Glyph::Tool(Kind::Run), tr("Команды выполняются в папке сессии. Конец вывода агент видит сам."));
    } else {
        ui.horizontal(|ui| {
            if parts::quiet(ui, None, tr("Спросить агента об ошибке"), "").clicked() {
                let from = tab.output.char_indices().rev().nth(1_999).map_or(0, |(i, _)| i);
                ask = Some(tab.output[from..].to_string());
            }
            if parts::quiet(ui, None, tr("Очистить"), "").clicked() {
                tab.output.clear();
            }
        });
        egui::ScrollArea::vertical().id_salt(tab.id).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            code_sheet(ui, |ui| look.md.mono(ui, key(("terminal", tab.id)), &tab.output, theme::TEXT2));
        });
    }
    if let Some(tail) = ask {
        let active_id = app.code.active_id.clone();
        let prompt = trs(format!("Что за ошибка у меня в терминале? Помоги исправить:\n```\n{tail}\n```"));
        super::run_quick_prompt(app, &active_id, prompt);
    }
    if let Some((tab_id, command)) = run {
        let cwd = app.code.active_working_dir();
        app.tx.spawn(move |tx| {
            let res = bflink_code::util::run_cmd(
                "powershell",
                &["-NoProfile".into(), "-Command".into(), command],
                Some(&cwd),
                None,
                std::time::Duration::from_secs(90),
                None,
            );
            let text = match res {
                Ok(o) => format!("{}\n[exit={}]\n", o.combined(), o.code),
                Err(e) => trs(format!("Ошибка: {e}\n")),
            };
            tx.send(crate::worker::Msg::CodeTerminalOut(tab_id, text));
        });
    }
}

/// Дописывает вывод команды в терминал.
pub fn terminal_output(tab: &mut super::TerminalTab, text: &str) {
    tab.output.push_str(text);
    if tab.output.len() > TERMINAL_KEEP {
        let from = tab.output.len() - TERMINAL_KEEP;
        let cut = tab.output.bytes().skip(from).position(|b| b == b'\n').map_or(tab.output.len(), |i| from + i + 1);
        tab.output.drain(..cut);
    }
    tab.running = false;
}

// ------------------------------------------------------------ задачи и артефакты

fn show_tasks_artifacts(app: &mut App, ui: &mut Ui) {
    enum Act {
        Open(String),
        Browse(String),
        Install(String),
        Split(String),
        Send,
    }
    let active_id = app.code.active_id.clone();
    let mut act = None;
    let State { store, peer_msg_text, split_id, .. } = &mut app.code;
    let Some(s) = store.get(&active_id) else { return };
    egui::ScrollArea::vertical().id_salt("scroll").auto_shrink([false, false]).show(ui, |ui| {
        heading(ui, tr("Задачи агента"));
        if s.tasks.is_empty() {
            muted(ui, tr("Список задач пока пуст."));
        }
        for t in &s.tasks {
            let (glyph, color) = match t.status {
                TaskStatus::Done => (Glyph::Check, theme::OK),
                TaskStatus::InProgress => (Glyph::Chevron(0.0), theme::SIGNAL),
                TaskStatus::Failed => (Glyph::Cross, theme::ERR),
                TaskStatus::Pending => (Glyph::Stop, theme::TEXT3.gamma_multiply(0.5)),
            };
            ui.horizontal(|ui| {
                parts::icon(ui, glyph, 13.0, color);
                ui.add(Label::new(RichText::new(&t.title).size(13.0).color(theme::TEXT2)).wrap());
            });
        }
        ui.add_space(12.0);
        heading(ui, tr("Артефакты"));
        if s.artifacts.is_empty() {
            muted(ui, tr("Нет опубликованных HTML/MD/документ-артефактов."));
        }
        for art in &s.artifacts {
            plate(ui, |ui| {
                ui.add(Label::new(parts::strong(ui, &art.title, 13.0)).truncate());
                let access = if art.private { tr("приватный") } else { tr("общий") };
                muted(ui, format!("{} · {access}", art.kind));
                if let Some(sc) = &art.installed_shortcut {
                    muted(ui, trs(format!("Ярлык: {sc}")));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button(tr("Открыть")).clicked() {
                        act = Some(Act::Open(art.path.clone()));
                    }
                    if ui.small_button(tr("Во вкладке «Браузер»")).clicked() {
                        act = Some(Act::Browse(art.path.clone()));
                    }
                    if ui.small_button(tr("Как приложение Windows")).clicked() {
                        act = Some(Act::Install(art.id.clone()));
                    }
                });
            });
        }
        let others: Vec<_> = store.sessions.iter().filter(|x| x.id != active_id && !x.archived).take(10).collect();
        if others.is_empty() {
            return;
        }
        ui.add_space(12.0);
        heading(ui, tr("Другие сессии"));
        for other in others {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if parts::quiet(ui, None, tr("Открыть рядом"), "").clicked() {
                        act = Some(Act::Split(other.id.clone()));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(RichText::new(&other.title).size(13.0).color(theme::TEXT2)).truncate());
                    });
                });
            });
        }
        if split_id.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!peer_msg_text.trim().is_empty(), egui::Button::new(tr("Отправить"))).clicked() {
                    act = Some(Act::Send);
                }
                let field = egui::TextEdit::singleline(peer_msg_text).desired_width(f32::INFINITY);
                ui.add(field.hint_text(tr("Сообщение в сессию, открытую рядом…")));
            });
        });
    });
    let title = s.title.clone();
    match act {
        Some(Act::Open(path)) => {
            let _ = open_external(&path);
        }
        Some(Act::Browse(path)) => {
            app.code.browser_url = path;
            app.code.dock_tab = DockTab::Browser;
            super::refresh_browser(app);
        }
        Some(Act::Install(id)) => super::install_artifact(app, &active_id, &id),
        Some(Act::Split(id)) => app.code.split_id = Some(id),
        Some(Act::Send) => {
            let text = std::mem::take(&mut app.code.peer_msg_text);
            let Some(target) = app.code.split_id.clone() else { return };
            if let Some(ts) = app.code.store.get_mut(&target) {
                let idx = ts.push(EntryKind::AgentMessage, text);
                ts.entries[idx].agent_from = Some(title);
                ts.unread = true;
            }
            let _ = app.code.store.save_by_id(&target);
        }
        None => {}
    }
}

// ------------------------------------------------------------ браузер

fn show_browser(app: &mut App, ui: &mut Ui) {
    let work_dir = app.code.active_working_dir();
    let mut go = false;
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if app.code.browser_busy {
                parts::spinner(ui, 16.0, theme::SIGNAL);
            }
            go |= ui.add_enabled(!app.code.browser_busy, egui::Button::new("Go")).clicked();
            let field = egui::TextEdit::singleline(&mut app.code.browser_url).desired_width(f32::INFINITY);
            let r = ui.add(field.hint_text(tr("http://127.0.0.1:8000 или путь.html")));
            go |= r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        });
    });
    if go {
        super::refresh_browser(app);
    }
    ui.horizontal_wrapped(|ui| {
        for vp in [Viewport::Desktop, Viewport::Tablet, Viewport::Mobile] {
            if ui.selectable_label(app.code.browser_viewport == vp, vp.label()).clicked() {
                app.code.browser_viewport = vp;
            }
        }
        ui.toggle_value(&mut app.code.browser_dark, tr("Тёмная"));
        if parts::quiet(ui, None, "Chrome/Edge", tr("Открыть внешне")).clicked() {
            let _ = open_external(&app.code.browser_url);
        }
        if parts::quiet(ui, None, "Cookies", "").clicked() {
            let p = cookies_path();
            let _ = open_external(&p.parent().unwrap_or(&p).to_string_lossy());
        }
    });
    ui.horizontal_wrapped(|ui| {
        for t in app.code.launch_targets.clone() {
            if ui.small_button(format!("> {}", t.name)).clicked() {
                app.code.browser_url = t.url.clone();
                match bflink_code::automation::RunningLaunch::start(t, &work_dir) {
                    Ok(started) => {
                        app.code.running_launch = Some(started);
                        app.code.note = tr("Dev-сервер запущен").into();
                    }
                    Err(e) => app.code.note = e,
                }
            }
        }
        if app.code.running_launch.is_some() && ui.small_button(tr("Стоп сервер")).clicked() {
            app.code.running_launch = None;
        }
        if parts::quiet(ui, None, "launch.json", tr("Создать шаблон .bfcode/launch.json")).clicked() {
            if let Ok(p) = write_launch_template(&work_dir) {
                app.code.note = trs(format!("Создан {}", p.display()));
                app.code.launch_targets = load_launch_targets(&work_dir);
            }
        }
    });
    ui.horizontal(|ui| {
        for (i, label) in [tr("Превью"), "DOM", tr("Консоль"), tr("Сеть")].into_iter().enumerate() {
            if ui.selectable_label(app.code.browser_subtab == i, label).clicked() {
                app.code.browser_subtab = i;
            }
        }
    });
    ui.separator();
    let State { look, browser_subtab, browser_tex, browser_dom, browser_console, browser_network, .. } = &mut app.code;
    let text = match browser_subtab {
        0 => {
            match browser_tex {
                Some(tex) => {
                    egui::ScrollArea::vertical().id_salt("shot").show(ui, |ui| {
                        ui.add(egui::Image::new(&*tex).max_width(ui.available_width()));
                    });
                }
                None => empty(ui, Glyph::Tool(Kind::Web), tr("Нажмите Go, чтобы снять живой скриншот страницы через Chrome/Edge headless.")),
            }
            return;
        }
        1 => browser_dom,
        2 => browser_console,
        _ => browser_network,
    };
    if text.is_empty() {
        return empty(ui, Glyph::Tool(Kind::Web), tr("Пусто: страница ещё не загружалась."));
    }
    egui::ScrollArea::vertical().id_salt(*browser_subtab).auto_shrink([false, false]).show(ui, |ui| {
        look.md.mono(ui, key(("browser", *browser_subtab)), text, theme::TEXT2);
    });
}

// ------------------------------------------------------------ git

/// Действие git в фоне; его ответ — первая строка сообщения.
fn git_action(app: &mut App, work: impl FnOnce() -> Result<String, String> + Send + 'static) {
    let ctx = app.tx.ctx.clone();
    app.code.jobs.always(&ctx, "git-action", move || {
        let res = work();
        Box::new(move |app: &mut App| {
            match res {
                Ok(text) if text.is_empty() => {}
                Ok(text) | Err(text) => app.code.note = text,
            }
            app.code.refresh_git();
            if app.code.dock_tab == DockTab::Git {
                load_worktrees(app);
            }
        })
    });
}

fn load_worktrees(app: &mut App) {
    let (dir, ctx) = (app.code.active_working_dir(), app.tx.ctx.clone());
    app.code.jobs.latest(&ctx, "worktrees", move || {
        let list = git_ops::worktree_list(&dir);
        Box::new(move |app: &mut App| app.code.worktrees = list)
    });
}

fn show_git(app: &mut App, ui: &mut Ui) {
    let work_dir = app.code.active_working_dir();
    let active_id = app.code.active_id.clone();
    let info = app.code.git_info.clone();
    let loading = app.code.jobs.busy("git");
    if !info.is_repo {
        if !loading {
            empty(ui, Glyph::Tool(Kind::Git), tr("Эта папка не является git-репозиторием."));
        }
        return;
    }
    egui::ScrollArea::vertical().id_salt("scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.horizontal(|ui| {
            pill(ui, theme::OK, &info.branch);
            muted(ui, trs(format!("Изменено файлов: {}", info.files.len())));
            if info.ahead + info.behind > 0 {
                let text = RichText::new(format!("+{}/-{}", info.ahead, info.behind)).color(theme::TEXT3);
                ui.label(text).on_hover_text(tr("Коммитов впереди и позади сервера"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if refresh_button(ui, loading) {
                    app.code.refresh_git();
                    load_worktrees(app);
                }
            });
        });
        ui.add_space(4.0);
        let field = egui::TextEdit::multiline(&mut app.code.commit_msg).desired_rows(2).desired_width(f32::INFINITY);
        ui.add(field.hint_text(tr("Сообщение коммита…")));
        let busy = app.code.jobs.busy("git-action");
        ui.horizontal_wrapped(|ui| {
            let dir = work_dir.clone();
            if primary(ui, !busy && !app.code.commit_msg.trim().is_empty(), "Commit").clicked() {
                let message = std::mem::take(&mut app.code.commit_msg);
                git_action(app, move || {
                    let out = git_ops::stage_and_commit(&dir, &message)?;
                    Ok(format!("Commit: {}", out.lines().next().unwrap_or("ok")))
                });
            } else if ui.add_enabled(!busy, egui::Button::new("Push")).clicked() {
                let branch = info.branch.clone();
                git_action(app, move || {
                    git_ops::push(&dir, Some(&branch)).map(|_| tr("Push выполнен").to_string())
                });
            } else if ui.add_enabled(!busy, egui::Button::new("Create PR")).clicked() {
                create_pr(app, active_id.clone(), dir, info.branch.clone());
            }
            if busy {
                parts::spinner(ui, 16.0, theme::SIGNAL);
            }
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for command in ["/ship", "/steward", "/code-review"] {
                if parts::quiet(ui, None, command, "").clicked() {
                    super::run_quick_prompt(app, &active_id, command.into());
                }
            }
            if parts::quiet(ui, None, "/security-review", "").clicked() {
                let findings = git_ops::security_scan_diff(&app.code.git_diff_text);
                app.code.note = if findings.is_empty() {
                    tr("Security scan: явных проблем в diff не найдено.").into()
                } else {
                    trs(format!("Security scan: найдено {} замечаний!", findings.len()))
                };
                super::run_quick_prompt(app, &active_id, "/security-review".into());
            }
        });
        if let Some(s) = app.code.store.get_mut(&active_id) {
            let mut changed = ui.checkbox(&mut s.pr_watch, tr("Следить за PR (CI/конфликты/ревью)")).changed();
            let merge = ui.checkbox(&mut s.auto_merge, tr("Auto-merge (только по вашей просьбе)")).changed();
            changed |= merge;
            let number = s.pr_number.filter(|_| merge && s.auto_merge);
            if changed {
                let _ = app.code.store.save_by_id(&active_id);
            }
            if let Some(number) = number {
                let dir = work_dir.clone();
                git_action(app, move || git_ops::pr_enable_auto_merge(&dir, number).map(|_| String::new()));
            }
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            heading(ui, "Worktrees");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dir = work_dir.clone();
                if parts::quiet(ui, None, tr("Очистить старые"), "").clicked() && !busy {
                    git_action(app, move || git_ops::worktree_cleanup_stale(&dir));
                }
                if parts::quiet(ui, Some(Glyph::Plus), "Worktree", tr("Новый git worktree")).clicked() {
                    app.code.worktree_modal = Some((active_id.clone(), String::new()));
                }
            });
        });
        for wt in &app.code.worktrees {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // размер основной папки не считается: она бывает огромной
                    if wt.size_bytes > 0 {
                        ui.label(RichText::new(fmt_bytes(wt.size_bytes)).size(12.0).color(theme::TEXT3));
                    }
                    if wt.is_main {
                        pill(ui, theme::TEXT3, tr("основной"));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(RichText::new(&wt.branch).size(13.0).color(theme::TEXT2)).truncate());
                    });
                });
            })
            .response
            .on_hover_text(&wt.path);
        }
    });
}

fn create_pr(app: &mut App, session: String, dir: PathBuf, branch: String) {
    let title = app.code.store.get(&session).map_or(branch, |s| s.title.clone());
    let ctx = app.tx.ctx.clone();
    app.code.jobs.always(&ctx, "git-action", move || {
        let res = git_ops::pr_create(&dir, &title, tr("Создано из BFCode (BlackFox Link)"), false);
        Box::new(move |app: &mut App| match res {
            Ok(pr) => {
                if let Some(s) = app.code.store.get_mut(&session) {
                    s.pr_number = Some(pr.number);
                    s.pr_watch = true;
                }
                let _ = app.code.store.save_by_id(&session);
                app.code.note = trs(format!("PR #{} создан: {}", pr.number, pr.url));
            }
            Err(e) => app.code.note = e,
        })
    });
}

// ------------------------------------------------------------ ещё

fn measure_disk(app: &mut App) {
    let ctx = app.tx.ctx.clone();
    app.code.jobs.latest(&ctx, "disk", || {
        let usage = disk_usage();
        Box::new(move |app: &mut App| app.code.disk = Some(usage))
    });
}

fn show_more(app: &mut App, ui: &mut Ui) {
    egui::ScrollArea::vertical().id_salt("scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        block(ui, tr("Настройки BFCode"), |ui| settings(app, ui));
        block(ui, tr("Remote Control (телефон)"), |ui| remote_control(app, ui));
        block(ui, tr("SSH-подключения"), |ui| ssh(app, ui));
        block(ui, tr("Пресеты окружений"), |ui| presets(app, ui));
        block(ui, tr("Расписание (/schedule и /loop)"), |ui| schedule(app, ui));
        block(ui, tr("Computer Use (уровни доступа)"), |ui| computer_use(app, ui));
        block(ui, tr("Обслуживание (/explain-usage)"), |ui| usage(app, ui));
    });
}

fn block(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    heading(ui, title);
    plate(ui, |ui| ui.push_id(title, add));
    ui.add_space(8.0);
}

fn setting(ui: &mut Ui, name: &str, control: impl FnOnce(&mut Ui)) {
    parts::split_row(ui, 30.0, control, |ui| {
        ui.add(Label::new(RichText::new(name).color(theme::TEXT2)).truncate());
    });
}

fn settings(app: &mut App, ui: &mut Ui) {
    let s = &mut app.code.settings;
    let mut changed = false;
    changed |= ui.checkbox(&mut s.include_claude_files, tr("Подхватывать .claude/ и CLAUDE.md")).changed();
    changed |= ui.checkbox(&mut s.keep_awake_default, tr("Keep awake по умолчанию")).changed();
    changed |= ui.checkbox(&mut s.notify_on_done, tr("Уведомлять о завершении хода")).changed();
    changed |= ui.checkbox(&mut s.allow_remote_providers, tr("Разрешить облачные/внешние API")).changed();
    let field = |text| egui::TextEdit::singleline(text).desired_width(110.0);
    setting(ui, tr("Префикс веток:"), |ui| changed |= ui.add(field(&mut s.branch_prefix)).changed());
    let days = egui::DragValue::new(&mut s.auto_archive_days).range(0..=365);
    setting(ui, tr("Авто-архив (дней):"), |ui| changed |= ui.add(days).changed());
    setting(ui, tr("Подпись под полем ввода:"), |ui| changed |= ui.add(field(&mut s.custom_status_line)).changed());
    if changed {
        let _ = s.save();
    }
}

fn remote_control(app: &mut App, ui: &mut Ui) {
    let Some(srv) = &app.code.remote_server else {
        ui.checkbox(&mut app.code.settings.remote_control_lan, tr("Доступ из LAN / Tailscale"));
        if ui.button(tr("Включить Remote Control")).clicked() {
            super::start_remote_control(app);
        }
        return;
    };
    let host = if app.code.settings.remote_control_lan { app.cfg.pc.pc_lan_ip.as_str() } else { "127.0.0.1" };
    let url = srv.url(host);
    ui.add(Label::new(RichText::new(&url).monospace().small().color(theme::OK)).wrap());
    if let Some(mat) = bflink_code::qr::encode_matrix(&url) {
        draw_qr(ui, &mat, 140.0);
    }
    if ui.button(tr("Выключить Remote Control")).clicked() {
        app.code.remote_server = None;
    }
}

fn ssh(app: &mut App, ui: &mut Ui) {
    for p in &app.code.env.ssh_profiles {
        ui.label(RichText::new(format!("{} ({}@{}:{})", p.label, p.user, p.host, p.port)).small().monospace());
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.code.new_ssh_label).desired_width(60.0).hint_text(tr("имя")));
        ui.add(egui::TextEdit::singleline(&mut app.code.new_ssh_host).desired_width(90.0).hint_text("host"));
        ui.add(egui::TextEdit::singleline(&mut app.code.new_ssh_user).desired_width(55.0).hint_text("user"));
        let ready = !app.code.new_ssh_host.trim().is_empty();
        if ui.add_enabled(ready, egui::Button::new("+")).on_hover_text(tr("Добавить")).clicked() {
            let label = std::mem::take(&mut app.code.new_ssh_label);
            let host = std::mem::take(&mut app.code.new_ssh_host);
            app.code.env.ssh_profiles.push(SshProfile {
                id: new_id("ssh"),
                label: if label.is_empty() { host.clone() } else { label },
                host,
                port: 22,
                user: std::mem::take(&mut app.code.new_ssh_user),
                key_path: String::new(),
                remote_dir: String::new(),
            });
            let _ = app.code.env.save();
        }
    });
}

fn presets(app: &mut App, ui: &mut Ui) {
    for p in &app.code.env.presets {
        muted(ui, &p.name);
    }
    if !ui.small_button(tr("Сохранить текущую сессию как пресет")).clicked() {
        return;
    }
    let Some(s) = app.code.store.get(&app.code.active_id) else { return };
    app.code.env.presets.push(EnvPreset {
        id: new_id("pre"),
        name: format!("{} ({})", s.title, s.work_mode.label()),
        root_dir: s.root_dir.clone().unwrap_or_default(),
        work_mode: s.work_mode.clone(),
        provider_id: s.provider_id.clone(),
        model: s.model.clone(),
        effort: s.effort,
        fast_mode: s.fast_mode,
        output_style: s.output_style,
        permission_mode: s.permission_mode,
        temperature: s.temperature,
    });
    let _ = app.code.env.save();
    app.code.note = tr("Пресет сохранён.").into();
}

fn schedule(app: &mut App, ui: &mut Ui) {
    for job in &app.code.schedules.jobs {
        let color = if job.enabled { theme::TEXT2 } else { theme::TEXT3 };
        ui.label(RichText::new(format!("{} · {}", job.cron, job.name)).size(12.5).color(color));
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.code.new_sched_cron).desired_width(70.0).hint_text("0 9 * * *"));
        ui.add(egui::TextEdit::singleline(&mut app.code.new_sched_prompt).desired_width(120.0).hint_text(tr("задача")));
        let ready = !app.code.new_sched_prompt.trim().is_empty();
        if ui.add_enabled(ready, egui::Button::new("+")).on_hover_text(tr("Добавить")).clicked() {
            let cron = std::mem::take(&mut app.code.new_sched_cron);
            let prompt = std::mem::take(&mut app.code.new_sched_prompt);
            app.code.schedules.jobs.push(ScheduleJob {
                id: new_id("job"),
                name: prompt.chars().take(24).collect(),
                prompt,
                cron: if cron.is_empty() { "0 9 * * *".into() } else { cron },
                run_at_unix: 0,
                root_dir: app.code.active_working_dir().to_string_lossy().into_owned(),
                enabled: true,
                last_run: 0,
                last_minute_key: 0,
                runs: 0,
            });
            let _ = app.code.schedules.save();
        }
    });
}

fn computer_use(app: &mut App, ui: &mut Ui) {
    let mut changed = false;
    for (name, level) in &mut app.code.computer_policy.rules {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::ComboBox::from_id_salt(name).selected_text(level.label()).width(130.0).show_ui(ui, |ui| {
                    for lv in AppAccessLevel::ALL {
                        changed |= ui.selectable_value(level, lv, lv.label()).changed();
                    }
                });
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(Label::new(RichText::new(name).small().monospace()).truncate());
                });
            });
        });
    }
    if changed {
        let _ = app.code.computer_policy.save();
    }
    if ui.small_button(tr("Показать открытые окна")).clicked() {
        let ctx = app.tx.ctx.clone();
        app.code.jobs.always(&ctx, "windows", || {
            let res = list_windows();
            Box::new(move |app: &mut App| {
                app.code.note = match res {
                    Ok(ws) => trs(format!("Окон: {}", ws.len())),
                    Err(e) => e,
                }
            })
        });
    }
}

fn usage(app: &mut App, ui: &mut Ui) {
    let (total, by_model) = app.code.store.usage_report();
    muted(
        ui,
        trs(format!(
            "Всего токенов: {} (вход {}, выход {}) · ходов: {} · сжатий: {}",
            total.total(),
            total.prompt_tokens,
            total.completion_tokens,
            total.turns,
            total.compactions
        )),
    );
    for (m, u) in by_model {
        muted(ui, trs(format!("  {m}: {} ток.", u.total())));
    }
    match &app.code.disk {
        Some(du) => muted(
            ui,
            trs(format!(
                "Диск: {} (сессии {}, scratch {}, worktree {}, арт. {}, браузер {})",
                fmt_bytes(du.total()),
                fmt_bytes(du.sessions_bytes),
                fmt_bytes(du.scratch_bytes),
                fmt_bytes(du.worktrees_bytes),
                fmt_bytes(du.artifacts_bytes),
                fmt_bytes(du.browser_bytes),
            )),
        ),
        None => parts::spinner(ui, 16.0, theme::SIGNAL),
    }
    if ui.small_button(tr("Очистить сиротские scratch-папки")).clicked() {
        let ids: Vec<String> = app.code.store.sessions.iter().map(|s| s.id.clone()).collect();
        let ctx = app.tx.ctx.clone();
        app.code.jobs.always(&ctx, "cleanup", move || {
            let n = cleanup_orphan_scratch(&ids);
            Box::new(move |app: &mut App| {
                app.code.note = trs(format!("Очищено папок: {n}"));
                measure_disk(app);
            })
        });
    }
}

fn draw_qr(ui: &mut Ui, mat: &[Vec<bool>], side_px: f32) {
    if mat.is_empty() {
        return;
    }
    let quiet = 2usize;
    let cell = side_px / (mat.len() + quiet * 2) as f32;
    let (rect, _) = ui.allocate_exact_size(vec2(side_px, side_px), Sense::hover());
    ui.painter().rect_filled(rect, 4.0, Color32::WHITE);
    for (r, row) in mat.iter().enumerate() {
        for (c, _) in row.iter().enumerate().filter(|(_, dark)| **dark) {
            let min = rect.min + vec2((c + quiet) as f32 * cell, (r + quiet) as f32 * cell);
            ui.painter().rect_filled(Rect::from_min_size(min, vec2(cell + 0.3, cell + 0.3)), 0.0, Color32::BLACK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testbed;
    use super::*;

    #[test]
    fn git_diff_splits_into_files() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n+more\n same\n\
                    diff --git a/old name.txt b/old name.txt\ndeleted file mode 100644\n--- a/old name.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n\
                    diff --git a/pic.png b/pic.png\nBinary files a/pic.png and b/pic.png differ\n";
        let files = split_diff(diff);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["src/a.rs", "old name.txt", "pic.png"]);
        assert_eq!((files[0].added, files[0].removed), (2, 1));
        assert!(files[0].body.starts_with("@@"), "{}", files[0].body);
        assert!(files[2].body.contains("Binary"));
        assert!(split_diff("").is_empty());
        let twice = split_diff(&format!("{diff}{diff}"));
        let ids: std::collections::HashSet<u64> = twice.iter().map(|f| f.id).collect();
        assert_eq!(ids.len(), 6, "одинаковые строки списка раскрывались бы вместе");
        // чужой вывод без заголовков не должен ничего уронить
        assert!(split_diff("fatal: not a git repository").is_empty());
    }

    #[test]
    fn going_to_a_line_selects_exactly_it() {
        let text = "раз\r\nдва\r\n\r\nчетыре";
        let line = |n: usize| {
            let r = line_chars(text, n);
            text.chars().skip(r.start).take(r.len()).collect::<String>()
        };
        assert_eq!([line(1), line(2), line(3), line(4)], ["раз", "два", "", "четыре"]);
        // за концом файла — последний символ, а не паника
        assert_eq!(line_chars(text, 900), text.chars().count()..text.chars().count());
        let p = Preview { text: "a\nbb\n\nc".into(), lines: line_starts("a\nbb\n\nc"), ..Preview::default() };
        assert_eq!([p.line(0), p.line(1), p.line(2), p.line(3), p.line(9)], ["a", "bb", "", "c", ""]);
    }

    #[test]
    fn terminal_keeps_the_end_of_a_long_output() {
        let mut tab = super::super::TerminalTab {
            id: 1,
            title: String::new(),
            cmd_input: String::new(),
            output: "строка\n".repeat(30_000),
            running: true,
        };
        terminal_output(&mut tab, "конец\n");
        assert!(tab.output.len() <= TERMINAL_KEEP && tab.output.ends_with("конец\n"));
        assert!(tab.output.starts_with("строка\n") && !tab.running);
    }

    /// Сессия в папке `dir` с открытым файлом `a.txt`.
    fn opened(app: &mut App, dir: &Path) {
        app.code.new_session("t", Some(dir.to_path_buf()));
        testbed::settle(app);
        open_file_preview(app, "a.txt", &dir.join("a.txt"));
        testbed::settle(app);
        assert_eq!(app.code.preview.view, View::Edit);
    }

    fn typed(app: &mut App, text: &str) {
        (app.code.preview.text, app.code.preview.dirty) = (text.into(), true);
    }

    #[test]
    fn unsaved_edits_survive_a_switch_of_the_project() {
        let mut app = App::idle();
        let (a, b) = (testbed::folder("drafts-a"), testbed::folder("drafts-b"));
        fs::write(a.join("a.txt"), "диск").unwrap();
        opened(&mut app, &a);
        typed(&mut app, "моё");
        app.code.new_session("b", Some(b));
        testbed::settle(&mut app);
        assert!(app.code.selected_file.is_none(), "файл чужой папки закрыт");
        assert_eq!(app.code.preview.text, "");
        open_file_preview(&mut app, "a.txt", &a.join("a.txt"));
        testbed::settle(&mut app);
        let p = &app.code.preview;
        assert_eq!((p.text.as_str(), p.dirty, p.conflict), ("моё", true, false));
    }

    #[test]
    fn saving_never_overwrites_someone_elses_edit() {
        let mut app = App::idle();
        let dir = testbed::folder("save");
        let file = dir.join("a.txt");
        let disk = || fs::read_to_string(&file).unwrap();
        fs::write(&file, "старое").unwrap();
        opened(&mut app, &dir);
        // агент переписал файл; Ctrl+S в нетронутом файле ничего не возвращает
        fs::write(&file, "агент").unwrap();
        save_file(&mut app, "a.txt", false);
        assert_eq!(disk(), "агент");
        app.code.refresh_git();
        testbed::settle(&mut app);
        assert_eq!(app.code.preview.text, "агент", "нетронутый файл перечитан");

        typed(&mut app, "моё");
        fs::write(&file, "агент 2").unwrap();
        save_file(&mut app, "a.txt", false);
        assert_eq!(disk(), "агент 2");
        assert!(app.code.preview.conflict && app.code.preview.dirty);
        let shown = testbed::texts(&mut app, show_files);
        assert!(shown.iter().any(|t| t == tr("Записать мой текст")), "{shown:?}");
        save_file(&mut app, "a.txt", true);
        assert_eq!(disk(), "моё");
        // после записи отпечаток новый: следующая правка сохраняется без вопроса
        typed(&mut app, "моё 2");
        save_file(&mut app, "a.txt", false);
        assert_eq!((disk().as_str(), app.code.preview.conflict), ("моё 2", false));
    }

    #[test]
    fn a_draft_remembers_the_file_it_was_made_from() {
        let mut app = App::idle();
        let dir = testbed::folder("draft-stamp");
        let file = dir.join("a.txt");
        fs::write(&file, "старое").unwrap();
        opened(&mut app, &dir);
        typed(&mut app, "моё");
        close_file(&mut app);
        fs::write(&file, "агент").unwrap();
        open_file_preview(&mut app, "a.txt", &file);
        testbed::settle(&mut app);
        assert!(app.code.preview.conflict, "вопрос появляется сразу, а не при сохранении");
        save_file(&mut app, "a.txt", false);
        assert_eq!(fs::read_to_string(&file).unwrap(), "агент");
    }

    #[test]
    fn turns_can_be_undone_without_a_list_of_changes() {
        let mut app = App::idle();
        let dir = testbed::folder("turns");
        let id = app.code.new_session("t", Some(dir.clone()));
        let mut turn = bflink_code::checkpoints::Recorder::new(&id, &dir, "создай файл");
        let files = [("a.txt".to_string(), dir.join("a.txt"))];
        turn.before(&files).unwrap();
        fs::write(&files[0].1, "агент").unwrap();
        turn.after(&files);
        testbed::settle(&mut app);
        assert!(app.code.store.get(&id).unwrap().changes.is_empty());
        let shown = testbed::texts(&mut app, show_diff);
        assert!(shown.iter().any(|t| t == tr("Вернуть ход")), "{shown:?}");
    }
}
