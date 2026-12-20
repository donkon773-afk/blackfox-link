//! Нижняя панель ввода (Composer):
//! - прикрепление и Drag & Drop любых файлов, фото, документов, таблиц и архивов
//! - вставка изображения из буфера обмена
//! - автодополнение `@файлы` и `/команды` (скиллы, `/permissions`, `/config`, `/compact`, `/mcp`...)
//! - выбор модели/провайдера, Effort, Fast mode, Output style, Permission mode, Work mode, Preset.

use std::path::Path;

use bflink_code::session::{Effort, OutputStyle, PermissionMode, WorkMode};
use eframe::egui::{self, CornerRadius, Key, Margin, Modifiers, RichText, Stroke, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{appear, chip, glow_button, live_pill, mix, muted, soft_shadow};

pub fn show(app: &mut App, ui: &mut Ui) {
    let active_id = app.code.active_id.clone();
    let busy = app.code.is_busy(&active_id);

    // Обработка Drag & Drop файлов на окно bflink.
    let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| {
        i.raw
            .dropped_files
            .iter()
            .map(|f| f.path().to_path_buf())
            .collect()
    });
    for p in dropped {
        super::attach_path(app, &p);
    }

    if !app.code.note.is_empty() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&app.code.note).small().color(theme::WARN));
            if ui.small_button("×").clicked() {
                app.code.note.clear();
            }
        });
    }

    // Прикреплённые файлы/фото/архивы (ожидают отправки).
    let pending = app
        .code
        .store
        .get(&active_id)
        .map(|s| s.pending_attachments.clone())
        .unwrap_or_default();
    if !pending.is_empty() {
        ui.horizontal_wrapped(|ui| {
            let mut remove_id = None;
            for att in &pending {
                egui::Frame::new()
                    .fill(theme::BG2)
                    .stroke(Stroke::new(1.0, theme::LINE2))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(6, 3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if att.kind == "image" {
                                if let Some(tex) =
                                    app.code.get_or_load_thumb(ui.ctx(), Path::new(&att.path), 40)
                                {
                                    ui.add(
                                        egui::Image::new(&tex)
                                            .max_size(egui::vec2(28.0, 28.0))
                                            .corner_radius(CornerRadius::same(3)),
                                    );
                                }
                            }
                            ui.label(RichText::new(&att.name).small().color(theme::TEXT));
                            if ui.small_button("×").clicked() {
                                remove_id = Some(att.id.clone());
                            }
                        });
                    });
            }
            if let Some(rid) = remove_id {
                if let Some(s) = app.code.store.get_mut(&active_id) {
                    s.pending_attachments.retain(|a| a.id != rid);
                }
                let _ = app.code.store.save_by_id(&active_id);
            }
        });
    }

    // Подсказки для `/` команд.
    if app.code.input.starts_with('/') && !app.code.input.contains(' ') {
        let needle = app.code.input[1..].to_lowercase();
        let mut cmds: Vec<(&str, &str)> = vec![
            ("/help", bflink_i18n::tr("Справка по командам")),
            ("/permissions", bflink_i18n::tr("Выбор режима разрешений")),
            ("/config", bflink_i18n::tr("Открыть настройки BFCode")),
            ("/compact", bflink_i18n::tr("Сжать контекст сессии")),
            ("/mcp", bflink_i18n::tr("Открыть MCP-коннекторы")),
            ("/ship", "Commit → Push → Create PR → watch"),
            ("/steward", bflink_i18n::tr("Следить за открытым PR")),
            ("/code-review", bflink_i18n::tr("Ревью изменений")),
            ("/security-review", bflink_i18n::tr("Проверка безопасности")),
            ("/explain-usage", bflink_i18n::tr("Расход токенов и диска")),
            ("/loop", bflink_i18n::tr("Повторять задачу по интервалу")),
            ("/schedule", bflink_i18n::tr("Открыть планировщик задач")),
            ("/workflow", bflink_i18n::tr("Многоагентный workflow (ultracode)")),
            ("/docx", bflink_i18n::tr("Работа с документами Word")),
            ("/xlsx", bflink_i18n::tr("Работа с таблицами Excel/CSV")),
            ("/pdf", bflink_i18n::tr("Чтение и создание PDF")),
            ("/pptx", bflink_i18n::tr("Работа с презентациями")),
            ("/archive", bflink_i18n::tr("Работа с архивами ZIP/TAR")),
            ("/image", bflink_i18n::tr("Работа с изображениями")),
            ("/write", bflink_i18n::tr("Написание и редактура текстов")),
            ("/summarize", bflink_i18n::tr("Резюме документа или кода")),
            ("/tdd", bflink_i18n::tr("Разработка через тесты")),
        ];
        // скиллы и команды плагинов (из кеша вкладки «Расширения»)
        let work_dir = app.code.active_working_dir();
        let extra = super::extensions::slash_suggestions(ui.ctx(), &work_dir, app.code.settings.include_claude_files);
        let mut all: Vec<(String, String)> = cmds.drain(..).map(|(c, d)| (c.to_string(), d.to_string())).collect();
        for (c, d) in extra {
            if !all.iter().any(|(x, _)| *x == c) {
                all.push((c, d));
            }
        }
        // сначала те, что начинаются с набранного, потом содержащие его
        all.retain(|(c, _)| c[1..].contains(&needle));
        all.sort_by_key(|(c, _)| !c[1..].starts_with(&needle));
        if !all.is_empty() {
            let shown = appear(ui.ctx(), egui::Id::unique("bfcode-slash"), 0.18);
            ui.scope(|ui| {
                ui.multiply_opacity(shown);
                egui::Frame::new()
                    .fill(theme::BG1)
                    .stroke(Stroke::new(1.0, theme::LINE2))
                    .corner_radius(CornerRadius::same(theme::RADIUS))
                    .inner_margin(Margin::same(8))
                    .shadow(soft_shadow(theme::SIGNAL, 0.6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            for (cmd, desc) in all.iter().take(14) {
                                if chip(ui, cmd, false).on_hover_text(desc).clicked() {
                                    app.code.input = format!("{cmd} ");
                                }
                            }
                        });
                    });
            });
            ui.add_space(4.0);
        }
    }

    // Верхняя строка настроек хода: Провайдер/Модель, Effort, Fast, Output style, Permission mode, Work mode.
    let Some(mut sess_copy) = app.code.store.get(&active_id).cloned() else {
        return;
    };
    let mut dirty = false;

    ui.horizontal_wrapped(|ui| {
        // Режим разрешений
        let perm_color = match sess_copy.permission_mode {
            PermissionMode::Bypass => theme::ERR,
            PermissionMode::Auto => theme::WARN,
            PermissionMode::Plan => theme::SIGNAL,
            PermissionMode::AutoEdit => theme::OK,
            PermissionMode::Ask => theme::TEXT,
        };
        egui::ComboBox::from_id_salt("bfcode-perm")
            .selected_text(RichText::new(sess_copy.permission_mode.label()).color(perm_color))
            .width(118.0)
            .show_ui(ui, |ui| {
                for m in PermissionMode::ALL {
                    if ui
                        .selectable_label(sess_copy.permission_mode == m, m.label())
                        .on_hover_text(m.description())
                        .clicked()
                    {
                        if m == PermissionMode::Bypass && sess_copy.permission_mode != PermissionMode::Bypass {
                            app.code.bypass_confirm_for = Some(active_id.clone());
                        } else {
                            sess_copy.permission_mode = m;
                            dirty = true;
                        }
                    }
                }
            });

        // Глубина рассуждений (Effort)
        egui::ComboBox::from_id_salt("bfcode-effort")
            .selected_text(format!("Effort: {}", sess_copy.effort.label()))
            .width(112.0)
            .show_ui(ui, |ui| {
                for e in Effort::ALL {
                    if ui.selectable_label(sess_copy.effort == e, e.label()).clicked() {
                        sess_copy.effort = e;
                        dirty = true;
                    }
                }
            });

        // Стиль вывода
        egui::ComboBox::from_id_salt("bfcode-style")
            .selected_text(sess_copy.output_style.label())
            .width(128.0)
            .show_ui(ui, |ui| {
                for st in OutputStyle::ALL {
                    if ui
                        .selectable_label(sess_copy.output_style == st, st.label())
                        .clicked()
                    {
                        sess_copy.output_style = st;
                        dirty = true;
                    }
                }
            });

        // Fast mode
        let fast_btn = egui::Button::new(
            RichText::new("Fast").small().color(if sess_copy.fast_mode { theme::ON_ACCENT } else { theme::TEXT2 }),
        )
        .fill(if sess_copy.fast_mode { theme::ACCENT } else { theme::BG2 })
        .stroke(Stroke::new(1.0, if sess_copy.fast_mode { theme::ACCENT } else { theme::LINE2 }));
        if ui.add(fast_btn).on_hover_text(bflink_i18n::tr("Быстрый режим: меньше шагов и токенов")).clicked() {
            sess_copy.fast_mode = !sess_copy.fast_mode;
            dirty = true;
        }

        // Редкие параметры — за чипом «Ещё», чтобы строка настроек не занимала три ряда.
        let more_id = egui::Id::unique("bfcode-composer-more");
        let mut more = ui.ctx().data(|d| d.get_temp::<bool>(more_id).unwrap_or(false));
        let (_, ready) = super::resolve_endpoint(app, &sess_copy);
        ui.label(RichText::new("●").small().color(if ready { theme::OK } else { theme::WARN }))
            .on_hover_text(if ready { bflink_i18n::tr("Модель доступна") } else { bflink_i18n::tr("Адрес модели не задан или недоступен") });
        if chip(ui, if more { bflink_i18n::tr("Скрыть") } else { bflink_i18n::tr("Ещё") }, more).on_hover_text(bflink_i18n::tr("Keep awake, место выполнения, модель")).clicked() {
            more = !more;
            ui.ctx().data_mut(|d| d.insert_temp(more_id, more));
        }
        if more {
        // Keep awake
        let awake_btn = egui::Button::new(
            RichText::new("Keep awake").small().color(if sess_copy.keep_awake { theme::ON_ACCENT } else { theme::TEXT2 }),
        )
        .fill(if sess_copy.keep_awake { theme::WARN } else { theme::BG2 })
        .stroke(Stroke::new(1.0, if sess_copy.keep_awake { theme::WARN } else { theme::LINE2 }));
        if ui.add(awake_btn).on_hover_text(bflink_i18n::tr("Не давать ПК уснуть, пока агент работает")).clicked() {
            sess_copy.keep_awake = !sess_copy.keep_awake;
            dirty = true;
        }

        // Режим выполнения
        egui::ComboBox::from_id_salt("bfcode-workmode")
            .selected_text(sess_copy.work_mode.label())
            .width(135.0)
            .show_ui(ui, |ui| {
                if ui.selectable_label(matches!(sess_copy.work_mode, WorkMode::Local), bflink_i18n::tr("Локально")).clicked() {
                    sess_copy.work_mode = WorkMode::Local;
                    dirty = true;
                }
                if ui.button(bflink_i18n::tr("Новый Worktree…")).clicked() {
                    app.code.worktree_modal = Some((active_id.clone(), String::new()));
                    ui.close();
                }
                for m in &app.cfg.machines {
                    let active = matches!(&sess_copy.work_mode, WorkMode::LanMachine { machine_id, .. } if machine_id == &m.id);
                    if ui.selectable_label(active, format!("LAN: {}", m.name)).clicked() {
                        sess_copy.work_mode = WorkMode::LanMachine {
                            machine_id: m.id.clone(),
                            machine_name: m.name.clone(),
                        };
                        dirty = true;
                    }
                }
                for ssh in &app.code.env.ssh_profiles {
                    let active = matches!(&sess_copy.work_mode, WorkMode::Ssh { profile_id, .. } if profile_id == &ssh.id);
                    if ui.selectable_label(active, format!("SSH: {}", ssh.label)).clicked() {
                        sess_copy.work_mode = WorkMode::Ssh {
                            profile_id: ssh.id.clone(),
                            label: ssh.label.clone(),
                        };
                        dirty = true;
                    }
                }
                if ui.button(bflink_i18n::tr("Облако / внешний API…")).clicked() {
                    app.code.cloud_modal = Some(active_id.clone());
                    ui.close();
                }
            });

        // Модель: имя (пусто — та, что загружена на сервере); адрес — в подсказке.
        let (base, _) = super::resolve_endpoint(app, &sess_copy);
        if ui
            .add(
                egui::TextEdit::singleline(&mut sess_copy.model)
                    .desired_width(120.0)
                    .hint_text(bflink_i18n::tr("модель (авто)")),
            )
            .on_hover_text(bflink_i18n::trs(format!("Адрес модели: {base}")))
            .changed()
        {
            dirty = true;
        }
        }
    });

    if dirty {
        if let Some(s) = app.code.store.get_mut(&active_id) {
            s.permission_mode = sess_copy.permission_mode;
            s.effort = sess_copy.effort;
            s.output_style = sess_copy.output_style;
            s.fast_mode = sess_copy.fast_mode;
            s.keep_awake = sess_copy.keep_awake;
            s.work_mode = sess_copy.work_mode;
            s.model = sess_copy.model;
        }
        let _ = app.code.store.save_by_id(&active_id);
    }

    // Поле ввода в карточке: рамка и свечение плавно разгораются, когда поле в фокусе.
    let enter = ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Enter));
    let input_id = egui::Id::unique("bfcode-composer-input");
    let focused = ui.memory(|m| m.has_focus(input_id));
    let focus_t = ui.ctx().animate_bool_with_time(input_id.with("focus"), focused || busy, 0.2);
    let ring = if busy { theme::SIGNAL } else { theme::ACCENT };
    ui.add_space(4.0);
    egui::Frame::new()
        .fill(mix(theme::BG1, theme::BG2, focus_t))
        .stroke(Stroke::new(1.0 + 0.5 * focus_t, mix(theme::LINE2, ring.gamma_multiply(0.85), focus_t)))
        .corner_radius(CornerRadius::same(theme::RADIUS + 2))
        .inner_margin(Margin::symmetric(12, 8))
        .shadow(soft_shadow(ring, focus_t))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::TextEdit::multiline(&mut app.code.input)
                    .id(input_id)
                    .frame(egui::Frame::NONE)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text(bflink_i18n::tr("Задача для BFCode: код, документ, текст, таблица, архив, фото… @путь — файл, / — команды и скиллы. Ctrl+Enter — отправить.")),
            );
        });
    ui.add_space(2.0);

    ui.horizontal_wrapped(|ui| {
        let can_send = !busy
            && (!app.code.input.trim().is_empty() || !pending.is_empty());
        if busy {
            live_pill(ui, theme::SIGNAL, bflink_i18n::tr("агент работает"), true);
            if ui.button(bflink_i18n::tr("Остановить")).clicked() {
                super::stop_session(app, &active_id);
            }
        } else if glow_button(ui, can_send, bflink_i18n::tr("Отправить")).clicked() || (enter && can_send) {
            super::send_active(app);
        }
        if ui
            .button(bflink_i18n::tr("Прикрепить…"))
            .on_hover_text(bflink_i18n::tr("Прикрепить файлы, фото, документы, таблицы или архивы"))
            .clicked()
        {
            if let Some(files) = rfd::FileDialog::new()
                .set_title(bflink_i18n::tr("Выберите файлы для BFCode"))
                .pick_files()
            {
                for f in files {
                    super::attach_path(app, &f);
                }
            }
        }
        if ui
            .button(bflink_i18n::tr("Фото из буфера"))
            .on_hover_text(bflink_i18n::tr("Вставить картинку из буфера обмена Windows"))
            .clicked()
        {
            super::paste_clipboard_image(app);
        }
        if ui
            .small_button(bflink_i18n::tr("Сжать"))
            .on_hover_text(bflink_i18n::tr("Свернуть ранние сообщения в резюме без потери истории (/compact)"))
            .clicked()
        {
            super::compact_session(app, &active_id);
        }
        if ui
            .small_button(bflink_i18n::tr("Папка"))
            .on_hover_text(bflink_i18n::tr("Открыть/сменить папку проекта"))
            .clicked()
        {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                if let Some(s) = app.code.store.get_mut(&active_id) {
                    s.root_dir = Some(dir.to_string_lossy().into_owned());
                }
                let _ = app.code.store.save_by_id(&active_id);
                app.code.refresh_git();
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let usage = app
                .code
                .store
                .get(&active_id)
                .map(|s| s.token_usage.total())
                .unwrap_or(0);
            let status_extra = if !app.code.settings.custom_status_line.trim().is_empty() {
                bflink_i18n::trs(format!("{} · {} ток.", app.code.settings.custom_status_line, usage))
            } else {
                bflink_i18n::trs(format!("{usage} ток."))
            };
            muted(ui, status_extra);
        });
    });
}
