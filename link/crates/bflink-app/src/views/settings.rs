//! «Настройки» tab: program settings that used to be spread over other tabs,
//! plus the ones that had no editor at all.
//!
//! Terminal settings (`terminal.json`) are saved through `App::save`, BFCode
//! settings through `CodeSettings::save`. Interface scale is kept in the
//! terminal file's `extra` map, so older versions simply ignore it.

use bflink_code::session::{OutputStyle, PermissionMode};
use bflink_i18n::{tr, trs};
use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, muted, section, title};

const ZOOM_KEY: &str = "ui_zoom";

/// Interface scale saved in `terminal.json` (1.0 when not set).
pub fn zoom(app: &App) -> f32 {
    app.cfg
        .extra
        .get(ZOOM_KEY)
        .and_then(|v| v.as_f64())
        .map_or(1.0, |z| (z as f32).clamp(0.7, 2.0))
}

fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(240.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(240.0);
            ui.label(RichText::new(label).color(theme::TEXT2));
        });
        changed = add(ui);
    });
    changed
}

fn text(ui: &mut Ui, v: &mut String, width: f32) -> bool {
    ui.add(egui::TextEdit::singleline(v).desired_width(width)).changed()
}

fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(
        ui,
        tr("Настройки"),
        tr("Все параметры программы в одном месте. Изменения сохраняются сразу."),
    );
    let mut cfg_changed = false;
    let mut code_changed = false;

    // ---------------------------------------------------------------- interface
    card(ui, |ui| {
        section(ui, tr("Интерфейс"));
        row(ui, tr("Язык"), |ui| {
            crate::app::language_picker(ui);
            false
        });
        let mut z = zoom(app);
        if row(ui, tr("Масштаб интерфейса"), |ui| {
            ui.add(egui::Slider::new(&mut z, 0.7..=2.0).step_by(0.05).fixed_decimals(2)).changed()
        }) {
            app.cfg.extra.insert(ZOOM_KEY.into(), z.into());
            ui.ctx().set_zoom_factor(z);
            cfg_changed = true;
        }
    });
    ui.add_space(10.0);

    // ---------------------------------------------------------------- this PC
    card(ui, |ui| {
        section(ui, tr("Этот ПК"));
        let pc = &mut app.cfg.pc;
        cfg_changed |= row(ui, tr("Адрес сервера модели"), |ui| text(ui, &mut pc.server_host, 160.0));
        cfg_changed |= row(ui, tr("Порт сервера модели"), |ui| {
            ui.add(egui::DragValue::new(&mut pc.server_port).range(1024..=65535)).changed()
        });
        cfg_changed |= row(ui, tr("IP этого ПК в сети"), |ui| text(ui, &mut pc.pc_lan_ip, 160.0));
        muted(ui, tr("Пусто — определить автоматически. Этот адрес машины используют для связи с ПК."));
        cfg_changed |= row(ui, tr("Папка программ движков"), |ui| text(ui, &mut pc.bin_dir, 360.0));
        ui.label(RichText::new(tr("Папки с моделями · по одной в строке")).color(theme::TEXT2));
        let mut dirs = pc.model_dirs.join("\n");
        if ui
            .add(egui::TextEdit::multiline(&mut dirs).desired_rows(3).desired_width(f32::INFINITY))
            .changed()
        {
            pc.model_dirs = dirs.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
            cfg_changed = true;
        }
        ui.add_space(4.0);
        ui.label(RichText::new(tr("Свои пути к движкам")).color(theme::TEXT2));
        let ids: Vec<String> = pc.engine_paths.keys().cloned().collect();
        if ids.is_empty() {
            muted(ui, tr("Не заданы. Пути добавляются на вкладке «Движки»."));
        }
        for id in ids {
            let mut remove = false;
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(egui::vec2(140.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_width(140.0);
                    ui.label(RichText::new(&id).monospace());
                });
                if let Some(v) = pc.engine_paths.get_mut(&id) {
                    cfg_changed |= text(ui, v, 330.0);
                }
                remove = ui.small_button("×").on_hover_text(tr("Убрать")).clicked();
            });
            if remove {
                pc.engine_paths.remove(&id);
                cfg_changed = true;
            }
        }
    });
    ui.add_space(10.0);

    // ---------------------------------------------------------------- external
    card(ui, |ui| {
        section(ui, tr("Внешние серверы моделей"));
        let e = &mut app.cfg.external;
        cfg_changed |= row(ui, "Ollama", |ui| text(ui, &mut e.ollama_url, 300.0));
        cfg_changed |= row(ui, "LM Studio", |ui| text(ui, &mut e.lmstudio_url, 300.0));
        cfg_changed |= row(ui, tr("OpenAI-совместимый"), |ui| text(ui, &mut e.openai_url, 300.0));
        muted(ui, tr("Пустой адрес — сервер не опрашивается."));
    });
    ui.add_space(10.0);

    // ---------------------------------------------------------------- chat
    card(ui, |ui| {
        section(ui, tr("Чат: значения по умолчанию"));
        let c = &mut app.cfg.chat;
        cfg_changed |= row(ui, tr("Температура"), |ui| {
            ui.add(egui::Slider::new(&mut c.temperature, 0.0..=2.0).step_by(0.05)).changed()
        });
        cfg_changed |= row(ui, tr("Токенов в ответе, не больше"), |ui| {
            ui.add(egui::DragValue::new(&mut c.max_tokens).range(16..=131_072)).changed()
        });
        ui.label(RichText::new(tr("Системная подсказка")).color(theme::TEXT2));
        cfg_changed |= ui
            .add(egui::TextEdit::multiline(&mut c.system).desired_rows(3).desired_width(f32::INFINITY))
            .changed();
    });
    ui.add_space(10.0);

    // ---------------------------------------------------------------- BFCode
    card(ui, |ui| {
        section(ui, tr("BFCode"));
        let s = &mut app.code.settings;
        code_changed |= row(ui, tr("Режим разрешений по умолчанию"), |ui| {
            let mut c = false;
            egui::ComboBox::from_id_salt("bfcode_permission")
                .selected_text(tr(s.default_permission_mode.label()))
                .show_ui(ui, |ui| {
                    for m in PermissionMode::ALL {
                        c |= ui.selectable_value(&mut s.default_permission_mode, m, tr(m.label())).changed();
                    }
                });
            c
        });
        code_changed |= row(ui, tr("Стиль ответов по умолчанию"), |ui| {
            let mut c = false;
            egui::ComboBox::from_id_salt("bfcode_style")
                .selected_text(tr(s.default_output_style.label()))
                .show_ui(ui, |ui| {
                    for m in OutputStyle::ALL {
                        c |= ui.selectable_value(&mut s.default_output_style, m, tr(m.label())).changed();
                    }
                });
            c
        });
        code_changed |= row(ui, tr("Подхватывать .claude/ и CLAUDE.md"), |ui| ui.checkbox(&mut s.include_claude_files, "").changed());
        code_changed |= row(ui, tr("Подбирать навык по тексту задачи"), |ui| ui.checkbox(&mut s.auto_skills, "").changed());
        code_changed |= row(ui, tr("Разрешить облачные/внешние API"), |ui| ui.checkbox(&mut s.allow_remote_providers, "").changed());
        code_changed |= row(ui, tr("Уведомлять о завершении хода"), |ui| ui.checkbox(&mut s.notify_on_done, "").changed());
        code_changed |= row(ui, tr("Keep awake по умолчанию"), |ui| ui.checkbox(&mut s.keep_awake_default, "").changed());
        code_changed |= row(ui, tr("Сжимать историю после, символов"), |ui| {
            ui.add(egui::DragValue::new(&mut s.compact_threshold_chars).range(4_000..=4_000_000).speed(1000)).changed()
        });
        code_changed |= row(ui, tr("Префикс веток"), |ui| text(ui, &mut s.branch_prefix, 140.0));
        code_changed |= row(ui, tr("Авто-архив сессий через, дней (0 — выкл.)"), |ui| {
            ui.add(egui::DragValue::new(&mut s.auto_archive_days).range(0..=365)).changed()
        });
        code_changed |= row(ui, tr("Строка состояния"), |ui| text(ui, &mut s.custom_status_line, 260.0));
        code_changed |= row(ui, tr("Цвет акцента (#RRGGBB, пусто — по теме)"), |ui| text(ui, &mut s.accent_override_hex, 100.0));
        ui.add_space(4.0);
        section(ui, tr("Удалённое управление и браузер"));
        code_changed |= row(ui, tr("Remote Control при запуске"), |ui| ui.checkbox(&mut s.remote_control_default, "").changed());
        code_changed |= row(ui, tr("Доступ из LAN / Tailscale"), |ui| ui.checkbox(&mut s.remote_control_lan, "").changed());
        code_changed |= row(ui, tr("Порт Remote Control"), |ui| {
            ui.add(egui::DragValue::new(&mut s.remote_control_port).range(1024..=65535)).changed()
        });
        code_changed |= row(ui, tr("Порт отладки браузера (CDP)"), |ui| {
            ui.add(egui::DragValue::new(&mut s.browser_cdp_port).range(1024..=65535)).changed()
        });
        muted(ui, tr("Порты применяются при следующем включении Remote Control и браузера."));
    });
    ui.add_space(10.0);

    // ---------------------------------------------------------------- folders
    card(ui, |ui| {
        section(ui, tr("Папки"));
        ui.horizontal_wrapped(|ui| {
            if ui.button(tr("Папка настроек")).clicked() {
                open_folder(&bflink_core::paths::home_dir());
            }
            if ui.button(tr("Папка BFCode")).clicked() {
                open_folder(&bflink_code::util::bfcode_home());
            }
        });
        muted(ui, trs(format!("Настройки: {}", bflink_core::paths::terminal_path().display())));
    });

    if cfg_changed {
        app.save();
    }
    if code_changed {
        if let Err(e) = app.code.settings.save() {
            app.log(trs(format!("Не удалось сохранить настройки BFCode: {e}")));
        }
    }
}
