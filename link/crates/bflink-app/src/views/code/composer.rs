//! Поле ввода: вложения, текст, параметры хода и отправка.
//!
//! Подсказки команд (`/…`) и файлов (`@…`) всплывают над полем и ничего не сдвигают;
//! ими можно пользоваться, не убирая рук с клавиатуры.

use std::ops::Range;
use std::path::Path;

use bflink_code::session::{AttachmentRef, Effort, OutputStyle, PermissionMode, Session, WorkMode};
use bflink_i18n::{tr, trs};
use eframe::egui::{
    self, pos2, text::CCursor, text::CCursorRange, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, EventFilter,
    FontId, Key, Label, Layout, Margin, Modifiers, PopupCloseBehavior, Rect, Response, RichText, Sense, Stroke, TextEdit, Ui,
};

use super::feed::WIDEST;
use super::live::Kind;
use super::parts::{self, Glyph};
use super::{entries, extensions, State};
use crate::app::App;
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{mix, segmented, soft_shadow};

const ROW: f32 = 27.0;
const MAX_SHOWN: usize = 60;

fn input_id() -> egui::Id {
    egui::Id::unique("bfcode-composer-input")
}

/// Что поле помнит между кадрами.
#[derive(Default)]
pub struct Memory {
    hints: Hints,
    /// Для этого слова подсказку закрыли клавишей Esc.
    dismissed: String,
    /// Поставить курсор на этот символ и вернуть фокус.
    cursor: Option<usize>,
}

/// Открытая подсказка.
#[derive(Default)]
struct Hints {
    /// Что подставить и пояснение.
    items: Vec<(String, String)>,
    word: Option<Word>,
    selected: usize,
    /// Выбранная строка сдвинулась с клавиатуры — её надо показать.
    follow: bool,
}

/// Недописанное слово под курсором, для которого есть подсказка.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    /// Место слова в тексте, символы.
    at: Range<usize>,
    text: String,
}

impl Word {
    fn under(text: &str, cursor: usize) -> Option<Self> {
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        let start = chars[..cursor].iter().rposition(|c| c.is_whitespace()).map_or(0, |i| i + 1);
        let word: String = chars[start..cursor].iter().collect();
        // команда бывает только в начале сообщения, файл — где угодно
        let known = (word.starts_with('/') && start == 0) || word.starts_with('@');
        known.then_some(Self { at: start..cursor, text: word })
    }
}

/// Подставляет текст в поле ввода и ставит курсор в конец.
pub fn fill(app: &mut App, text: String) {
    app.code.composer.cursor = Some(text.chars().count());
    app.code.input = text;
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let dropped: Vec<_> =
        ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
    for p in dropped {
        super::attach_path(app, &p);
    }
    let full = ui.available_width();
    let width = full.min(WIDEST);
    let at = ui.cursor().min + vec2(((full - width) * 0.5).floor(), 0.0);
    let mut column = parts::child_at(ui, "composer", at, width);
    column.spacing_mut().item_spacing.y = 4.0;
    let card = card(app, &mut column);
    status(app, &mut column);
    hints(app, &mut column, card);
    ui.advance_cursor_after_rect(column.min_rect());
}

fn card(app: &mut App, ui: &mut Ui) -> Rect {
    let id = input_id();
    let active_id = app.code.active_id.clone();
    let busy = app.code.is_busy(&active_id);
    let focused = ui.memory(|m| m.has_focus(id));
    let lit = motion::toggle(ui.ctx(), id.with("focus"), focused || busy, Dur::Base);
    let ring = if busy { theme::SIGNAL } else { theme::ACCENT };
    egui::Frame::new()
        .fill(mix(theme::BG1, theme::BG2, 0.35 + 0.4 * lit))
        .stroke(Stroke::new(1.0, mix(theme::LINE2, ring, 0.6 * lit)))
        .corner_radius(CornerRadius::same(theme::RADIUS + 2))
        .inner_margin(Margin { left: 12, right: 10, top: 10, bottom: 8 })
        .shadow(soft_shadow(ring, 0.35 * lit))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            attachments(app, ui, &active_id);
            input(app, ui, id);
            ui.add_space(2.0);
            controls(app, ui, &active_id, busy);
        })
        .response
        .rect
}

fn attachments(app: &mut App, ui: &mut Ui, active_id: &str) {
    let loading = app.code.jobs.busy("attach");
    let State { store, look, .. } = &mut app.code;
    let Some(list) = store.get(active_id).map(|s| &s.pending_attachments) else { return };
    if list.is_empty() && !loading {
        return;
    }
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for att in list {
            if pending(ui, &mut look.thumbs, att) {
                remove = Some(att.id.clone());
            }
        }
        if loading {
            parts::spinner(ui, 18.0, theme::SIGNAL);
            ui.label(RichText::new(tr("Читаю файл…")).size(12.5).color(theme::TEXT2));
        }
    });
    ui.add_space(4.0);
    if let Some(id) = remove {
        if let Some(s) = app.code.store.get_mut(active_id) {
            s.pending_attachments.retain(|a| a.id != id);
        }
        let _ = app.code.store.save_by_id(active_id);
    }
}

/// Прикреплённый файл до отправки. Возвращает `true`, когда его убирают.
fn pending(ui: &mut Ui, thumbs: &mut parts::Thumbs, att: &AttachmentRef) -> bool {
    egui::Frame::new()
        .fill(theme::BG2)
        .stroke(Stroke::new(1.0, theme::LINE2))
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin { left: 6, right: 2, top: 3, bottom: 3 })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if att.kind == "image" {
                    entries::picture(ui, thumbs, Path::new(&att.path), vec2(30.0, 24.0));
                } else {
                    parts::icon(ui, Glyph::Tool(Kind::Read), 15.0, theme::TEXT3);
                }
                ui.set_max_width(210.0);
                let name = RichText::new(&att.name).size(12.5).color(theme::TEXT);
                ui.add(Label::new(name).truncate()).on_hover_text(&att.summary);
                parts::icon_button(ui, Glyph::Cross, tr("Убрать"), false).clicked()
            })
            .inner
        })
        .inner
}

fn input(app: &mut App, ui: &mut Ui, id: egui::Id) {
    let State { composer, input, .. } = &mut app.code;
    let (send, word) = field(ui, composer, input, id);
    look_up(app, ui, word);
    if send {
        let id = app.code.active_id.clone();
        if can_send(app, &id) {
            super::send_active(app);
        }
    }
}

/// Поле и клавиши подсказки. Возвращает «отправить» и слово под курсором.
fn field(ui: &mut Ui, memory: &mut Memory, text: &mut String, id: egui::Id) -> (bool, Option<Word>) {
    hint_keys(ui, memory, text, id);
    if let Some(at) = memory.cursor.take() {
        let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(at))));
        state.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
    }
    let send = ui.memory(|m| m.has_focus(id)) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
    let out = egui::ScrollArea::vertical()
        .id_salt("input")
        .max_height((ui.ctx().content_rect().height() * 0.3).max(90.0))
        .show(ui, |ui| {
            // при открытой подсказке Esc и Tab относятся к ней: без этого Esc снимал бы
            // фокус с поля, а Tab уводил бы его на соседнюю кнопку
            let open = !memory.hints.items.is_empty();
            TextEdit::multiline(text)
                .id(id)
                .event_filter(EventFilter { tab: open, horizontal_arrows: true, vertical_arrows: true, escape: open })
                .frame(egui::Frame::NONE)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .font(FontId::proportional(14.5))
                .hint_text(tr("Опишите задачу. @ — файл проекта, / — команда или скилл"))
                .show(ui)
        })
        .inner;
    let cursor = out.cursor_range.map(|r| r.primary.index.0);
    (send, cursor.and_then(|c| Word::under(text, c)))
}

fn can_send(app: &App, id: &str) -> bool {
    let has_files = app.code.store.get(id).is_some_and(|s| !s.pending_attachments.is_empty());
    // пока файл читается, сообщение ушло бы без него
    !app.code.is_busy(id) && !app.code.jobs.busy("attach") && (has_files || !app.code.input.trim().is_empty())
}

// ------------------------------------------------------------ подсказки

fn commands() -> [(&'static str, &'static str); 24] {
    [
        ("/help", tr("Справка по командам")),
        ("/permissions", tr("Выбор режима разрешений")),
        ("/config", tr("Открыть настройки BFCode")),
        ("/compact", tr("Сжать контекст сессии")),
        ("/mcp", tr("Открыть MCP-коннекторы")),
        ("/ship", "Commit → Push → Create PR → watch"),
        ("/steward", tr("Следить за открытым PR")),
        ("/code-review", tr("Ревью изменений")),
        ("/security-review", tr("Проверка безопасности")),
        ("/arma", tr("Мод или миссия Arma 3")),
        ("/sqf", tr("Скрипт SQF для Arma 3")),
        ("/explain-usage", tr("Расход токенов и диска")),
        ("/loop", tr("Повторять задачу по интервалу")),
        ("/schedule", tr("Открыть планировщик задач")),
        ("/workflow", tr("Многоагентный workflow (ultracode)")),
        ("/docx", tr("Работа с документами Word")),
        ("/xlsx", tr("Работа с таблицами Excel/CSV")),
        ("/pdf", tr("Чтение и создание PDF")),
        ("/pptx", tr("Работа с презентациями")),
        ("/archive", tr("Работа с архивами ZIP/TAR")),
        ("/image", tr("Работа с изображениями")),
        ("/write", tr("Написание и редактура текстов")),
        ("/summarize", tr("Резюме документа или кода")),
        ("/tdd", tr("Разработка через тесты")),
    ]
}

impl Memory {
    /// Нужны ли новые строки подсказки для слова под курсором; `None` — всё уже показано.
    fn wanted(&mut self, word: Option<Word>) -> Option<Option<Word>> {
        // закрытая клавишей Esc подсказка молчит, пока слово не изменится
        let word = if word.as_ref().is_some_and(|w| w.text == self.dismissed) {
            None
        } else {
            self.dismissed.clear();
            word
        };
        let empty = word.is_some() && self.hints.items.is_empty();
        (self.hints.word != word || empty).then_some(word)
    }
}

/// Пересчитывает подсказку, когда слово под курсором изменилось.
fn look_up(app: &mut App, ui: &Ui, word: Option<Word>) {
    let Some(word) = app.code.composer.wanted(word) else { return };
    let items = match &word {
        None => Vec::new(),
        Some(w) if w.text.starts_with('/') => {
            let mut all: Vec<(String, String)> = commands().map(|(c, d)| (c.to_string(), d.to_string())).into();
            let dir = app.code.active_working_dir();
            let extra = extensions::slash_suggestions(ui.ctx(), &dir, app.code.settings.include_claude_files);
            for (c, d) in extra {
                if !all.iter().any(|(x, _)| *x == c) {
                    all.push((c, d));
                }
            }
            rank(all, &w.text[1..])
        }
        Some(w) => {
            if app.code.file_list.is_empty() && !app.code.jobs.busy("files") {
                app.code.refresh_files();
            }
            // путь с пробелом агент разобрал бы как два слова
            let files = app.code.file_list.iter().filter(|f| !f.contains(char::is_whitespace));
            rank(files.map(|f| (format!("@{f}"), String::new())).collect(), &w.text[1..])
        }
    };
    app.code.composer.hints = Hints { items, word, selected: 0, follow: true };
}

/// Сначала то, что начинается с набранного (само или имя файла), потом содержащее его.
fn rank(all: Vec<(String, String)>, needle: &str) -> Vec<(String, String)> {
    let needle = needle.to_lowercase();
    let mut out: Vec<(u8, (String, String))> = all
        .into_iter()
        .filter_map(|item| {
            let text = item.0[1..].to_lowercase();
            let name = text.rsplit('/').next().unwrap_or(&text);
            let order = match () {
                _ if text.starts_with(&needle) || name.starts_with(&needle) => 0,
                _ if text.contains(&needle) => 1,
                _ => return None,
            };
            Some((order, item))
        })
        .collect();
    out.sort_by_key(|(order, _)| *order);
    out.truncate(MAX_SHOWN);
    out.into_iter().map(|(_, item)| item).collect()
}

/// Клавиши подсказки. Забираем их до поля ввода, иначе стрелка сдвинула бы и курсор.
fn hint_keys(ui: &Ui, memory: &mut Memory, text: &mut String, id: egui::Id) {
    let hints = &mut memory.hints;
    let n = hints.items.len();
    if n == 0 || !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    let pressed = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
    if pressed(Key::ArrowDown) {
        hints.selected = (hints.selected + 1) % n;
        hints.follow = true;
    } else if pressed(Key::ArrowUp) {
        hints.selected = (hints.selected + n - 1) % n;
        hints.follow = true;
    } else if pressed(Key::Escape) {
        memory.dismissed = std::mem::take(hints).word.map(|w| w.text).unwrap_or_default();
    } else if pressed(Key::Tab) || pressed(Key::Enter) {
        let i = hints.selected;
        choose(memory, text, i);
    }
}

fn choose(memory: &mut Memory, text: &mut String, i: usize) {
    let hints = std::mem::take(&mut memory.hints);
    let (Some((item, _)), Some(word)) = (hints.items.get(i), hints.word) else { return };
    let (new, cursor) = replace(text, word.at, item);
    *text = new;
    memory.cursor = Some(cursor);
}

/// Заменяет слово целиком и возвращает место курсора после него и пробела.
fn replace(text: &str, at: Range<usize>, item: &str) -> (String, usize) {
    let head: String = text.chars().take(at.start).collect();
    let rest: String = text.chars().skip(at.end).skip_while(|c| !c.is_whitespace()).collect();
    let cursor = at.start + item.chars().count() + 1;
    (format!("{head}{item} {}", rest.strip_prefix(' ').unwrap_or(&rest)), cursor)
}

fn hints(app: &mut App, ui: &mut Ui, card: Rect) {
    let ctx = ui.ctx().clone();
    let id = egui::Id::unique("bfcode-hints");
    let open = !app.code.composer.hints.items.is_empty() && ctx.memory(|m| m.has_focus(input_id()));
    let shown = motion::toggle(&ctx, id, open, Dur::Base);
    if !open {
        // пустой список нечем показывать, пока он гаснет
        return;
    }
    let mut picked = None;
    // поля и обводка окошка — ещё 12
    let width = card.width().min(572.0) - 12.0;
    egui::Area::new(id)
        .order(egui::Order::Foreground)
        .pivot(Align2::LEFT_BOTTOM)
        .fixed_pos(card.left_top() + vec2(0.0, -6.0 + motion::offset(6.0) * (1.0 - shown)))
        .constrain_to(ctx.content_rect())
        .show(&ctx, |ui| {
            ui.multiply_opacity(shown);
            egui::Frame::new()
                .fill(theme::BG2)
                .stroke(Stroke::new(1.0, theme::LINE2))
                .corner_radius(CornerRadius::same(theme::RADIUS))
                .inner_margin(Margin::same(5))
                .shadow(soft_shadow(Color32::BLACK, 0.8))
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let hints = &mut app.code.composer.hints;
                    let mut area = egui::ScrollArea::vertical().max_height(ROW * 8.5).auto_shrink([false, true]);
                    if std::mem::take(&mut hints.follow) {
                        let at = hints.selected as f32 * ROW - ROW * 3.5;
                        area = area.vertical_scroll_offset(at.max(0.0));
                    }
                    area.show_rows(ui, ROW, hints.items.len(), |ui, rows| {
                        for i in rows {
                            let r = hint_row(ui, &hints.items[i], i == hints.selected);
                            // выделение идёт за мышью, только когда мышь двигают
                            if r.hovered() && ui.input(|i| i.pointer.velocity() != egui::Vec2::ZERO) {
                                hints.selected = i;
                            }
                            if r.clicked() {
                                picked = Some(i);
                            }
                        }
                    });
                });
        });
    if let Some(i) = picked {
        choose(&mut app.code.composer, &mut app.code.input, i);
    }
}

fn hint_row(ui: &mut Ui, (text, about): &(String, String), on: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::Button, ui.is_enabled(), on, text));
    if !ui.is_rect_visible(rect) {
        return r;
    }
    let p = ui.painter();
    if on {
        p.rect_filled(rect, CornerRadius::same(6), theme::BG3);
    }
    let color = if on { theme::TEXT } else { theme::TEXT2 };
    let at = pos2(rect.left() + 9.0, rect.center().y);
    if let Some(path) = text.strip_prefix('@') {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let end = p.text(at, Align2::LEFT_CENTER, name, FontId::proportional(13.5), color).right() + 8.0;
        p.with_clip_rect(rect).text(pos2(end, at.y), Align2::LEFT_CENTER, dir, FontId::proportional(12.0), theme::TEXT3);
        return r;
    }
    let end = p.text(at, Align2::LEFT_CENTER, text, FontId::monospace(12.5), color).right();
    // пояснения стоят ровным столбцом, кроме строк с длинным именем
    let from = (end + 12.0).max(rect.left() + 150.0);
    let mut job = egui::text::LayoutJob::simple_singleline(about.clone(), FontId::proportional(12.5), theme::TEXT3);
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.right() - 8.0 - from).max(0.0));
    let galley = p.layout_job(job);
    p.galley(pos2(from, at.y - galley.size().y * 0.5), galley, theme::TEXT3);
    r
}

// ------------------------------------------------------------ параметры и отправка

fn controls(app: &mut App, ui: &mut Ui, active_id: &str, busy: bool) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let ready = can_send(app, active_id);
        if send_button(ui, busy, ready).clicked() {
            if busy {
                super::stop_session(app, active_id);
            } else {
                super::send_active(app);
            }
        }
        ui.add_space(4.0);
        context_meter(app, ui, active_id);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            attach_menu(app, ui, active_id);
            // в узком окне подписи сокращаются до значков, но кнопки остаются все
            let roomy = ui.available_width() > 330.0;
            agent_menu(app, ui, active_id, roomy);
            permission_menu(app, ui, active_id);
            run_menu(app, ui, active_id, roomy);
        });
    });
}

/// Круглая кнопка: отправка, а во время хода — остановка на том же месте.
fn send_button(ui: &mut Ui, busy: bool, ready: bool) -> Response {
    let tip = if busy { tr("Остановить") } else { tr("Отправить (Ctrl+Enter)") };
    let sense = if busy || ready { Sense::click() } else { Sense::hover() };
    let (rect, r) = ui.allocate_exact_size(vec2(32.0, 32.0), sense);
    let r = r.on_hover_text(tip);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, busy || ready, tip));
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
    let live = motion::toggle(ui.ctx(), r.id.with("live"), busy || ready, Dur::Base);
    let stop = motion::toggle(ui.ctx(), r.id.with("stop"), busy, Dur::Base);
    let base = mix(theme::ACCENT, theme::BG3, stop);
    let fill = mix(theme::BG3, mix(base, theme::TEXT, 0.12 * hover), live);
    let p = ui.painter();
    let radius = 14.5 + 0.8 * hover * live;
    p.circle(rect.center(), radius, fill, Stroke::new(1.2, theme::SIGNAL.gamma_multiply(stop)));
    let color = mix(theme::TEXT3, mix(theme::ON_ACCENT, theme::SIGNAL, stop), live);
    let glyph = if busy { Glyph::Stop } else { Glyph::Up };
    parts::paint(p, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), glyph, color);
    if busy || ready { r.on_hover_cursor(CursorIcon::PointingHand) } else { r }
}

/// Сколько контекста модели занято, и кнопка сжатия рядом.
fn context_meter(app: &mut App, ui: &mut Ui, active_id: &str) {
    let (used, limit) = app.code.context_of(active_id);
    let share = used as f32 / limit as f32;
    let shown = motion::value(ui.ctx(), egui::Id::unique(("bfcode-context", active_id)), share, Dur::Emph);
    let color = context_color(shown);
    let squeeze = tr("Свернуть ранние сообщения в резюме без потери истории (/compact)");
    if parts::icon_button(ui, Glyph::Squeeze, squeeze, false).clicked() {
        super::compact_session(app, active_id);
    }
    let tip = trs(format!("Контекст: {} из {} символов", thousands(used), thousands(limit)));
    let percent = (shown * 100.0).round() as u32;
    let text = RichText::new(format!("{percent}%")).size(11.5);
    let text = if share >= WARN_AT { text.color(color) } else { text.color(theme::TEXT3) };
    ui.label(text).on_hover_text(&tip);
    // рядом с открытой панелью полоска наезжала бы на кнопки; процент остаётся всегда
    if ui.available_width() > 280.0 {
        parts::bar(ui, 44.0, shown, color).on_hover_text(&tip);
    }
}

const WARN_AT: f32 = 0.75;
const FULL_AT: f32 = 0.92;

/// Цвет меняется постепенно: резкая смена на границе читалась бы как ошибка.
fn context_color(share: f32) -> Color32 {
    let part = |from: f32| ((share - from) / 0.05).clamp(0.0, 1.0);
    mix(mix(theme::SIGNAL, theme::WARN, part(WARN_AT - 0.05)), theme::ERR, part(FULL_AT - 0.05))
}

fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Кнопка со списком: значок, подпись и стрелка.
fn picker(ui: &mut Ui, glyph: Option<Glyph>, text: &str, tint: Color32, tip: &str, strong: bool) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.5), theme::TEXT2);
    let lead = if glyph.is_some() { 20.0 } else { 0.0 };
    let gap = if text.is_empty() { 0.0 } else { 4.0 };
    let size = vec2(8.0 + lead + galley.size().x + gap + 16.0, 26.0);
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::ComboBox, ui.is_enabled(), text));
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
    let p = ui.painter();
    let round = CornerRadius::same(theme::RADIUS_S);
    let fill = if strong { mix(theme::BG2, tint, 0.14 + 0.06 * hover) } else { theme::BG3.gamma_multiply(hover) };
    p.rect_filled(rect, round, fill);
    let color = if strong { mix(tint, theme::TEXT, 0.25) } else { mix(theme::TEXT2, theme::TEXT, hover) };
    if let Some(g) = glyph {
        let at = Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(14.0, 14.0));
        parts::paint(p, at, g, if strong { tint } else { color });
    }
    p.galley_with_override_text_color(pos2(rect.left() + 8.0 + lead, rect.center().y - galley.size().y * 0.5), galley, color);
    let mark = Rect::from_center_size(pos2(rect.right() - 11.0, rect.center().y), vec2(9.0, 9.0));
    parts::paint(p, mark, Glyph::Chevron(1.0), theme::TEXT3);
    r
}

/// Строка меню с названием и пояснением под ним.
fn option(ui: &mut Ui, title: &str, about: &str, tint: Color32, on: bool) -> bool {
    let width = ui.available_width();
    let about = (!about.is_empty())
        .then(|| ui.painter().layout(about.to_string(), FontId::proportional(12.0), theme::TEXT3, width - 38.0));
    let height = 26.0 + about.as_ref().map_or(0.0, |g| g.size().y + 5.0);
    let (rect, r) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::MenuItemRadio, ui.is_enabled(), on, title));
    let p = ui.painter();
    if r.hovered() || r.has_focus() {
        p.rect_filled(rect, CornerRadius::same(6), theme::BG3);
    }
    if on {
        let at = Rect::from_center_size(pos2(rect.left() + 13.0, rect.top() + 13.0), vec2(13.0, 13.0));
        parts::paint(p, at, Glyph::Check, theme::ACCENT);
    }
    p.text(pos2(rect.left() + 28.0, rect.top() + 13.0), Align2::LEFT_CENTER, title, FontId::proportional(13.5), tint);
    if let Some(g) = about {
        p.galley(pos2(rect.left() + 28.0, rect.top() + 24.0), g, theme::TEXT3);
    }
    r.clicked()
}

fn attach_menu(app: &mut App, ui: &mut Ui, active_id: &str) {
    let r = parts::icon_button(ui, Glyph::Clip, tr("Прикрепить файлы, фото, документы, таблицы или архивы"), false);
    egui::Popup::menu(&r).show(|ui| {
        ui.set_width(230.0);
        ui.spacing_mut().item_spacing.y = 1.0;
        if option(ui, tr("Файлы…"), "", theme::TEXT, false) {
            ui.close();
            let files = rfd::FileDialog::new().set_title(tr("Выберите файлы для BFCode")).pick_files();
            for f in files.unwrap_or_default() {
                super::attach_path(app, &f);
            }
        }
        if option(ui, tr("Картинка из буфера обмена"), "", theme::TEXT, false) {
            super::paste_clipboard_image(app);
        }
        if option(ui, tr("Сменить папку проекта…"), "", theme::TEXT, false) {
            ui.close();
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                if let Some(s) = app.code.store.get_mut(active_id) {
                    s.root_dir = Some(dir.to_string_lossy().into_owned());
                }
                let _ = app.code.store.save_by_id(active_id);
                app.code.refresh_git();
            }
        }
    });
}

/// Роль агента: субагент, чьи указания действуют на всю сессию.
fn agent_menu(app: &mut App, ui: &mut Ui, active_id: &str, roomy: bool) {
    let chosen = app.code.store.get(active_id).and_then(|s| s.agent_profile.clone());
    let text = match &chosen {
        Some(name) => name.as_str(),
        None if roomy => tr("Агент"),
        None => "",
    };
    let tip = tr("Роль агента в этой сессии");
    let r = picker(ui, Some(Glyph::Tool(Kind::Agent)), text, theme::ACCENT, tip, chosen.is_some());
    let mut pick: Option<Option<String>> = None;
    egui::Popup::menu(&r).id(egui::Id::unique("bfcode-agent-menu")).show(|ui| {
        ui.set_width(330.0);
        ui.spacing_mut().item_spacing.y = 1.0;
        let dir = app.code.active_working_dir();
        let agents = extensions::subagents(ui.ctx(), &dir, app.code.settings.include_claude_files);
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            if option(ui, tr("Обычный"), tr("Без особой роли, все инструменты"), theme::TEXT, chosen.is_none()) {
                pick = Some(None);
            }
            for (name, about) in &agents {
                let on = chosen.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(name));
                let about: String = about.chars().take(160).collect();
                if option(ui, name, &about, theme::TEXT, on) {
                    pick = Some(Some(name.clone()));
                }
            }
        });
    });
    if let Some(profile) = pick {
        change(app, active_id, |s| s.agent_profile = profile);
    }
}

fn permission_color(mode: PermissionMode) -> Color32 {
    match mode {
        PermissionMode::Bypass => theme::ERR,
        PermissionMode::Auto => theme::WARN,
        PermissionMode::Plan => theme::SIGNAL,
        PermissionMode::AutoEdit => theme::OK,
        PermissionMode::Ask => theme::TEXT,
    }
}

fn permission_menu(app: &mut App, ui: &mut Ui, active_id: &str) {
    let Some(mode) = app.code.store.get(active_id).map(|s| s.permission_mode) else { return };
    let quiet = mode == PermissionMode::Ask;
    let r = picker(ui, None, mode.label(), permission_color(mode), tr("Что агент делает без вопроса"), !quiet);
    let mut pick = None;
    egui::Popup::menu(&r).show(|ui| {
        ui.set_width(330.0);
        ui.spacing_mut().item_spacing.y = 1.0;
        for m in PermissionMode::ALL {
            if option(ui, m.label(), m.description(), permission_color(m), m == mode) {
                pick = Some(m);
            }
        }
    });
    match pick {
        // опасный режим включается только после отдельного вопроса
        Some(PermissionMode::Bypass) if mode != PermissionMode::Bypass => {
            app.code.bypass_confirm_for = Some(active_id.to_string());
        }
        Some(m) => change(app, active_id, |s| s.permission_mode = m),
        None => {}
    }
}

/// Остальные параметры хода: глубина, стиль, место выполнения и модель.
fn run_menu(app: &mut App, ui: &mut Ui, active_id: &str, roomy: bool) {
    let Some(s) = app.code.store.get(active_id) else { return };
    let (address, ready) = super::resolve_endpoint(app, s);
    let who = super::endpoint_label(app, &address);
    let address = trs(format!("Адрес модели: {address}"));
    let address = if who.is_empty() { address } else { format!("{who}\n{address}") };
    let mut text = if roomy { s.effort.label().to_string() } else { String::new() };
    if s.fast_mode && roomy {
        text = tr("Быстро").into();
    }
    let (mut effort, mut style, mut fast, mut awake) = (s.effort, s.output_style, s.fast_mode, s.keep_awake);
    let mut model = s.model.clone();
    let mut mode = None;
    let current = s.work_mode.clone();
    let r = picker(ui, Some(Glyph::Sliders), &text, theme::TEXT2, tr("Глубина, стиль ответа, место выполнения и модель"), false);
    if !ready {
        // точка на значке: ответить пока некому
        ui.painter().circle_filled(r.rect.left_top() + vec2(24.0, 5.5), 2.5, theme::WARN);
    }
    egui::Popup::menu(&r).id(egui::Id::unique("bfcode-run-menu")).close_behavior(PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        egui::Frame::new().inner_margin(Margin::same(6)).show(ui, |ui| {
            ui.set_width(340.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            caption(ui, tr("Глубина рассуждений"));
            segmented(ui, "effort", &mut effort, &Effort::ALL.map(|e| (e, e.label())));
            caption(ui, tr("Стиль ответа"));
            segmented(ui, "style", &mut style, &OutputStyle::ALL.map(|o| (o, o.label())));
            ui.checkbox(&mut fast, tr("Быстрый режим: меньше шагов и токенов"));
            ui.checkbox(&mut awake, tr("Не давать ПК уснуть, пока агент работает"));
            ui.separator();
            caption(ui, tr("Модель"));
            ui.horizontal(|ui| {
                let color = if ready { theme::OK } else { theme::WARN };
                let (dot, r) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.5, color);
                r.on_hover_text(if ready { tr("Модель доступна") } else { tr("Адрес модели не задан или недоступен") });
                let field = TextEdit::singleline(&mut model).desired_width(f32::INFINITY);
                ui.add(field.hint_text(tr("модель (авто)"))).on_hover_text(address);
            });
            caption(ui, tr("Где выполнять"));
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                mode = places(app, ui, active_id, &current);
            });
        });
    });
    let Some(s) = app.code.store.get(active_id) else { return };
    let same = (s.effort, s.output_style, s.fast_mode, s.keep_awake) == (effort, style, fast, awake);
    if same && s.model == model && mode.is_none() {
        return;
    }
    change(app, active_id, |s| {
        (s.effort, s.output_style, s.fast_mode, s.keep_awake, s.model) = (effort, style, fast, awake, model);
        if let Some(m) = mode {
            run_at(s, m);
        }
    });
}

/// Место выполнения выбрано в меню. Ни облака, ни чужого адреса среди этих мест нет, поэтому
/// сессия возвращается к своей модели: иначе запросы, файлы и ключ по-прежнему уходили бы туда.
fn run_at(s: &mut Session, place: WorkMode) {
    let foreign = !s.endpoint.trim().is_empty() && !bflink_code::is_loopback(s.endpoint.trim());
    if foreign {
        s.endpoint.clear();
    }
    if foreign || s.provider_id != "local" {
        // имя модели относилось к тому серверу
        s.provider_id = "local".into();
        s.model.clear();
    }
    s.work_mode = place;
}

fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(theme::TEXT3));
}

fn places(app: &mut App, ui: &mut Ui, active_id: &str, current: &WorkMode) -> Option<WorkMode> {
    let mut pick = None;
    // отмечено то, куда на самом деле уходят запросы, а не только режим папки
    let provider = app.code.store.get(active_id).map(|s| s.provider_id.clone()).filter(|p| p != "local");
    let away = app.code.store.get(active_id).and_then(super::own_remote).map(str::to_string);
    let here = provider.is_none() && away.is_none();
    if option(ui, tr("Локально"), "", theme::TEXT, here && matches!(current, WorkMode::Local)) {
        pick = Some(WorkMode::Local);
    }
    if let Some(address) = &away {
        option(ui, tr("Модель на другой машине"), address, theme::TEXT, true);
    }
    if let WorkMode::Worktree { branch, .. } = current {
        option(ui, &format!("Worktree: {branch}"), "", theme::TEXT, true);
    }
    for m in &app.cfg.machines {
        let on = provider.is_none() && matches!(current, WorkMode::LanMachine { machine_id, .. } if *machine_id == m.id);
        if option(ui, &format!("LAN: {}", m.name), "", theme::TEXT, on) {
            pick = Some(WorkMode::LanMachine { machine_id: m.id.clone(), machine_name: m.name.clone() });
        }
    }
    for p in &app.code.env.ssh_profiles {
        let on = matches!(current, WorkMode::Ssh { profile_id, .. } if *profile_id == p.id);
        if option(ui, &format!("SSH: {}", p.label), "", theme::TEXT, on) {
            pick = Some(WorkMode::Ssh { profile_id: p.id.clone(), label: p.label.clone() });
        }
    }
    if let WorkMode::Cloud { label, .. } = current {
        option(ui, label, "", theme::TEXT, true);
    } else if let Some(p) = provider.and_then(|id| app.code.env.providers.iter().find(|p| p.id == id)) {
        option(ui, &p.name, "", theme::TEXT, true);
    }
    if option(ui, tr("Новый Worktree…"), "", theme::TEXT, false) {
        app.code.worktree_modal = Some((active_id.to_string(), String::new()));
        ui.close();
    }
    if option(ui, tr("Облако / внешний API…"), "", theme::TEXT, false) {
        app.code.cloud_modal = Some(active_id.to_string());
        ui.close();
    }
    pick
}

fn change(app: &mut App, id: &str, edit: impl FnOnce(&mut Session)) {
    if let Some(s) = app.code.store.get_mut(id) {
        edit(s);
    }
    let _ = app.code.store.save_by_id(id);
}

/// Строка под полем: сообщение программы или подсказка, справа расход токенов.
fn status(app: &mut App, ui: &mut Ui) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 20.0), Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let used = app.code.store.get(&app.code.active_id).map_or(0, |s| s.token_usage.total());
        let small = |t: String| RichText::new(t).size(11.5).color(theme::TEXT3);
        if used > 0 {
            ui.label(small(trs(format!("{} ток.", thousands(used as usize)))));
        }
        let own = app.code.settings.custom_status_line.trim();
        if !own.is_empty() {
            ui.label(small(own.to_string()));
        }
        let id = egui::Id::unique("bfcode-note");
        let t = motion::toggle(ui.ctx(), id, !app.code.note.is_empty(), Dur::Base);
        if app.code.note.is_empty() {
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(12.0);
                ui.add(Label::new(small(tr("Ctrl+Enter — отправить").into())).truncate());
            });
            return;
        }
        if parts::icon_button(ui, Glyph::Cross, tr("Скрыть сообщение"), false).clicked() {
            app.code.note.clear();
            return;
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add_space(12.0);
            ui.multiply_opacity(t);
            // ответ git бывает на десяток строк: здесь первая, остальное — в подсказке
            let first = app.code.note.lines().next().unwrap_or("");
            let text = RichText::new(first).size(12.5).color(theme::WARN);
            let r = ui.add(Label::new(text).truncate());
            if first.len() < app.code.note.trim_end().len() {
                r.on_hover_text(&app.code.note);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_follow_the_word_under_the_cursor() {
        let word = |text: &str, at| Word::under(text, at).map(|w| (w.at, w.text));
        assert_eq!(word("/com", 4), Some((0..4, "/com".into())));
        assert_eq!(word("/compact сейчас", 12), None);
        // путь внутри текста — не команда
        assert_eq!(word("открой /etc", 11), None);
        assert_eq!(word("сравни @src/ma и @b", 14), Some((7..14, "@src/ma".into())));
        assert_eq!(word("почта a@b", 9), None);
        assert_eq!(word("", 5), None);
    }

    #[test]
    fn choosing_replaces_the_whole_word() {
        assert_eq!(replace("/com", 0..4, "/compact"), ("/compact ".into(), 9));
        // курсор стоял посреди слова: хвост старого имени остаться не должен
        let (text, cursor) = replace("сравни @src/main.rs с тестом", 7..11, "@src/lib.rs");
        assert_eq!(text, "сравни @src/lib.rs с тестом");
        assert_eq!(text.chars().nth(cursor), Some('с'));
    }

    #[test]
    fn the_popup_is_driven_from_the_keyboard() {
        let ctx = egui::Context::default();
        let id = input_id();
        let mut memory = Memory { cursor: Some(1), ..Default::default() };
        let mut text = String::from("/");
        let mut press = |memory: &mut Memory, key: Option<Key>| {
            let press = |pressed| {
                key.map(|key| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE })
            };
            let mut has_focus = false;
            // клавиша и два спокойных кадра: фокус переходит с опозданием
            for events in [press(true), press(false), None] {
                let input = egui::RawInput { events: events.into_iter().collect(), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    let (_, word) = field(ui, memory, &mut text, id);
                    let _ = ui.button("рядом");
                    if let Some(word) = memory.wanted(word) {
                        let all = ["/help", "/compact", "/mcp"].map(|c| (c.to_string(), String::new())).into();
                        let items = word.as_ref().map_or(Vec::new(), |w| rank(all, &w.text[1..]));
                        memory.hints = Hints { items, word, selected: 0, follow: true };
                    }
                    has_focus = ui.memory(|m| m.has_focus(id));
                });
                out.textures_delta.clear();
            }
            (memory.hints.items.len(), memory.hints.selected, text.clone(), has_focus)
        };
        assert_eq!(press(&mut memory, None), (3, 0, "/".into(), true));
        assert_eq!(press(&mut memory, Some(Key::ArrowDown)), (3, 1, "/".into(), true));
        assert_eq!(press(&mut memory, Some(Key::Escape)), (0, 0, "/".into(), true), "Esc закрывает подсказку, а не поле");
        assert_eq!(press(&mut memory, None).0, 0, "закрытая подсказка не должна открыться сама");
        memory = Memory { cursor: Some(1), ..Default::default() };
        press(&mut memory, None);
        press(&mut memory, Some(Key::ArrowUp));
        assert_eq!(press(&mut memory, Some(Key::Tab)), (0, 0, "/mcp ".into(), true), "Tab подставляет и остаётся в поле");
    }

    #[test]
    fn file_names_come_before_folders() {
        let list = ["@docs/notes/a.md", "@src/main.rs", "@main/x.txt", "@src/domain.rs"];
        let got = rank(list.map(|f| (f.to_string(), String::new())).into(), "MAIN");
        let got: Vec<&str> = got.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(got, ["@src/main.rs", "@main/x.txt", "@src/domain.rs"]);
    }

    #[test]
    fn numbers_are_grouped_and_the_meter_warns() {
        assert_eq!([thousands(7), thousands(1_000), thousands(1_234_567)], ["7", "1 000", "1 234 567"]);
        assert_eq!(context_color(0.3), mix(theme::SIGNAL, theme::WARN, 0.0));
        assert_eq!(context_color(0.8), mix(theme::WARN, theme::ERR, 0.0));
        assert_eq!(context_color(1.4), theme::ERR);
    }

    #[test]
    fn choosing_a_place_takes_the_session_out_of_the_cloud() {
        let mut app = App::idle();
        let cloud = app.code.env.add_provider("Облако".into(), "https://cloud.example/v1".into(), "big".into(), false);
        app.code.secrets.provider_keys.insert(cloud.clone(), "key".into());
        let id = app.code.new_session("t", None);
        change(&mut app, &id, |s| {
            s.work_mode = WorkMode::Cloud { profile_id: cloud.clone(), label: "Облако".into(), branch: String::new() };
            (s.provider_id, s.model) = (cloud.clone(), "big".into());
        });
        let to = |app: &App| super::super::resolve_endpoint(app, app.code.store.get(&id).unwrap()).0;
        assert_eq!(to(&app), "https://cloud.example/v1");
        let lan = WorkMode::LanMachine { machine_id: "m".into(), machine_name: "m".into() };
        for place in [WorkMode::Local, lan] {
            change(&mut app, &id, |s| {
                s.provider_id = cloud.clone();
                run_at(s, place.clone());
            });
            let s = app.code.store.get(&id).unwrap();
            assert!(bflink_code::is_loopback(&to(&app)), "{place:?} → {}", to(&app));
            assert!(s.model.is_empty() && !app.code.secrets.provider_keys.contains_key(&s.provider_id));
        }
        // адрес чужой машины остался от `bfcode run --endpoint`
        for address in ["http://192.168.0.50:8080", "https://models.example"] {
            change(&mut app, &id, |s| {
                (s.endpoint, s.work_mode, s.model) = (address.into(), WorkMode::Local, "far-model".into());
            });
            assert_eq!(to(&app), address);
            let menu = |app: &mut App, ui: &mut Ui| drop(places(app, ui, &id, &WorkMode::Local));
            assert!(super::super::testbed::texts(&mut app, menu).iter().any(|t| t == address));
            change(&mut app, &id, |s| run_at(s, WorkMode::Local));
            assert!(bflink_code::is_loopback(&to(&app)), "{address} → {}", to(&app));
            assert!(app.code.store.get(&id).unwrap().model.is_empty(), "модель чужого сервера не остаётся");
            assert!(!super::super::testbed::texts(&mut app, menu).iter().any(|t| t == address));
        }
        change(&mut app, &id, |s| {
            s.endpoint = "http://127.0.0.1:9090".into();
            run_at(s, WorkMode::Local);
        });
        assert_eq!(to(&app), "http://127.0.0.1:9090", "свой сервер на этом ПК остаётся");
        change(&mut app, &id, |s| s.endpoint.clear());
        // модель, выбранная для этого ПК, при смене места остаётся
        change(&mut app, &id, |s| {
            s.model = "local-model".into();
            run_at(s, WorkMode::Local);
        });
        assert_eq!(app.code.store.get(&id).unwrap().model, "local-model");
    }
}
