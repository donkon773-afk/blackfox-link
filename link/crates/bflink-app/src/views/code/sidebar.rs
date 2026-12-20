//! Левая боковая панель сессий (Sidebar):
//! группы/секции, закрепление (pin), «непрочитано»/«завершено», архив,
//! переименование, удаление, экспорт транскрипта, полнотекстовый поиск,
//! перетаскивание в Split view и контекстное меню.

use bflink_code::session::{export_transcript, ExportFormat};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, Ui};

use super::State;
use crate::app::App;
use crate::theme;
use crate::widgets::{muted, primary};

pub fn show(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(bflink_i18n::tr("Сессии")).strong().color(theme::TEXT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+")
                .on_hover_text(bflink_i18n::tr("Новая сессия без папки (временная папка)"))
                .clicked()
            {
                app.code.new_session(bflink_i18n::tr("Новая сессия"), None);
            }
            if ui
                .small_button(bflink_i18n::tr("Папка…"))
                .on_hover_text(bflink_i18n::tr("Новая сессия в папке проекта"))
                .clicked()
            {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title(bflink_i18n::tr("Папка проекта для новой сессии"))
                    .pick_folder()
                {
                    let name = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| bflink_i18n::tr("Проект").into());
                    app.code.new_session(name, Some(dir));
                }
            }
        });
    });

    ui.add_space(4.0);
    // Быстрый поиск по транскриптам всех сессий.
    ui.add(
        egui::TextEdit::singleline(&mut app.code.search_query)
            .desired_width(f32::INFINITY)
            .hint_text(bflink_i18n::tr("Поиск по всем сессиям…")),
    );

    ui.horizontal(|ui| {
        ui.checkbox(&mut app.code.show_archived, bflink_i18n::tr("Архив"));
        let query_empty = app.code.search_query.trim().is_empty();
        if !query_empty && ui.small_button("×").on_hover_text(bflink_i18n::tr("Сбросить поиск")).clicked() {
            app.code.search_query.clear();
        }
    });

    ui.separator();

    // Если введён поисковый запрос — показываем совпадения по всем транскриптам.
    let q = app.code.search_query.trim().to_string();
    if !q.is_empty() {
        let hits = app.code.store.search(&q);
        egui::ScrollArea::vertical()
            .id_salt("bfcode-search-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if hits.is_empty() {
                    muted(ui, bflink_i18n::tr("Совпадений нет."));
                    return;
                }
                for hit in hits {
                    let resp = egui::Frame::new()
                        .fill(theme::BG2)
                        .stroke(Stroke::new(1.0, theme::LINE))
                        .corner_radius(CornerRadius::same(theme::RADIUS_S))
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(&hit.session_title).strong().small().color(theme::ACCENT));
                            ui.add(egui::Label::new(RichText::new(&hit.snippet).small().color(theme::TEXT2)).truncate());
                        })
                        .response
                        .interact(Sense::click());
                    if resp.clicked() {
                        app.code.select_session(&hit.session_id);
                        app.code.jump_to_entry = hit.entry_index;
                    }
                    ui.add_space(4.0);
                }
            });
        return;
    }

    // Обычный список сессий, сгруппированный по секциям (Закреплённые + группы).
    let groups = app.code.store.groups();
    let show_archived = app.code.show_archived;
    let active_id = app.code.active_id.clone();
    let split_id = app.code.split_id.clone();

    let mut action: Option<SidebarAction> = None;

    egui::ScrollArea::vertical()
        .id_salt("bfcode-sidebar-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 1. Закреплённые сверху
            let pinned_ids: Vec<String> = app
                .code
                .store
                .sessions
                .iter()
                .filter(|s| s.pinned && s.archived == show_archived)
                .map(|s| s.id.clone())
                .collect();
            if !pinned_ids.is_empty() {
                ui.label(RichText::new(bflink_i18n::tr("● Закреплённые")).small().strong().color(theme::WARN));
                for id in pinned_ids {
                    draw_row(ui, &app.code, &id, &active_id, &split_id, &mut action);
                }
                ui.add_space(6.0);
            }

            // 2. По группам
            for grp in groups {
                let ids: Vec<String> = app
                    .code
                    .store
                    .sessions
                    .iter()
                    .filter(|s| !s.pinned && s.archived == show_archived && s.group == grp)
                    .map(|s| s.id.clone())
                    .collect();
                if ids.is_empty() {
                    continue;
                }
                let collapsed = app.code.collapsed_groups.contains(&grp);
                let header = format!("{} {} ({})", if collapsed { ">" } else { "v" }, grp, ids.len());
                if ui
                    .add(egui::Button::new(RichText::new(header).small().strong().color(theme::TEXT2)).frame(false))
                    .clicked()
                {
                    if collapsed {
                        app.code.collapsed_groups.remove(&grp);
                    } else {
                        app.code.collapsed_groups.insert(grp.clone());
                    }
                }
                if !collapsed {
                    for id in ids {
                        draw_row(ui, &app.code, &id, &active_id, &split_id, &mut action);
                    }
                }
                ui.add_space(4.0);
            }

            if !app
                .code
                .store
                .sessions
                .iter()
                .any(|s| s.archived == show_archived)
            {
                muted(
                    ui,
                    if show_archived {
                        bflink_i18n::tr("Архив пуст.")
                    } else {
                        bflink_i18n::tr("Сессий нет. Нажмите «+».")
                    },
                );
            }
        });

    if let Some(act) = action {
        apply_action(app, act);
    }

    // Нижняя строка: быстрое создание из пресета.
    if !app.code.env.presets.is_empty() {
        ui.separator();
        ui.menu_button(bflink_i18n::tr("Из пресета…"), |ui| {
            let presets = app.code.env.presets.clone();
            for p in presets {
                if ui.button(&p.name).clicked() {
                    app.code.new_session_from_preset(&p);
                    ui.close();
                }
            }
        });
    }
    if ui.small_button(bflink_i18n::tr("Очистить фильтры")).on_hover_text(bflink_i18n::tr("Показать все группы")).clicked() {
        app.code.collapsed_groups.clear();
        app.code.show_archived = false;
    }
    let _ = primary;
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

fn draw_row(
    ui: &mut Ui,
    st: &State,
    id: &str,
    active_id: &str,
    split_id: &Option<String>,
    out: &mut Option<SidebarAction>,
) {
    let Some(s) = st.store.get(id) else { return };
    let is_active = id == active_id;
    let is_split = split_id.as_deref() == Some(id);
    let busy = st.is_busy(id);

    let bg = if is_active {
        theme::accent_soft()
    } else if is_split {
        theme::SIGNAL.gamma_multiply(0.14)
    } else {
        Color32::TRANSPARENT
    };
    let border = if is_active {
        theme::ACCENT.gamma_multiply(0.55)
    } else if is_split {
        theme::SIGNAL.gamma_multiply(0.5)
    } else {
        Color32::TRANSPARENT
    };

    let marker = if busy {
        ("● ", theme::ACCENT)
    } else if s.unread {
        ("● ", theme::SIGNAL)
    } else if s.done {
        ("● ", theme::OK)
    } else {
        ("", theme::TEXT2)
    };
    let sub = if s.is_scratch() {
        bflink_i18n::tr("без папки").to_string()
    } else {
        std::path::Path::new(s.root_dir.as_deref().unwrap_or(""))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| bflink_i18n::tr("проект").into())
    };
    let dnd_id = egui::Id::unique(&format!("bfcode-sess-row-{id}"));
    let inner = ui.dnd_drag_source(dnd_id, id.to_string(), |ui| {
        egui::Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(theme::RADIUS_S))
            .inner_margin(Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if !marker.0.is_empty() {
                        ui.label(RichText::new(marker.0).small().color(marker.1));
                    }
                    let title_text = if s.pinned {
                        format!("[pin] {}", s.title)
                    } else {
                        s.title.clone()
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(title_text)
                                .color(if is_active { theme::TEXT } else { theme::TEXT2 })
                                .strong(),
                        )
                        .truncate(),
                    );
                });
                ui.horizontal(|ui| {
                    let info = if s.parent_session_id.is_some() {
                        format!("side · {sub}")
                    } else if !s.branch.is_empty() {
                        format!("{sub} · {}", s.branch)
                    } else {
                        sub
                    };
                    ui.add(egui::Label::new(RichText::new(info).small().color(theme::TEXT3)).truncate());
                });
            });
    });
    let resp = inner.response.interact(Sense::click());
    if resp.clicked() {
        *out = Some(SidebarAction::Select(id.to_string()));
    }
    resp.context_menu(|ui| {
        if ui.button("Open in → Split view").clicked() {
            *out = Some(SidebarAction::Split(id.to_string()));
            ui.close();
        }
        if ui.button(if s.pinned { bflink_i18n::tr("Открепить") } else { bflink_i18n::tr("Закрепить") }).clicked() {
            *out = Some(SidebarAction::Pin(id.to_string()));
            ui.close();
        }
        if ui.button(if s.unread { bflink_i18n::tr("Пометить прочитано") } else { bflink_i18n::tr("Пометить непрочитано") }).clicked() {
            *out = Some(SidebarAction::Unread(id.to_string()));
            ui.close();
        }
        if ui.button(if s.done { bflink_i18n::tr("Снять «завершено»") } else { bflink_i18n::tr("Пометить «завершено»") }).clicked() {
            *out = Some(SidebarAction::Done(id.to_string()));
            ui.close();
        }
        if ui.button(bflink_i18n::tr("Переименовать…")).clicked() {
            *out = Some(SidebarAction::Rename(id.to_string()));
            ui.close();
        }
        ui.menu_button(bflink_i18n::tr("Переместить в группу"), |ui| {
            for g in st.store.groups() {
                if ui.button(&g).clicked() {
                    *out = Some(SidebarAction::MoveToGroup(id.to_string(), g));
                    ui.close();
                }
            }
            if ui.button(bflink_i18n::tr("Работа")).clicked() {
                *out = Some(SidebarAction::MoveToGroup(id.to_string(), bflink_i18n::tr("Работа").into()));
                ui.close();
            }
            if ui.button(bflink_i18n::tr("Документы")).clicked() {
                *out = Some(SidebarAction::MoveToGroup(id.to_string(), bflink_i18n::tr("Документы").into()));
                ui.close();
            }
            if ui.button(bflink_i18n::tr("Тексты")).clicked() {
                *out = Some(SidebarAction::MoveToGroup(id.to_string(), bflink_i18n::tr("Тексты").into()));
                ui.close();
            }
        });
        ui.menu_button(bflink_i18n::tr("Экспорт транскрипта"), |ui| {
            for (label, fmt) in [
                ("Markdown (.md)", ExportFormat::Markdown),
                ("JSON (.json)", ExportFormat::Json),
                ("HTML (.html)", ExportFormat::Html),
                (bflink_i18n::tr("Текст (.txt)"), ExportFormat::Text),
            ] {
                if ui.button(label).clicked() {
                    *out = Some(SidebarAction::Export(id.to_string(), fmt));
                    ui.close();
                }
            }
        });
        if ui.button("Move to cloud…").clicked() {
            *out = Some(SidebarAction::MoveToCloud(id.to_string()));
            ui.close();
        }
        if ui.button(if s.archived { bflink_i18n::tr("Разархивировать") } else { bflink_i18n::tr("В архив") }).clicked() {
            *out = Some(SidebarAction::Archive(id.to_string()));
            ui.close();
        }
        ui.separator();
        if ui.button(RichText::new(bflink_i18n::tr("Удалить")).color(theme::ERR)).clicked() {
            *out = Some(SidebarAction::Delete(id.to_string()));
            ui.close();
        }
    });
    ui.add_space(2.0);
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
                        app.code.note = bflink_i18n::trs(format!("Ошибка экспорта: {e}"));
                    } else {
                        app.code.note = bflink_i18n::trs(format!("Экспортировано: {}", path.display()));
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
