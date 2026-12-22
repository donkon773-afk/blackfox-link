//! Левая панель сессий: поиск по всем перепискам, закреплённые и группы, архив, перетаскивание
//! в столбец рядом. Переименование, экспорт, группы и удаление — в меню по правой кнопке.

use bflink_code::session::{export_transcript, ExportFormat, Session};
use bflink_i18n::{tr, trs};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Label, Layout, Margin, Rect, Response,
    RichText, Sense, Stroke, Ui,
};

use super::conversation::DragSession;
use super::parts::{self, Glyph};
use super::State;
use crate::app::App;
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{mix, muted};

const ROW: f32 = 44.0;

pub fn show(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.set_height(26.0);
        ui.label(parts::strong(ui, tr("Сессии"), 14.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if parts::icon_button(ui, Glyph::Plus, tr("Новая сессия без папки (временная папка)"), false).clicked() {
                app.code.new_session(tr("Новая сессия"), None);
            }
            if parts::icon_button(ui, Glyph::Folder, tr("Новая сессия в папке проекта"), false).clicked() {
                super::open_project(app);
            }
        });
    });
    ui.add_space(4.0);
    let field = egui::TextEdit::singleline(&mut app.code.search_query).desired_width(f32::INFINITY);
    let search = ui.add(field.hint_text(tr("Поиск по всем сессиям…")));
    if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.code.search_query.clear();
    }
    ui.add_space(4.0);

    // нижняя строка занимает место первой, список — остальное
    egui::Panel::bottom("footer").show_separator_line(false).frame(egui::Frame::NONE).show(ui, |ui| footer(app, ui));

    let q = app.code.search_query.trim().to_string();
    if q.is_empty() {
        sessions(app, ui);
    } else {
        found(app, ui, &q);
    }
}

fn found(app: &mut App, ui: &mut Ui, q: &str) {
    let hits = app.code.store.search(q);
    egui::ScrollArea::vertical().id_salt("found").auto_shrink([false, false]).show(ui, |ui| {
        if hits.is_empty() {
            muted(ui, tr("Совпадений нет."));
        }
        for hit in hits {
            let r = ui
                .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
                    let fill = if ui.response().hovered() { theme::BG3 } else { theme::BG2 };
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(CornerRadius::same(theme::RADIUS_S))
                        .inner_margin(Margin::symmetric(9, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(Label::new(parts::strong(ui, &hit.session_title, 12.5)).selectable(false).truncate());
                            let text = RichText::new(&hit.snippet).size(12.0).color(theme::TEXT3);
                            ui.add(Label::new(text).selectable(false).truncate());
                        });
                })
                .response;
            if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                app.code.select_session(&hit.session_id);
                app.code.jump_to_entry = hit.entry_index;
            }
        }
    });
}

fn sessions(app: &mut App, ui: &mut Ui) {
    let State { store, collapsed_groups, active_id, split_id, show_archived, busy_flags, .. } = &mut app.code;
    let archived = *show_archived;
    let all: Vec<&Session> = store.sessions.iter().filter(|s| s.archived == archived).collect();
    let mut groups: Vec<(String, Vec<&Session>)> = Vec::new();
    let pinned: Vec<&Session> = all.iter().copied().filter(|s| s.pinned).collect();
    if !pinned.is_empty() {
        groups.push((tr("Закреплённые").into(), pinned));
    }
    for g in store.groups() {
        let list: Vec<&Session> = all.iter().copied().filter(|s| !s.pinned && s.group == g).collect();
        if !list.is_empty() {
            groups.push((g, list));
        }
    }
    let names: Vec<String> = store.groups();
    let single = groups.len() == 1;
    let mut act = None;
    egui::ScrollArea::vertical().id_salt("list").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        if groups.is_empty() {
            let text = if archived { tr("Архив пуст.") } else { tr("Сессий нет. Нажмите «+».") };
            muted(ui, text);
        }
        for (name, list) in &groups {
            // единственную группу сворачивать незачем
            let open = single || !collapsed_groups.contains(name);
            if !single && group_title(ui, name, list.len(), open).clicked() {
                if open {
                    collapsed_groups.insert(name.clone());
                } else {
                    collapsed_groups.remove(name);
                }
            }
            parts::reveal(ui, egui::Id::unique(("bfcode-group", name)), open, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for s in list {
                    let marks = Marks {
                        active: s.id == *active_id,
                        split: split_id.as_deref() == Some(&s.id),
                        busy: busy_flags.contains_key(&s.id),
                    };
                    ui.push_id(&s.id, |ui| {
                        let r = row(ui, s, marks);
                        if r.clicked() {
                            act = Some(SidebarAction::Select(s.id.clone()));
                        }
                        r.context_menu(|ui| menu(ui, s, &names, &mut act));
                    });
                }
                ui.add_space(6.0);
            });
        }
    });
    if let Some(act) = act {
        apply_action(app, act);
    }
}

fn group_title(ui: &mut Ui, name: &str, count: usize, open: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), name));
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
    let turn = motion::toggle(ui.ctx(), r.id.with("turn"), open, Dur::Base);
    let color = mix(theme::TEXT3, theme::TEXT, hover);
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let mid = rect.center().y;
    parts::paint(&p, Rect::from_center_size(pos2(rect.left() + 7.0, mid), vec2(11.0, 11.0)), Glyph::Chevron(turn), color);
    let end = p.text(pos2(rect.left() + 17.0, mid), Align2::LEFT_CENTER, name, FontId::proportional(12.0), color).right();
    p.text(pos2(end + 7.0, mid), Align2::LEFT_CENTER, count.to_string(), FontId::proportional(11.0), theme::TEXT3.gamma_multiply(0.7));
    r
}

#[derive(Clone, Copy)]
struct Marks {
    active: bool,
    split: bool,
    busy: bool,
}

fn place(s: &Session) -> String {
    let folder = match s.root_dir.as_deref() {
        None => tr("без папки").to_string(),
        Some(dir) => std::path::Path::new(dir)
            .file_name()
            .map_or_else(|| tr("проект").to_string(), |n| n.to_string_lossy().into_owned()),
    };
    if s.branch.is_empty() {
        folder
    } else {
        format!("{folder} · {}", s.branch)
    }
}

fn row(ui: &mut Ui, s: &Session, m: Marks) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::ListBoxOption, ui.is_enabled(), m.active, &s.title));
    r.dnd_set_drag_payload(DragSession(s.id.clone()));
    if r.dragged() {
        carried(ui, &s.title);
    }
    let r = if r.dragged() { r } else { r.on_hover_cursor(CursorIcon::PointingHand) };
    if !ui.is_rect_visible(rect) {
        return r;
    }
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
    let on = motion::toggle(ui.ctx(), r.id.with("on"), m.active, Dur::Base);
    let p = ui.painter();
    let round = CornerRadius::same(theme::RADIUS_S);
    let tint = if m.split { theme::SIGNAL.gamma_multiply(0.12) } else { theme::BG3.gamma_multiply(0.55 * hover) };
    p.rect_filled(rect, round, tint);
    p.rect_filled(rect, round, theme::BG3.gamma_multiply(on));
    if on > 0.0 {
        let bar = Rect::from_center_size(pos2(rect.left() + 1.5, rect.center().y), vec2(3.0, 20.0 * on));
        p.rect_filled(bar, CornerRadius::same(2), theme::ACCENT);
    }
    let mut end = rect.right() - 9.0;
    let mark = Rect::from_center_size(pos2(end - 4.0, rect.top() + 14.5), vec2(12.0, 12.0));
    let mut spot = ui.new_child(egui::UiBuilder::new().id_salt("mark").max_rect(mark));
    match () {
        _ if m.busy => parts::spinner(&mut spot, 12.0, theme::SIGNAL),
        _ if s.unread => {
            spot.painter().circle_filled(mark.center(), 3.5, theme::SIGNAL);
        }
        _ if s.done => parts::paint(spot.painter(), mark, Glyph::Check, theme::OK),
        _ => end += 14.0,
    }
    end -= 14.0;
    let left = rect.left() + 11.0;
    let color = mix(theme::TEXT2, theme::TEXT, on.max(hover));
    line(ui, pos2(left, rect.top() + 14.5), end - left, &s.title, 13.5, color);
    line(ui, pos2(left, rect.top() + 31.0), rect.right() - 9.0 - left, &place(s), 11.5, theme::TEXT3);
    r
}

fn line(ui: &Ui, at: egui::Pos2, width: f32, text: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(at - vec2(0.0, galley.size().y * 0.5), galley, color);
}

/// Подпись под мышью, пока сессию несут в соседний столбец.
fn carried(ui: &Ui, title: &str) {
    let Some(at) = ui.ctx().pointer_interact_pos() else { return };
    let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with("carried")));
    let galley = p.layout_no_wrap(title.chars().take(40).collect(), FontId::proportional(13.0), theme::TEXT);
    let rect = Rect::from_min_size(at + vec2(12.0, 10.0), galley.size() + vec2(20.0, 12.0));
    p.rect_filled(rect, CornerRadius::same(theme::RADIUS_S), theme::BG3);
    p.galley(rect.min + vec2(10.0, 6.0), galley, theme::TEXT);
}

fn footer(app: &mut App, ui: &mut Ui) {
    ui.add_space(6.0);
    ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, theme::LINE));
    ui.add_space(5.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let on = app.code.show_archived;
        let text = if on { tr("К сессиям") } else { tr("Архив") };
        if parts::quiet(ui, None, text, "").clicked() {
            app.code.show_archived = !on;
        }
        if app.code.env.presets.is_empty() {
            return;
        }
        let r = parts::quiet(ui, None, tr("Из пресета…"), "");
        let mut picked = None;
        egui::Popup::menu(&r).show(|ui| {
            for p in &app.code.env.presets {
                if ui.button(&p.name).clicked() {
                    picked = Some(p.clone());
                }
            }
        });
        if let Some(p) = picked {
            app.code.new_session_from_preset(&p);
        }
    });
}

enum SidebarAction {
    Select(String),
    Split(String),
    Pin(String),
    Unread(String),
    Done(String),
    Archive(String),
    Rename(String),
    Delete(String),
    Export(String, ExportFormat),
    MoveToGroup(String, String),
    MoveToCloud(String),
}

fn menu(ui: &mut Ui, s: &Session, groups: &[String], out: &mut Option<SidebarAction>) {
    ui.set_min_width(190.0);
    let id = || s.id.clone();
    let mut item = |ui: &mut Ui, text: &str, act: &dyn Fn() -> SidebarAction| {
        if ui.button(text).clicked() {
            *out = Some(act());
            ui.close();
        }
    };
    item(ui, tr("Открыть рядом"), &|| SidebarAction::Split(id()));
    item(ui, if s.pinned { tr("Открепить") } else { tr("Закрепить") }, &|| SidebarAction::Pin(id()));
    item(
        ui,
        if s.unread { tr("Пометить прочитано") } else { tr("Пометить непрочитано") },
        &|| SidebarAction::Unread(id()),
    );
    item(ui, if s.done { tr("Снять «завершено»") } else { tr("Пометить «завершено»") }, &|| SidebarAction::Done(id()));
    item(ui, tr("Переименовать…"), &|| SidebarAction::Rename(id()));
    ui.menu_button(tr("Переместить в группу"), |ui| {
        let ready = [tr("Работа"), tr("Документы"), tr("Тексты")];
        let more = ready.into_iter().filter(|r| !groups.iter().any(|g| g == r));
        for g in groups.iter().map(String::as_str).chain(more) {
            item(ui, g, &|| SidebarAction::MoveToGroup(id(), g.to_string()));
        }
    });
    ui.menu_button(tr("Экспорт транскрипта"), |ui| {
        item(ui, "Markdown (.md)", &|| SidebarAction::Export(id(), ExportFormat::Markdown));
        item(ui, "JSON (.json)", &|| SidebarAction::Export(id(), ExportFormat::Json));
        item(ui, "HTML (.html)", &|| SidebarAction::Export(id(), ExportFormat::Html));
        item(ui, tr("Текст (.txt)"), &|| SidebarAction::Export(id(), ExportFormat::Text));
    });
    item(ui, tr("Перенести в облако…"), &|| SidebarAction::MoveToCloud(id()));
    item(ui, if s.archived { tr("Разархивировать") } else { tr("В архив") }, &|| SidebarAction::Archive(id()));
    ui.separator();
    if ui.button(RichText::new(tr("Удалить")).color(theme::ERR)).clicked() {
        *out = Some(SidebarAction::Delete(s.id.clone()));
        ui.close();
    }
}

fn apply_action(app: &mut App, act: SidebarAction) {
    match act {
        SidebarAction::Select(id) => app.code.select_session(&id),
        SidebarAction::Split(id) => {
            if id != app.code.active_id {
                app.code.split_id = Some(id);
            }
        }
        SidebarAction::Pin(id) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.pinned = !s.pinned;
            }
            app.code.store.sort();
            let _ = app.code.store.save_by_id(&id);
        }
        SidebarAction::Unread(id) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.unread = !s.unread;
            }
            let _ = app.code.store.save_by_id(&id);
        }
        SidebarAction::Done(id) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.done = !s.done;
            }
            let _ = app.code.store.save_by_id(&id);
        }
        SidebarAction::Archive(id) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.archived = !s.archived;
            }
            let _ = app.code.store.save_by_id(&id);
        }
        SidebarAction::Rename(id) => {
            if let Some(s) = app.code.store.get(&id) {
                app.code.rename_modal = Some((id, s.title.clone(), s.group.clone()));
            }
        }
        SidebarAction::Delete(id) => {
            app.code.delete_session(&id);
        }
        SidebarAction::Export(id, fmt) => {
            if let Some(s) = app.code.store.get(&id) {
                let text = export_transcript(s, fmt);
                let suggested = format!("{}.{}", s.id, fmt.ext());
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name(&suggested)
                    .save_file()
                {
                    if let Err(e) = std::fs::write(&path, text.as_bytes()) {
                        app.code.note = trs(format!("Ошибка экспорта: {e}"));
                    } else {
                        app.code.note = trs(format!("Экспортировано: {}", path.display()));
                    }
                }
            }
        }
        SidebarAction::MoveToGroup(id, group) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.group = group;
            }
            let _ = app.code.store.save_by_id(&id);
        }
        SidebarAction::MoveToCloud(id) => {
            app.code.cloud_modal = Some(id);
        }
    }
}
