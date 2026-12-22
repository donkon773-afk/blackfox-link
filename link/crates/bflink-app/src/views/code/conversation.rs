//! Центральная область: шапка сессии, полосы плана и задач, лента переписки или приветствие,
//! второй столбец (Split view) и приёмник перетаскивания в него.

use bflink_code::session::{EntryKind, Session, SideSessionCard, TaskStatus};
use bflink_i18n::{tr, trs};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, CornerRadius, CursorIcon, FontId, Label, Layout, Rect, RichText,
    Sense, Stroke, StrokeKind, Ui,
};

use super::entries::{self, Canvas, Item};
use super::feed::{Feed, WIDEST};
use super::live::Kind;
use super::parts::{self, Glyph};
use super::State;
use crate::app::{App, Tab};
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{glow_button, mix, pill};

pub enum ConvAction {
    RunPrompt(String, String), // (session_id, prompt)
    /// Подставить текст в поле ввода и поставить туда курсор.
    Compose(String),
    ApprovePlan(String),
    RejectPlan(String),
    SpawnSide(String, SideSessionCard),
    DoSideInline(String, String, String), // (session_id, card_id, prompt)
    OpenSaveScratch(String),
    PickFolder(String),
    CreateBranch(String, String),
    SwapSplit,
    CloseSplit,
    FocusSession(String),
    AddChapter(String),
    OpenLaunch,
}

/// Лента одной сессии вместе с тем, что стоит в её строках.
#[derive(Default)]
pub struct Thread {
    pub feed: Feed,
    items: Vec<Item>,
}

/// Перетаскиваемая сессия. Отдельный тип, чтобы не принять за неё чужое перетаскивание.
pub struct DragSession(pub String);

pub fn show(app: &mut App, ui: &mut Ui) {
    let area = ui.max_rect();
    let active_id = app.code.active_id.clone();
    let split_id = app.code.split_id.clone().filter(|id| app.code.store.get(id).is_some());
    let mut actions = Vec::new();

    if let Some(sid) = split_id {
        let gap = 16.0;
        let half = ((area.width() - gap) * 0.5).floor();
        let left = Rect::from_min_size(area.min, vec2(half, area.height()));
        let right = Rect::from_min_max(pos2(area.right() - half, area.top()), area.max);
        ui.painter().vline(area.center().x, area.y_range(), Stroke::new(1.0, theme::LINE));
        for (rect, id, main) in [(left, &active_id, true), (right, &sid, false)] {
            let mut pane = ui.new_child(egui::UiBuilder::new().id_salt(main).max_rect(rect));
            pane.shrink_clip_rect(rect.expand(2.0));
            draw_pane(app, &mut pane, id, main, true, &mut actions);
        }
        ui.advance_cursor_after_rect(area);
    } else {
        draw_pane(app, ui, &active_id, true, false, &mut actions);
    }
    drop_zone(app, ui, area, &active_id);

    for act in actions {
        apply_action(app, act);
    }
}

/// Правая половина переписки принимает сессию из списка. В других местах отпустить её
/// можно без последствий.
fn drop_zone(app: &mut App, ui: &Ui, area: Rect, active_id: &str) {
    let ctx = ui.ctx();
    let Some(dragged) = egui::DragAndDrop::payload::<DragSession>(ctx).filter(|d| d.0 != active_id) else {
        return;
    };
    let zone = Rect::from_min_max(pos2(area.center().x, area.top()), area.max).shrink(8.0);
    let over = ctx.pointer_hover_pos().is_some_and(|p| zone.contains(p));
    let t = motion::toggle(ctx, ui.scope_id().with("drop"), over, Dur::Fast);
    let layer = egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("drop-layer"));
    let p = ctx.layer_painter(layer);
    p.rect(
        zone,
        CornerRadius::same(theme::RADIUS),
        mix(theme::BG1, theme::SIGNAL, 0.05 + 0.10 * t).gamma_multiply(0.88),
        Stroke::new(1.0 + t, theme::SIGNAL.gamma_multiply(0.45 + 0.5 * t)),
        StrokeKind::Inside,
    );
    let mark = Rect::from_center_size(zone.center() - vec2(0.0, 18.0), vec2(26.0, 26.0));
    parts::paint(&p, mark, Glyph::Right, theme::SIGNAL);
    p.text(
        zone.center() + vec2(0.0, 12.0),
        Align2::CENTER_CENTER,
        tr("Открыть рядом"),
        FontId::proportional(14.0),
        theme::TEXT,
    );
    if over && ctx.input(|i| i.pointer.any_released()) {
        app.code.split_id = Some(dragged.0.clone());
        egui::DragAndDrop::clear_payload(ctx);
    }
}

fn draw_pane(app: &mut App, ui: &mut Ui, id: &str, is_primary: bool, in_split: bool, actions: &mut Vec<ConvAction>) {
    let Some(session) = app.code.store.get(id) else {
        ui.label(RichText::new(tr("Выберите или создайте сессию слева.")).color(theme::TEXT3));
        return;
    };
    let empty = session.entries.is_empty() && !app.code.is_busy(id);
    let model_ready = !empty || super::resolve_endpoint(app, session).1;

    let State { store, live, look, threads, jump_to_entry, busy_flags, scratch_files, .. } = &mut app.code;
    let Some(session) = store.get(id) else { return };
    let busy = busy_flags.contains_key(id);
    ui.spacing_mut().item_spacing.y = 6.0;
    header(ui, session, is_primary, in_split, *scratch_files && is_primary, jump_to_entry, actions);
    banners(ui, session, look, busy, actions);

    if empty {
        egui::ScrollArea::vertical()
            .id_salt(("bfcode-welcome", id))
            .auto_shrink([false, false])
            .show(ui, |ui| welcome(ui, session, model_ready, actions));
        return;
    }

    let thread = threads.entry(id.to_string()).or_default();
    let items = &mut thread.items;
    let now = ui.input(|i| i.time);
    thread.feed.rows(now, entries::stamp(session, look, busy), &look.calm, || {
        let (list, rows) = entries::layout(session, look, busy);
        *items = list;
        rows
    });
    if is_primary {
        if let Some(entry) = jump_to_entry.take().and_then(|i| items.iter().position(|it| it.holds(i))) {
            if let Some(first) = items[entry].first() {
                thread.feed.jump_to(entries::entry_key(&session.entries[first].id));
            }
        }
    }
    let mut canvas = Canvas { session, look, live: live.get_mut(id), busy, actions };
    thread.feed.show(ui, &mut |ui, i| items.get(i).map_or(0.0, |item| canvas.draw(ui, item)));
}

fn header(
    ui: &mut Ui,
    s: &Session,
    is_primary: bool,
    in_split: bool,
    scratch_files: bool,
    jump: &mut Option<usize>,
    actions: &mut Vec<ConvAction>,
) {
    let row = ui.available_rect_before_wrap().with_max_y(ui.cursor().top() + 30.0);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if in_split && !is_primary && parts::icon_button(ui, Glyph::Cross, tr("Закрыть Split view"), false).clicked() {
            actions.push(ConvAction::CloseSplit);
        }
        if in_split && is_primary && parts::icon_button(ui, Glyph::Right, tr("Поменять местами"), false).clicked() {
            actions.push(ConvAction::SwapSplit);
        }
        if is_primary {
            chapters(ui, s, jump, actions);
        }
        if s.is_scratch() {
            if parts::quiet(ui, Some(Glyph::Folder), tr("Выбрать папку…"), tr("Открыть/сменить папку проекта")).clicked() {
                actions.push(ConvAction::PickFolder(s.id.clone()));
            }
            if scratch_files && parts::quiet(ui, None, tr("Сохранить файлы…"), "").clicked() {
                actions.push(ConvAction::OpenSaveScratch(s.id.clone()));
            }
        }
        // значки помещаются не всегда: название важнее
        if ui.available_width() > 230.0 {
            if let Some(pr) = s.pr_number {
                pill(ui, theme::ACCENT, &format!("PR #{pr}"));
            }
            if !s.branch.is_empty() && s.branch.chars().count() < 28 {
                pill(ui, theme::OK, &s.branch);
            }
            if !matches!(s.work_mode, bflink_code::session::WorkMode::Local) {
                pill(ui, theme::SIGNAL, &s.work_mode.label());
            }
            // папка своя, а запросы уходят наружу: например, worktree сессии из облака
            if s.provider_id != "local" && !matches!(s.work_mode, bflink_code::session::WorkMode::Cloud { .. }) {
                pill(ui, theme::WARN, tr("Облачная модель"));
            }
            if let Some(address) = super::own_remote(s) {
                pill(ui, theme::WARN, bflink_code::util::clip_chars(address, 40));
            }
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let color = if is_primary { theme::TEXT } else { theme::TEXT2 };
            let title = Label::new(parts::strong(ui, &s.title, 14.5).color(color)).truncate().sense(Sense::click());
            let r = ui.add(title);
            if in_split && !is_primary && r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(ConvAction::FocusSession(s.id.clone()));
            }
        });
    });
    let color = if is_primary && in_split { theme::ACCENT.gamma_multiply(0.6) } else { theme::LINE };
    ui.painter().hline(row.x_range(), row.bottom() + 2.0, Stroke::new(1.0, color));
    ui.add_space(4.0);
}

/// Оглавление: главы, которые отметил агент или пользователь.
fn chapters(ui: &mut Ui, s: &Session, jump: &mut Option<usize>, actions: &mut Vec<ConvAction>) {
    let r = parts::icon_button(ui, Glyph::List, tr("Оглавление"), false);
    egui::Popup::menu(&r).show(|ui| {
        ui.set_min_width(200.0);
        ui.set_max_width(320.0);
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for ch in &s.chapters {
                if ui.add(egui::Button::new(&ch.title).truncate().frame(false)).clicked() {
                    *jump = Some(ch.entry_index);
                }
            }
        });
        if !s.chapters.is_empty() {
            ui.separator();
        }
        if ui.add(egui::Button::new(tr("+ Глава")).frame(false)).clicked() {
            actions.push(ConvAction::AddChapter(s.id.clone()));
        }
    });
}

fn banners(ui: &mut Ui, s: &Session, look: &mut entries::Look, busy: bool, actions: &mut Vec<ConvAction>) {
    let id = egui::Id::unique(("bfcode-banner", &s.id));
    parts::reveal(ui, id.with("branch"), s.suggested_branch.is_some(), |ui| {
        let Some(branch) = &s.suggested_branch else { return };
        parts::banner(ui, theme::WARN, |ui| {
            let right = |ui: &mut Ui| {
                if ui.button(tr("Создать ветку")).clicked() {
                    actions.push(ConvAction::CreateBranch(s.id.clone(), branch.clone()));
                }
            };
            parts::split_row(ui, 28.0, right, |ui| {
                parts::icon(ui, Glyph::Tool(Kind::Git), 15.0, theme::WARN);
                let text = trs(format!("Предлагаемая ветка для правок: {branch}"));
                ui.add(Label::new(RichText::new(text).color(theme::TEXT2)).truncate());
            });
        });
        ui.add_space(6.0);
    });

    parts::reveal(ui, id.with("plan"), s.pending_plan.is_some(), |ui| {
        let Some(plan) = &s.pending_plan else { return };
        parts::banner(ui, theme::SIGNAL, |ui| {
            ui.horizontal(|ui| {
                parts::icon(ui, Glyph::Tool(Kind::Plan), 15.0, theme::SIGNAL);
                ui.label(parts::strong(ui, tr("План готов к утверждению"), 13.5));
            });
            // длинный план не должен вытеснить переписку
            let limit = (ui.ctx().content_rect().height() * 0.36).max(140.0);
            egui::ScrollArea::vertical().id_salt("plan").max_height(limit).show(ui, |ui| {
                look.md.show(ui, super::feed::key(("plan", &s.id)), plan);
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if glow_button(ui, !busy, tr("Утвердить и выполнить")).clicked() {
                    actions.push(ConvAction::ApprovePlan(s.id.clone()));
                }
                if ui.button(tr("Отклонить план")).clicked() {
                    actions.push(ConvAction::RejectPlan(s.id.clone()));
                }
            });
        });
        ui.add_space(6.0);
    });

    parts::reveal(ui, id.with("tasks"), !s.tasks.is_empty(), |ui| {
        tasks(ui, s);
        ui.add_space(6.0);
    });
}

/// Список задач: одна строка с долей готового и текущей задачей, целиком — по щелчку.
fn tasks(ui: &mut Ui, s: &Session) {
    let Some(first) = s.tasks.first() else { return };
    let done = s.tasks.iter().filter(|t| t.status == TaskStatus::Done).count();
    let current = s
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::InProgress)
        .or_else(|| s.tasks.iter().find(|t| t.status == TaskStatus::Pending))
        .unwrap_or(first);
    let open_id = egui::Id::unique(("bfcode-tasks-open", &s.id));
    let mut open = ui.ctx().data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
    let tint = if done == s.tasks.len() { theme::OK } else { theme::SIGNAL };
    parts::banner(ui, tint, |ui| {
        let r = ui
            .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
                ui.horizontal(|ui| {
                    parts::icon(ui, Glyph::Tool(Kind::Plan), 15.0, tint);
                    ui.label(parts::strong(ui, trs(format!("Задачи {done} из {}", s.tasks.len())), 13.0));
                    let part = done as f32 / s.tasks.len() as f32;
                    let part = motion::value(ui.ctx(), open_id.with("part"), part, Dur::Slow);
                    parts::bar(ui, 56.0, part, tint);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let turn = motion::toggle(ui.ctx(), open_id.with("turn"), open, Dur::Base);
                        parts::icon(ui, Glyph::Chevron(turn), 12.0, theme::TEXT3);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            if !open && done < s.tasks.len() {
                                let text = RichText::new(&current.title).size(12.5).color(theme::TEXT2);
                                ui.add(Label::new(text).selectable(false).truncate());
                            }
                        });
                    });
                });
            })
            .response
            .on_hover_cursor(CursorIcon::PointingHand);
        if r.clicked() {
            open = !open;
            ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
        }
        parts::reveal(ui, open_id.with("list"), open, |ui| {
            egui::ScrollArea::vertical().id_salt("tasks").max_height(220.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                for t in &s.tasks {
                    ui.horizontal(|ui| {
                        let (glyph, color) = match t.status {
                            TaskStatus::Done => (Glyph::Check, theme::OK),
                            TaskStatus::InProgress => (Glyph::Chevron(0.0), theme::SIGNAL),
                            TaskStatus::Failed => (Glyph::Cross, theme::ERR),
                            TaskStatus::Pending => (Glyph::Stop, theme::TEXT3.gamma_multiply(0.5)),
                        };
                        parts::icon(ui, glyph, 13.0, color);
                        let color = match t.status {
                            TaskStatus::InProgress => theme::TEXT,
                            TaskStatus::Done => theme::TEXT3,
                            _ => theme::TEXT2,
                        };
                        ui.add(Label::new(RichText::new(&t.title).size(12.5).color(color)).wrap());
                    });
                }
            });
        });
    });
}

// ------------------------------------------------------------ приветствие

enum Start {
    /// Запустить сразу.
    Run(&'static str),
    /// Дописать самому: нужен файл или описание.
    Fill(&'static str),
}

fn starters() -> [(Glyph, &'static str, [(&'static str, Start); 3]); 6] {
    use Start::{Fill, Run};
    [
        (
            Glyph::Tool(Kind::Edit),
            tr("Код"),
            [
                (
                    tr("Обзор проекта"),
                    Run(tr("Сделай обзор проекта: tree, outline главных файлов, стек и точки входа. Коротко.")),
                ),
                (tr("Найти TODO"), Run("/todo-report")),
                (tr("Ревью изменений"), Run("/code-review")),
            ],
        ),
        (
            Glyph::Tool(Kind::Git),
            "Git",
            [
                (tr("Что изменилось"), Run("/what-changed")),
                (tr("Описать изменения"), Run("/changelog")),
                (tr("Подготовить коммит"), Run("!commit")),
            ],
        ),
        (
            Glyph::Target,
            "Arma 3",
            [
                (tr("Мод или миссия"), Run("/arma")),
                (tr("Ошибки из журнала RPT"), Run("/rpt")),
                (tr("Скрипт SQF…"), Fill("/sqf ")),
            ],
        ),
        (
            Glyph::Tool(Kind::Read),
            tr("Документы"),
            [
                (tr("Резюме документа…"), Fill("/summarize @")),
                (tr("Документ Word…"), Fill("/docx ")),
                (tr("Отредактировать текст…"), Fill("/write ")),
            ],
        ),
        (
            Glyph::List,
            tr("Таблицы и данные"),
            [
                (tr("Разобрать таблицу…"), Fill("/xlsx @")),
                (tr("Запрос SQL…"), Fill("/sql ")),
                (tr("Регулярное выражение…"), Fill("/regex ")),
            ],
        ),
        (
            Glyph::Tool(Kind::Run),
            tr("ПК и модели"),
            [
                (tr("Состояние ПК"), Run("/pc-health")),
                (tr("Параметры модели"), Run("/llm-tune")),
                (tr("Вопрос о локальных моделях…"), Fill("/local-llm ")),
            ],
        ),
    ]
}

fn welcome(ui: &mut Ui, s: &Session, model_ready: bool, actions: &mut Vec<ConvAction>) {
    let full = ui.available_width();
    let width = full.min(WIDEST);
    let at = ui.cursor().min + vec2(((full - width) * 0.5).floor(), (ui.available_height() * 0.07).clamp(6.0, 60.0));
    let mut col = parts::child_at(ui, "welcome", at, width);
    let ui_col = &mut col;
    ui_col.label(parts::strong(ui_col, tr("Чем займёмся?"), 24.0));
    let hint = tr("Агент для кода, документов, таблиц, текстов, картинок и архивов — на ваших локальных моделях.");
    ui_col.add(Label::new(RichText::new(hint).color(theme::TEXT2)).wrap());
    if !model_ready {
        ui_col.add_space(6.0);
        parts::banner(ui_col, theme::WARN, |ui| {
            let right = |ui: &mut Ui| {
                if ui.button(tr("Перейти к запуску")).clicked() {
                    actions.push(ConvAction::OpenLaunch);
                }
            };
            parts::split_row(ui, 28.0, right, |ui| {
                let text = RichText::new(tr("Модель не запущена: отвечать пока некому.")).color(theme::TEXT);
                ui.add(Label::new(text).truncate());
            });
        });
    }
    ui_col.add_space(12.0);

    let gap = 10.0;
    let cols = ((width + gap) / 240.0).floor().clamp(1.0, 3.0);
    let w = ((width - gap * (cols - 1.0)) / cols).floor();
    let top = ui_col.cursor().min;
    let mut bottom = top.y;
    for (i, (glyph, title, items)) in starters().into_iter().enumerate() {
        let (col_n, row_n) = (i % cols as usize, i / cols as usize);
        let height = 44.0 + 3.0 * 27.0 + 8.0;
        let shown = motion::stagger(ui_col.ctx(), egui::Id::unique(("bfcode-starter", &s.id, i)), i, Dur::Slow);
        let pos = top + vec2(col_n as f32 * (w + gap), row_n as f32 * (height + gap) + motion::offset(8.0) * (1.0 - shown));
        let rect = Rect::from_min_size(pos, vec2(w, height));
        bottom = bottom.max(top.y + (row_n + 1) as f32 * (height + gap));
        let mut card = ui_col.new_child(egui::UiBuilder::new().id_salt(i).max_rect(rect));
        card.multiply_opacity(shown);
        starter_card(&mut card, rect, glyph, title, items, &s.id, actions);
    }
    ui_col.advance_cursor_after_rect(Rect::from_min_max(top, pos2(top.x + width, bottom)));
    if s.is_scratch() {
        let text = tr("Сессия без папки (временная): при удалении сессии папка тоже удаляется. Файлы можно сохранить в постоянное место.");
        ui_col.add(Label::new(RichText::new(text).size(12.0).color(theme::TEXT3)).wrap());
    }
    let used = col.min_rect();
    ui.advance_cursor_after_rect(used);
}

fn starter_card(
    ui: &mut Ui,
    rect: Rect,
    glyph: Glyph,
    title: &str,
    items: [(&'static str, Start); 3],
    session: &str,
    actions: &mut Vec<ConvAction>,
) {
    let round = CornerRadius::same(theme::RADIUS);
    ui.painter().rect(rect, round, theme::BG1, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
    let mark = Rect::from_center_size(pos2(rect.left() + 22.0, rect.top() + 24.0), vec2(16.0, 16.0));
    parts::paint(ui.painter(), mark, glyph, theme::SIGNAL);
    let font = parts::bold(ui.ctx(), 14.0);
    ui.painter().text(pos2(rect.left() + 38.0, rect.top() + 23.0), Align2::LEFT_CENTER, title, font, theme::TEXT);
    for (n, (label, start)) in items.into_iter().enumerate() {
        let row = Rect::from_min_size(pos2(rect.left() + 6.0, rect.top() + 42.0 + n as f32 * 27.0), vec2(rect.width() - 12.0, 26.0));
        let r = ui.interact(row, ui.scope_id().with(n), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, label));
        let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
        let p = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
        p.rect_filled(row, CornerRadius::same(6), theme::BG3.gamma_multiply(hover));
        let color = mix(theme::TEXT2, theme::TEXT, hover);
        p.text(pos2(row.left() + 10.0, row.center().y), Align2::LEFT_CENTER, label, FontId::proportional(13.0), color);
        if hover > 0.0 {
            let at = Rect::from_center_size(pos2(row.right() - 12.0, row.center().y), vec2(11.0, 11.0));
            parts::paint(&p, at, Glyph::Chevron(0.0), theme::SIGNAL.gamma_multiply(hover));
        }
        if r.clicked() {
            actions.push(match start {
                Start::Run(p) => ConvAction::RunPrompt(session.to_string(), p.to_string()),
                Start::Fill(p) => ConvAction::Compose(p.to_string()),
            });
        }
    }
}

fn apply_action(app: &mut App, act: ConvAction) {
    match act {
        ConvAction::RunPrompt(id, prompt) => {
            app.code.select_session(&id);
            super::run_quick_prompt(app, &id, prompt);
        }
        ConvAction::Compose(text) => super::composer::fill(app, text),
        ConvAction::OpenLaunch => app.tab = Tab::Launch,
        ConvAction::ApprovePlan(id) => super::approve_plan(app, &id),
        ConvAction::RejectPlan(id) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.pending_plan = None;
                s.push(EntryKind::System, tr("План отклонён."));
            }
            let _ = app.code.store.save_by_id(&id);
        }
        ConvAction::SpawnSide(parent_id, card) => super::spawn_side_session(app, &parent_id, card),
        ConvAction::DoSideInline(id, card_id, prompt) => {
            if super::restoring(app) {
                return;
            }
            if let Some(s) = app.code.store.get_mut(&id) {
                for e in &mut s.entries {
                    if let Some(ref mut c) = e.side_card {
                        if c.id == card_id {
                            c.status = "inline".into();
                        }
                    }
                }
            }
            let _ = app.code.store.save_by_id(&id);
            super::run_quick_prompt(app, &id, prompt);
        }
        ConvAction::OpenSaveScratch(id) => {
            app.code.save_scratch_modal = Some(id);
        }
        ConvAction::PickFolder(id) => {
            if let Some(dir) = rfd::FileDialog::new()
                .set_title(tr("Выберите папку проекта"))
                .pick_folder()
            {
                if let Some(s) = app.code.store.get_mut(&id) {
                    s.root_dir = Some(dir.to_string_lossy().into_owned());
                    s.updated_at = bflink_code::util::now_unix();
                }
                let _ = app.code.store.save_by_id(&id);
                app.code.refresh_git();
                app.code.refresh_files();
            }
        }
        ConvAction::CreateBranch(id, branch) => {
            let Some(dir) = app.code.store.get(&id).map(|s| s.working_dir()) else { return };
            let ctx = app.tx.ctx.clone();
            app.code.jobs.always(&ctx, "branch", move || {
                let res = bflink_code::git_ops::create_branch(&dir, &branch);
                Box::new(move |app: &mut App| match res {
                    Ok(_) => {
                        if let Some(s) = app.code.store.get_mut(&id) {
                            s.branch = branch.clone();
                            s.suggested_branch = None;
                            s.push(EntryKind::System, trs(format!("Создана и активна ветка {branch}")));
                        }
                        let _ = app.code.store.save_by_id(&id);
                        app.code.refresh_git();
                    }
                    Err(e) => app.code.note = e,
                })
            });
        }
        ConvAction::SwapSplit => {
            if let Some(sid) = app.code.split_id.take() {
                let old = app.code.active_id.clone();
                app.code.select_session(&sid);
                app.code.split_id = Some(old).filter(|old| *old != app.code.active_id);
            }
        }
        ConvAction::CloseSplit => app.code.split_id = None,
        ConvAction::FocusSession(id) => app.code.select_session(&id),
        ConvAction::AddChapter(id) => {
            app.code.chapter_modal = Some((id, String::new()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testbed;
    use super::*;

    #[test]
    fn swapping_the_halves_opens_the_other_session_fully() {
        let mut app = App::idle();
        let b = app.code.new_session("b", Some(testbed::folder("swap-b")));
        let a = app.code.new_session("a", Some(testbed::folder("swap-a")));
        testbed::settle(&mut app);
        app.code.store.get_mut(&b).unwrap().unread = true;
        app.code.split_id = Some(b.clone());
        apply_action(&mut app, ConvAction::SwapSplit);
        assert_eq!((app.code.active_id.as_str(), app.code.split_id.as_deref()), (b.as_str(), Some(a.as_str())));
        assert!(!app.code.store.get(&b).unwrap().unread && app.code.git_wanted && app.code.files_wanted);
    }

    #[test]
    fn a_cloud_model_is_visible_in_a_local_folder() {
        let mut app = App::idle();
        let mut s = Session::new("t", None);
        let mut shown = |s: &Session| {
            testbed::texts(&mut app, |_, ui| header(ui, s, true, false, false, &mut None, &mut Vec::new()))
        };
        assert!(!shown(&s).iter().any(|t| t == tr("Облачная модель")));
        s.provider_id = "prov".into();
        s.work_mode = bflink_code::session::WorkMode::Worktree { branch: "b".into(), path: "x".into() };
        let texts = shown(&s);
        assert!(texts.iter().any(|t| t == tr("Облачная модель")), "{texts:?}");
        s.provider_id = "local".into();
        s.endpoint = "http://192.168.0.50:8080".into();
        let texts = shown(&s);
        assert!(texts.iter().any(|t| *t == s.endpoint), "{texts:?}");
    }
}
