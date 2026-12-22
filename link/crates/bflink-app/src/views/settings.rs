//! «Настройки» tab: program settings that used to be spread over other tabs,
//! plus the ones that had no editor at all.
//!
//! Terminal settings (`terminal.json`) are saved through `App::save`, BFCode
//! settings through `CodeSettings::save`. Interface scale is kept in the
//! terminal file's `extra` map, so older versions simply ignore it.

use bflink_code::session::{OutputStyle, PermissionMode};
use bflink_core::TerminalConfig;
use bflink_i18n::tr;
use eframe::egui::{self, Align, Layout, RichText, Stroke, Ui};

use crate::app::App;
use crate::icons::Icon;
use crate::motion::{self, Level};
use crate::theme;
use crate::widgets::{self, card, icon_button, muted, segmented, segmented_width, switch, title};

const ZOOM_KEY: &str = "ui_zoom";
const MOTION_KEY: &str = "ui_motion";
/// Wider rows would tear a label away from its control.
const MAX_WIDTH: f32 = 780.0;

/// Interface scale saved in `terminal.json` (1.0 when not set).
pub fn zoom(app: &App) -> f32 {
    app.cfg
        .extra
        .get(ZOOM_KEY)
        .and_then(|v| v.as_f64())
        .map_or(1.0, |z| (z as f32).clamp(0.7, 2.0))
}

/// Motion level at start: `BFLINK_MOTION`, the saved choice, then the Windows setting.
pub fn motion_level(cfg: &TerminalConfig) -> Level {
    let env = std::env::var("BFLINK_MOTION").ok();
    let saved = cfg.extra.get(MOTION_KEY).and_then(|v| v.as_str());
    motion::choose(env.as_deref(), saved, bflink_sys::animations_enabled())
}

/// One setting: a hairline, the label on the left, the control at the right edge.
fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> bool) -> bool {
    noted(ui, label, "", add)
}

/// The same with an explanation under the label.
fn noted(ui: &mut Ui, label: &str, note: &str, add: impl FnOnce(&mut Ui) -> bool) -> bool {
    // the line runs exactly between two rows
    let top = ui.cursor().top() - ui.spacing().item_spacing.y * 0.5;
    ui.painter().hline(
        ui.max_rect().x_range(),
        top,
        Stroke::new(1.0, theme::LINE.gamma_multiply(0.7)),
    );
    ui.horizontal(|ui| {
        ui.set_min_height(34.0);
        let half = ui.available_width() * 0.52;
        ui.allocate_ui_with_layout(egui::vec2(half, 34.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_width(half);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                // a two-line label is as tall as the control next to it, a single line is centred
                if note.is_empty() {
                    ui.add_space(8.0);
                } else {
                    ui.add_space(5.0);
                }
                ui.add(egui::Label::new(RichText::new(label).color(theme::TEXT)).wrap());
                if !note.is_empty() {
                    ui.add(egui::Label::new(RichText::new(note).size(theme::T_NOTE).color(theme::TEXT3)).wrap());
                    ui.add_space(5.0);
                }
            });
        });
        ui.with_layout(Layout::right_to_left(Align::Center), add).inner
    })
    .inner
}

fn text(ui: &mut Ui, v: &mut String, width: f32) -> bool {
    ui.add(egui::TextEdit::singleline(v).desired_width(width.min(ui.available_width() - 24.0)))
        .changed()
}

/// A value to type and a slider to drag, centred on one line.
fn slider(ui: &mut Ui, v: &mut f32, range: std::ops::RangeInclusive<f32>) -> egui::Response {
    let bar = ui.add(egui::Slider::new(v, range.clone()).step_by(0.05).show_value(false));
    bar | ui.add(egui::DragValue::new(v).range(range).speed(0.01).fixed_decimals(2))
}

fn toggle(ui: &mut Ui, label: &str, on: &mut bool) -> bool {
    row(ui, label, |ui| switch(ui, on, label).changed())
}

/// A field that needs the whole width, with its label above.
fn block(ui: &mut Ui, label: &str, v: &mut String) -> bool {
    row(ui, label, |_| false);
    ui.add_space(-theme::SPACE_XS);
    let changed = ui
        .add(egui::TextEdit::multiline(v).desired_rows(3).desired_width(f32::INFINITY))
        .changed();
    ui.add_space(theme::SPACE_XS);
    changed
}

/// A card heading with air before the first hairline.
fn section(ui: &mut Ui, text: &str) {
    widgets::section(ui, text);
    ui.add_space(theme::SPACE_XS);
}

fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

pub fn show(app: &mut App, ui: &mut Ui) {
    ui.set_max_width(MAX_WIDTH);
    title(
        ui,
        tr("Настройки"),
        tr("Все параметры программы в одном месте. Изменения сохраняются сразу."),
    );
    let mut cfg_changed = false;
    let mut code_changed = false;

    interface(app, ui, &mut cfg_changed);

    // ---------------------------------------------------------------- this PC
    card(ui, |ui| {
        section(ui, tr("Этот ПК"));
        let pc = &mut app.cfg.pc;
        cfg_changed |= row(ui, tr("Адрес сервера модели"), |ui| text(ui, &mut pc.server_host, 160.0));
        cfg_changed |= row(ui, tr("Порт сервера модели"), |ui| {
            ui.add(egui::DragValue::new(&mut pc.server_port).range(1024..=65535)).changed()
        });
        cfg_changed |= noted(
            ui,
            tr("IP этого ПК в сети"),
            tr("Пусто — определить автоматически. Этот адрес машины используют для связи с ПК."),
            |ui| text(ui, &mut pc.pc_lan_ip, 160.0),
        );
        cfg_changed |= row(ui, tr("Папка программ движков"), |ui| text(ui, &mut pc.bin_dir, 340.0));
        let mut dirs = pc.model_dirs.join("\n");
        if block(ui, tr("Папки с моделями · по одной в строке"), &mut dirs) {
            pc.model_dirs = dirs.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
            cfg_changed = true;
        }
        let ids: Vec<String> = pc.engine_paths.keys().cloned().collect();
        let none = if ids.is_empty() { tr("Не заданы. Пути добавляются на вкладке «Движки».") } else { "" };
        noted(ui, tr("Свои пути к движкам"), none, |_| false);
        for id in ids {
            let mut remove = false;
            ui.horizontal(|ui| {
                crate::widgets::cell(ui, 140.0, |ui| {
                    ui.label(RichText::new(&id).monospace().color(theme::TEXT2));
                });
                if let Some(v) = pc.engine_paths.get_mut(&id) {
                    let width = ui.available_width() - 60.0;
                    cfg_changed |= text(ui, v, width);
                }
                remove = icon_button(ui, Icon::Close, tr("Убрать")).clicked();
            });
            if remove {
                pc.engine_paths.remove(&id);
                cfg_changed = true;
            }
        }
    });

    // ---------------------------------------------------------------- external
    card(ui, |ui| {
        section(ui, tr("Внешние серверы моделей"));
        muted(ui, tr("Пустой адрес — сервер не опрашивается."));
        let e = &mut app.cfg.external;
        cfg_changed |= row(ui, "Ollama", |ui| text(ui, &mut e.ollama_url, 300.0));
        cfg_changed |= row(ui, "LM Studio", |ui| text(ui, &mut e.lmstudio_url, 300.0));
        cfg_changed |= row(ui, tr("OpenAI-совместимый"), |ui| text(ui, &mut e.openai_url, 300.0));
    });

    // ---------------------------------------------------------------- chat
    card(ui, |ui| {
        section(ui, tr("Чат: значения по умолчанию"));
        let c = &mut app.cfg.chat;
        cfg_changed |= row(ui, tr("Температура"), |ui| {
            slider(ui, &mut c.temperature, 0.0..=2.0).changed()
        });
        cfg_changed |= row(ui, tr("Токенов в ответе, не больше"), |ui| {
            ui.add(egui::DragValue::new(&mut c.max_tokens).range(16..=131_072)).changed()
        });
        cfg_changed |= block(ui, tr("Системная подсказка"), &mut c.system);
    });

    // ---------------------------------------------------------------- BFCode
    card(ui, |ui| {
        section(ui, tr("BFCode"));
        let s = &mut app.code.settings;
        code_changed |= row(ui, tr("Режим разрешений по умолчанию"), |ui| {
            let mut c = false;
            egui::ComboBox::from_id_salt("bfcode_permission")
                .width(220.0)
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
                .width(220.0)
                .selected_text(tr(s.default_output_style.label()))
                .show_ui(ui, |ui| {
                    for m in OutputStyle::ALL {
                        c |= ui.selectable_value(&mut s.default_output_style, m, tr(m.label())).changed();
                    }
                });
            c
        });
        code_changed |= toggle(ui, tr("Подхватывать .claude/ и CLAUDE.md"), &mut s.include_claude_files);
        code_changed |= toggle(ui, tr("Подбирать навык по тексту задачи"), &mut s.auto_skills);
        code_changed |= toggle(ui, tr("Разрешить облачные/внешние API"), &mut s.allow_remote_providers);
        code_changed |= toggle(ui, tr("Уведомлять о завершении хода"), &mut s.notify_on_done);
        code_changed |= toggle(ui, tr("Keep awake по умолчанию"), &mut s.keep_awake_default);
        code_changed |= row(ui, tr("Сжимать историю после, символов"), |ui| {
            ui.add(egui::DragValue::new(&mut s.compact_threshold_chars).range(4_000..=4_000_000).speed(1000)).changed()
        });
        code_changed |= row(ui, tr("Префикс веток"), |ui| text(ui, &mut s.branch_prefix, 140.0));
        code_changed |= row(ui, tr("Авто-архив сессий через, дней (0 — выкл.)"), |ui| {
            ui.add(egui::DragValue::new(&mut s.auto_archive_days).range(0..=365)).changed()
        });
        code_changed |= row(ui, tr("Строка состояния"), |ui| text(ui, &mut s.custom_status_line, 260.0));
        code_changed |= row(ui, tr("Цвет акцента (#RRGGBB, пусто — по теме)"), |ui| text(ui, &mut s.accent_override_hex, 100.0));
    });

    card(ui, |ui| {
        section(ui, tr("Удалённое управление и браузер"));
        muted(ui, tr("Порты применяются при следующем включении Remote Control и браузера."));
        let s = &mut app.code.settings;
        code_changed |= toggle(ui, tr("Remote Control при запуске"), &mut s.remote_control_default);
        code_changed |= toggle(ui, tr("Доступ из LAN / Tailscale"), &mut s.remote_control_lan);
        code_changed |= row(ui, tr("Порт Remote Control"), |ui| {
            ui.add(egui::DragValue::new(&mut s.remote_control_port).range(1024..=65535)).changed()
        });
        code_changed |= row(ui, tr("Порт отладки браузера (CDP)"), |ui| {
            ui.add(egui::DragValue::new(&mut s.browser_cdp_port).range(1024..=65535)).changed()
        });
    });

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
        // the path itself is data: it must not go through the translator
        muted(ui, format!("{} {}", tr("Настройки:"), bflink_core::paths::terminal_path().display()));
    });

    // both files are written once the user stops typing or dragging
    if cfg_changed {
        app.save_soon();
    }
    if code_changed {
        app.save_code_soon();
    }
}

fn interface(app: &mut App, ui: &mut Ui, cfg_changed: &mut bool) {
    card(ui, |ui| {
        section(ui, tr("Интерфейс"));
        row(ui, tr("Язык"), |ui| {
            crate::app::language_picker(ui);
            false
        });
        // the scale is applied on release: the slider would otherwise run from under the mouse
        let key = egui::Id::unique("zoom-draft");
        let mut z = ui.data(|d| d.get_temp(key)).unwrap_or_else(|| zoom(app));
        row(ui, tr("Масштаб интерфейса"), |ui| {
            let r = slider(ui, &mut z, 0.7..=2.0);
            if r.changed() {
                ui.data_mut(|d| d.insert_temp(key, z));
            }
            let done = r.drag_stopped() || (r.changed() && !r.dragged());
            if done {
                ui.data_mut(|d| d.remove::<f32>(key));
                app.cfg.extra.insert(ZOOM_KEY.into(), z.into());
                ui.ctx().set_zoom_factor(z);
                *cfg_changed = true;
            }
            done
        });
        let mut level = motion::level();
        noted(
            ui,
            tr("Движение интерфейса"),
            tr("«Меньше» оставляет только короткое проявление: без сдвигов и бегущих индикаторов."),
            |ui| {
                let items = [
                    (Level::Full, tr("Полное")),
                    (Level::Reduced, tr("Меньше")),
                    (Level::Off, tr("Выключено")),
                ];
                let width = segmented_width(ui, &items).min(ui.available_width());
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 34.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        if segmented(ui, "motion-level", &mut level, &items) {
                            motion::switch(ui.ctx(), level);
                            app.cfg.extra.insert(MOTION_KEY.into(), level.code().into());
                            *cfg_changed = true;
                        }
                    },
                );
                false
            },
        );
    });
}
