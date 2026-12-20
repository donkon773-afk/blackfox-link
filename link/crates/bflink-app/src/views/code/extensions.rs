//! Вкладка «Расширения»: скиллы, плагины со скриптами, коннекторы, справочник инструментов,
//! MCP, хуки и память.
//!
//! Раньше эта вкладка на каждом кадре заново читала с диска скиллы, хуки, плагины и память
//! (десятки файлов 60 раз в секунду). Теперь всё это лежит в кеше и перечитывается раз в
//! 10 с, при смене папки проекта или после изменения здесь же. Долгие действия (проверка
//! коннектора, запуск инструмента плагина) идут в отдельном потоке; результат появляется
//! под карточкой.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bflink_code::automation::open_external;
use bflink_code::connectors::{self, ConnectorDef};
use bflink_code::extensibility::{
    load_skills, load_subagents, HookRule, HooksConfig, InstructionsBundle, McpServerConfig,
    MemoryStore, SkillDef,
};
use bflink_code::plugins::{self, PluginDef, PluginState};
use bflink_code::tools;
use bflink_code::util::bfcode_home;
use eframe::egui::{self, RichText, Ui};

use super::DockTab;
use crate::app::App;
use crate::theme;
use crate::widgets::{chip, elevated, glow_button, muted, pill, segmented};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ExtTab {
    #[default]
    Skills,
    Plugins,
    Connectors,
    Tools,
    Mcp,
    Hooks,
}

/// Снимок расширений для отрисовки.
#[derive(Clone, Default)]
struct ExtCache {
    work_dir: PathBuf,
    loaded_at: f64,
    skills: Vec<SkillDef>,
    plugins: Vec<PluginDef>,
    connectors: Vec<ConnectorDef>,
    subagents: Vec<(String, String)>,
    hooks: Vec<(String, String, String, bool)>,
    memory: Vec<(String, String)>,
    instructions_chars: usize,
}

/// Результаты фоновых действий: ключ — что запускали, значение — вывод (пока идёт — `None`).
type Results = Arc<Mutex<HashMap<String, Option<String>>>>;

fn cache_id() -> egui::Id {
    egui::Id::unique("bfcode-ext-cache")
}

fn results(ctx: &egui::Context) -> Results {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(egui::Id::unique("bfcode-ext-results"), Results::default)
            .clone()
    })
}

/// Сбрасывает кеш: следующий кадр перечитает расширения с диска.
pub fn invalidate(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Arc<ExtCache>>(cache_id()));
}

fn cache(ctx: &egui::Context, work_dir: &Path, include_claude: bool) -> Arc<ExtCache> {
    let now = ctx.input(|i| i.time);
    if let Some(c) = ctx.data(|d| d.get_temp::<Arc<ExtCache>>(cache_id())) {
        if c.work_dir == work_dir && now - c.loaded_at < 10.0 {
            return c;
        }
    }
    let c = Arc::new(ExtCache {
        work_dir: work_dir.to_path_buf(),
        loaded_at: now,
        skills: load_skills(work_dir, include_claude),
        plugins: plugins::load_plugins(Some(work_dir)),
        connectors: connectors::load_connectors(Some(work_dir)),
        subagents: load_subagents(work_dir, include_claude)
            .into_iter()
            .map(|a| (a.name, a.description))
            .collect(),
        hooks: HooksConfig::load(work_dir)
            .hooks
            .into_iter()
            .map(|h| (h.event, h.matcher, h.command, h.enabled))
            .collect(),
        memory: MemoryStore::load(work_dir)
            .notes
            .into_iter()
            .map(|n| (n.key, n.value))
            .collect(),
        instructions_chars: InstructionsBundle::load(work_dir, include_claude)
            .project_md
            .chars()
            .count(),
    });
    ctx.data_mut(|d| d.insert_temp(cache_id(), c.clone()));
    c
}

/// Имена скиллов и команд плагинов для подсказок `/` в поле ввода: (команда, описание).
pub fn slash_suggestions(
    ctx: &egui::Context,
    work_dir: &Path,
    include_claude: bool,
) -> Vec<(String, String)> {
    let c = cache(ctx, work_dir, include_claude);
    let mut out: Vec<(String, String)> = plugins::commands(&c.plugins)
        .into_iter()
        .map(|(n, d, ..)| (format!("/{n}"), d))
        .collect();
    for s in &c.skills {
        let cmd = format!("/{}", s.name);
        if !out.iter().any(|(n, _)| *n == cmd) {
            out.push((cmd, s.description.clone()));
        }
    }
    out
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let work_dir = app.code.active_working_dir();
    let c = cache(&ctx, &work_dir, app.code.settings.include_claude_files);
    let tab_key = egui::Id::unique("bfcode-ext-tab");
    let mut tab: ExtTab = ctx.data_mut(|d| *d.get_temp_mut_or_default::<ExtTab>(tab_key));
    let enabled_plugins = c.plugins.iter().filter(|p| p.enabled).count();
    let tool_count: usize = c
        .plugins
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.tools.len())
        .sum();
    let skills_label = bflink_i18n::trs(format!("Скиллы {}", c.skills.len()));
    let plugins_label = bflink_i18n::trs(format!("Плагины {enabled_plugins}"));
    let conn_label = bflink_i18n::trs(format!(
        "Коннекторы {}",
        c.connectors.iter().filter(|x| x.enabled).count()
    ));
    let tools_label = bflink_i18n::trs(format!("Инструменты {}", tools::catalog().len() + tool_count));
    if segmented(
        ui,
        "bfcode-ext-tabs",
        &mut tab,
        &[
            (ExtTab::Skills, skills_label.as_str()),
            (ExtTab::Plugins, plugins_label.as_str()),
            (ExtTab::Connectors, conn_label.as_str()),
            (ExtTab::Tools, tools_label.as_str()),
            (ExtTab::Mcp, "MCP"),
            (ExtTab::Hooks, bflink_i18n::tr("Хуки и память")),
        ],
    ) {
        ctx.data_mut(|d| d.insert_temp(tab_key, tab));
    }
    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt("bfcode-ext-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| match tab {
            ExtTab::Skills => show_skills(app, ui, &c),
            ExtTab::Plugins => show_plugins(app, ui, &c),
            ExtTab::Connectors => show_connectors(app, ui, &c),
            ExtTab::Tools => show_tools(ui, &c),
            ExtTab::Mcp => show_mcp(app, ui),
            ExtTab::Hooks => show_hooks_memory(app, ui, &c),
        });
}

// ------------------------------------------------------------ скиллы

fn show_skills(app: &mut App, ui: &mut Ui, c: &ExtCache) {
    let filter_key = egui::Id::unique("bfcode-skill-filter");
    let mut filter: String = ui
        .ctx()
        .data_mut(|d| d.get_temp::<String>(filter_key).unwrap_or_default());
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut filter).hint_text(bflink_i18n::tr("Поиск скилла…")).desired_width(160.0));
        let mut auto = app.code.settings.auto_skills;
        if ui
            .checkbox(&mut auto, bflink_i18n::tr("Подбирать сам"))
            .on_hover_text(bflink_i18n::tr("Если скилл не выбран командой /имя, BFCode подберёт его по словам задачи (например, «ошибка» → debug)."))
            .changed()
        {
            app.code.settings.auto_skills = auto;
            let _ = app.code.settings.save();
        }
    });
    ui.ctx()
        .data_mut(|d| d.insert_temp(filter_key, filter.clone()));
    let needle = filter.trim().to_lowercase();
    muted(
        ui,
        bflink_i18n::tr("Скилл — инструкция для модели под тип задачи. Нажмите /имя, чтобы вставить в поле ввода."),
    );
    ui.add_space(4.0);
    for s in c.skills.iter().filter(|s| {
        needle.is_empty()
            || s.name.contains(&needle)
            || s.description.to_lowercase().contains(&needle)
    }) {
        let id = egui::Id::unique(("bfcode-skill", &s.name));
        elevated(ui, id, theme::SIGNAL, theme::BG2, |ui| {
            ui.horizontal(|ui| {
                if chip(ui, &format!("/{}", s.name), false)
                    .on_hover_text(bflink_i18n::tr("Вставить в поле ввода"))
                    .clicked()
                {
                    app.code.input = format!("/{} ", s.name);
                }
                if s.source != "builtin" {
                    pill(ui, theme::OK, bflink_i18n::tr("свой"));
                }
            });
            ui.add(
                egui::Label::new(RichText::new(&s.description).small().color(theme::TEXT2)).wrap(),
            );
            if !s.triggers.is_empty() {
                let shown: Vec<&str> = s.triggers.iter().take(6).map(String::as_str).collect();
                ui.label(
                    RichText::new(bflink_i18n::trs(format!("Срабатывает на: {}", shown.join(", "))))
                        .small()
                        .color(theme::TEXT3),
                );
            }
        });
        ui.add_space(4.0);
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.code.mem_key).hint_text(bflink_i18n::tr("имя-нового-скилла")).desired_width(150.0));
        if ui.button(bflink_i18n::tr("Создать скилл")).clicked() {
            let name: String = app
                .code
                .mem_key
                .trim()
                .to_lowercase()
                .chars()
                .map(|ch| if ch.is_alphanumeric() || ch == '-' { ch } else { '-' })
                .collect();
            if name.trim_matches('-').is_empty() {
                app.code.note = bflink_i18n::tr("Введите имя скилла латиницей, например my-review").into();
            } else {
                let dir = bfcode_home().join("skills").join(&name);
                let file = dir.join("SKILL.md");
                if !file.exists() {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::fs::write(
                        &file,
                        bflink_i18n::trs(format!(
                            "---\nname: {name}\ndescription: Что делает скилл (одна строка)\ntriggers: слово1, слово2\n---\n\nInstructions for the model, step by step:\n1. …\n"
                        )),
                    );
                }
                app.code.mem_key.clear();
                let _ = open_external(&file.to_string_lossy());
                invalidate(ui.ctx());
            }
        }
    });
}

// ------------------------------------------------------------ плагины

fn show_plugins(app: &mut App, ui: &mut Ui, c: &ExtCache) {
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(bflink_i18n::tr("Обновить встроенные"))
            .on_hover_text(bflink_i18n::tr("Переустановить встроенные плагины BFCode (ваши папки не трогаются)"))
            .clicked()
        {
            app.code.note = match plugins::install_builtin_pack(true) {
                Ok(n) => bflink_i18n::trs(format!("Встроенные плагины обновлены: {n}")),
                Err(e) => e,
            };
            invalidate(ui.ctx());
        }
        if ui.button(bflink_i18n::tr("Папка плагинов")).clicked() {
            let home = plugins::plugins_home();
            let _ = std::fs::create_dir_all(&home);
            let _ = open_external(&home.to_string_lossy());
        }
    });
    muted(
        ui,
        bflink_i18n::tr("Плагин — папка с plugin.json и скриптами. Инструменты доверенных плагинов с пометкой «чтение» идут без вопроса (кроме режима «Спрашивать»)."),
    );
    if c.plugins.is_empty() {
        muted(ui, bflink_i18n::tr("Плагинов нет. Нажмите «Обновить встроенные»."));
    }
    let res = results(ui.ctx());
    for p in &c.plugins {
        let id = egui::Id::unique(("bfcode-plugin", &p.id));
        let tint = if p.enabled {
            theme::ACCENT
        } else {
            theme::TEXT3
        };
        elevated(ui, id, tint, theme::BG2, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&p.name).strong().color(if p.enabled {
                    theme::TEXT
                } else {
                    theme::TEXT3
                }));
                if !p.version.is_empty() {
                    ui.label(
                        RichText::new(format!("v{}", p.version))
                            .small()
                            .color(theme::TEXT3),
                    );
                }
                if p.builtin {
                    pill(ui, theme::SIGNAL, bflink_i18n::tr("встроенный"));
                }
                if p.trusted {
                    pill(ui, theme::OK, bflink_i18n::tr("доверенный"));
                }
            });
            if !p.description.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(&p.description).small().color(theme::TEXT2))
                        .wrap(),
                );
            }
            ui.horizontal(|ui| {
                let mut on = p.enabled;
                if ui.checkbox(&mut on, bflink_i18n::tr("Включён")).changed() {
                    let _ = PluginState::set_enabled(&p.id, on);
                    invalidate(ui.ctx());
                }
                let mut trusted = p.trusted;
                if ui
                    .checkbox(&mut trusted, bflink_i18n::tr("Доверять"))
                    .on_hover_text(
                        bflink_i18n::tr("Инструменты «только чтение» этого плагина будут запускаться без вопроса"),
                    )
                    .changed()
                {
                    let _ = PluginState::set_trusted(&p.id, trusted);
                    invalidate(ui.ctx());
                }
            });
            if !p.commands.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for cmd in &p.commands {
                        if chip(ui, &format!("/{}", cmd.name), false)
                            .on_hover_text(&cmd.description)
                            .clicked()
                        {
                            app.code.input = format!("/{} ", cmd.name);
                        }
                    }
                });
            }
            for t in &p.tools {
                let key = format!("tool:{}/{}", p.id, t.name);
                ui.horizontal(|ui| {
                    let runnable = p.enabled && t.required.is_empty();
                    if ui
                        .add_enabled(runnable, egui::Button::new(RichText::new(bflink_i18n::tr("Запуск")).small()))
                        .on_hover_text(if runnable {
                            bflink_i18n::tr("Запустить в папке проекта с параметрами по умолчанию")
                        } else {
                            bflink_i18n::tr("Нужны параметры: инструмент вызывает агент")
                        })
                        .clicked()
                    {
                        run_in_background(ui.ctx(), &res, key.clone(), {
                            let (plugin, tool, dir) = (p.clone(), t.clone(), c.work_dir.clone());
                            move || {
                                let stop = AtomicBool::new(false);
                                plugins::run_tool(&plugin, &tool, &Default::default(), &dir, &stop)
                                    .unwrap_or_else(|e| bflink_i18n::trs(format!("Ошибка: {e}")))
                            }
                        });
                    }
                    ui.label(
                        RichText::new(&t.name)
                            .monospace()
                            .small()
                            .color(theme::SIGNAL),
                    );
                    ui.add(
                        egui::Label::new(RichText::new(&t.description).small().color(theme::TEXT3))
                            .truncate(),
                    );
                });
                show_result(ui, &res, &key);
            }
        });
        ui.add_space(4.0);
    }
}

// ------------------------------------------------------------ коннекторы

fn show_connectors(app: &mut App, ui: &mut Ui, c: &ExtCache) {
    ui.horizontal_wrapped(|ui| {
        if ui.button(bflink_i18n::tr("Открыть connectors.json")).clicked() {
            let path = connectors::user_file();
            if !path.exists() {
                let _ = std::fs::create_dir_all(bfcode_home());
                let _ = std::fs::write(&path, "{\n  \"connectors\": []\n}\n");
            }
            let _ = open_external(&path.to_string_lossy());
        }
        if ui.button(bflink_i18n::tr("Перечитать")).clicked() {
            invalidate(ui.ctx());
        }
    });
    muted(
        ui,
        bflink_i18n::tr("Коннектор — HTTP API, которое агент вызывает по имени. GET к этому ПК или локальной сети — без вопроса, остальное — с подтверждением. Ключи — через ${env:ИМЯ}."),
    );
    let res = results(ui.ctx());
    for conn in &c.connectors {
        let id = egui::Id::unique(("bfcode-connector", &conn.name));
        let key = format!("conn:{}", conn.name);
        elevated(
            ui,
            id,
            if conn.enabled {
                theme::SIGNAL
            } else {
                theme::TEXT3
            },
            theme::BG2,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&conn.name).strong().color(theme::TEXT));
                    pill(ui, theme::TEXT2, &conn.origin);
                    if tools::is_local_url(&conn.base_url) {
                        pill(ui, theme::OK, bflink_i18n::tr("локальный"));
                    }
                });
                ui.add(
                    egui::Label::new(RichText::new(&conn.description).small().color(theme::TEXT2))
                        .wrap(),
                );
                ui.label(
                    RichText::new(&conn.base_url)
                        .monospace()
                        .small()
                        .color(theme::TEXT3),
                );
                ui.horizontal_wrapped(|ui| {
                    for e in &conn.endpoints {
                        ui.label(
                            RichText::new(&e.name)
                                .monospace()
                                .small()
                                .color(theme::SIGNAL),
                        )
                        .on_hover_text(format!("{} {}\n{}", e.method, e.path, e.description));
                    }
                });
                ui.horizontal(|ui| {
                    // проверка: первая точка GET без параметров (обычно health / models)
                    let probe = conn
                        .endpoints
                        .iter()
                        .find(|e| e.method.eq_ignore_ascii_case("GET") && e.params.is_empty());
                    if ui
                        .add_enabled(
                            probe.is_some() && conn.enabled,
                            egui::Button::new(RichText::new(bflink_i18n::tr("Проверить")).small()),
                        )
                        .clicked()
                    {
                        if let Some(e) = probe.cloned() {
                            let def = conn.clone();
                            run_in_background(ui.ctx(), &res, key.clone(), move || {
                                connectors::call(
                                    &def,
                                    &e,
                                    &Default::default(),
                                    Duration::from_secs(8),
                                )
                                .unwrap_or_else(|err| bflink_i18n::trs(format!("Не отвечает: {err}")))
                            });
                        }
                    }
                    let mut on = conn.enabled;
                    if ui.checkbox(&mut on, bflink_i18n::tr("Включён")).changed() {
                        let mut d = conn.clone();
                        d.enabled = on;
                        app.code.note = connectors::save_user_connector(&d)
                            .map(|_| {
                                bflink_i18n::trs(format!(
                                    "Коннектор {}: {}",
                                    d.name,
                                    if on {
                                        bflink_i18n::tr("включён")
                                    } else {
                                        bflink_i18n::tr("выключен")
                                    }
                                ))
                            })
                            .unwrap_or_else(|e| e);
                        invalidate(ui.ctx());
                    }
                    if conn.origin == bflink_i18n::tr("общий") && ui.small_button(bflink_i18n::tr("Убрать")).clicked() {
                        let _ = connectors::remove_user_connector(&conn.name);
                        invalidate(ui.ctx());
                    }
                });
                show_result(ui, &res, &key);
            },
        );
        ui.add_space(4.0);
    }
    let missing: Vec<ConnectorDef> = connectors::templates()
        .into_iter()
        .filter(|t| {
            !c.connectors
                .iter()
                .any(|x| x.name.eq_ignore_ascii_case(&t.name))
        })
        .collect();
    if !missing.is_empty() {
        ui.add_space(4.0);
        ui.label(
            RichText::new(bflink_i18n::tr("Готовые шаблоны"))
                .strong()
                .small()
                .color(theme::ACCENT),
        );
        for t in missing {
            ui.horizontal(|ui| {
                if chip(ui, &format!("+ {}", t.name), false).clicked() {
                    app.code.note = connectors::save_user_connector(&t)
                        .map(|_| bflink_i18n::trs(format!("Коннектор {} добавлен", t.name)))
                        .unwrap_or_else(|e| e);
                    invalidate(ui.ctx());
                }
                ui.add(
                    egui::Label::new(RichText::new(&t.description).small().color(theme::TEXT3))
                        .truncate(),
                );
            });
        }
    }
}

// ------------------------------------------------------------ справочник инструментов

fn show_tools(ui: &mut Ui, c: &ExtCache) {
    muted(
        ui,
        bflink_i18n::tr("Действия, которые модель вызывает одним JSON. Наведите на имя — пример вызова."),
    );
    let mut group = "";
    for d in tools::catalog() {
        if d.group != group {
            group = d.group;
            ui.add_space(6.0);
            ui.label(RichText::new(group).strong().small().color(theme::ACCENT));
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(d.name)
                    .monospace()
                    .small()
                    .color(if d.read_only { theme::OK } else { theme::WARN }),
            )
            .on_hover_text(d.example);
            ui.add(
                egui::Label::new(RichText::new(d.summary).small().color(theme::TEXT2)).truncate(),
            );
        });
    }
    let plugin_tools: Vec<(&PluginDef, &plugins::PluginTool)> = c
        .plugins
        .iter()
        .filter(|p| p.enabled)
        .flat_map(|p| p.tools.iter().map(move |t| (p, t)))
        .collect();
    if !plugin_tools.is_empty() {
        ui.add_space(6.0);
        ui.label(
            RichText::new(bflink_i18n::tr("Инструменты плагинов"))
                .strong()
                .small()
                .color(theme::ACCENT),
        );
        for (p, t) in plugin_tools {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}/{}", p.id, t.name))
                        .monospace()
                        .small()
                        .color(theme::SIGNAL),
                )
                .on_hover_text(format!(
                    "{{\"action\":\"tool\",\"name\":\"{}/{}\",\"args\":{{{}}}}}",
                    p.id,
                    t.name,
                    t.params
                        .keys()
                        .map(|k| format!("\"{k}\":…"))
                        .collect::<Vec<_>>()
                        .join(",")
                ));
                ui.add(
                    egui::Label::new(RichText::new(&t.description).small().color(theme::TEXT2))
                        .truncate(),
                );
            });
        }
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(bflink_i18n::tr("зелёные")).small().color(theme::OK));
        muted(ui, bflink_i18n::tr("— только чтение,"));
        ui.label(RichText::new(bflink_i18n::tr("жёлтые")).small().color(theme::WARN));
        muted(ui, bflink_i18n::tr("— меняют файлы или систему."));
    });
}

// ------------------------------------------------------------ MCP

fn show_mcp(app: &mut App, ui: &mut Ui) {
    let active_id = app.code.active_id.clone();
    ui.horizontal_wrapped(|ui| {
        if ui.small_button(bflink_i18n::tr("Импорт .mcp.json…")).clicked() {
            if let Some(p) = rfd::FileDialog::new().pick_file() {
                match app.code.mcp.import_from_file(&p) {
                    Ok(n) => app.code.note = bflink_i18n::trs(format!("Импортировано MCP: {n}")),
                    Err(e) => app.code.note = e,
                }
            }
        }
    });
    if app.code.mcp.servers.is_empty() {
        muted(
            ui,
            bflink_i18n::tr("MCP-серверов нет. Импортируйте .mcp.json или добавьте сервер ниже."),
        );
    }
    for srv in app.code.mcp.servers.clone() {
        let enabled = app
            .code
            .store
            .get(&active_id)
            .and_then(|s| s.mcp_enabled.get(&srv.name).copied())
            .unwrap_or(srv.enabled);
        elevated(
            ui,
            egui::Id::unique(("bfcode-mcp", &srv.name)),
            theme::OK,
            theme::BG2,
            |ui| {
                ui.horizontal(|ui| {
                    let mut on = enabled;
                    if ui
                        .checkbox(&mut on, RichText::new(&srv.name).strong())
                        .changed()
                    {
                        if let Some(s) = app.code.store.get_mut(&active_id) {
                            s.mcp_enabled.insert(srv.name.clone(), on);
                        }
                        let _ = app.code.store.save_by_id(&active_id);
                    }
                    if ui.small_button(bflink_i18n::tr("Переподкл.")).clicked() {
                        let srv_c = srv.clone();
                        app.tx.spawn(move |tx| {
                            let res = bflink_code::extensibility::mcp_list_tools(&srv_c);
                            tx.send(crate::worker::Msg::CodeMcpTools(srv_c.name, res));
                        });
                    }
                });
                ui.label(
                    RichText::new(format!("{} {}", srv.command, srv.args.join(" ")))
                        .monospace()
                        .small()
                        .color(theme::TEXT3),
                );
                if let Some(tools) = app.code.mcp_tools.get(&srv.name) {
                    muted(ui, bflink_i18n::trs(format!("инструментов: {}", tools.len())));
                }
            },
        );
        ui.add_space(4.0);
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.code.new_mcp_name)
                .desired_width(70.0)
                .hint_text(bflink_i18n::tr("имя")),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.code.new_mcp_cmd)
                .desired_width(130.0)
                .hint_text(bflink_i18n::tr("команда")),
        );
        if glow_button(ui, !app.code.new_mcp_name.trim().is_empty(), bflink_i18n::tr("Добавить")).clicked() {
            app.code.mcp.servers.push(McpServerConfig {
                name: std::mem::take(&mut app.code.new_mcp_name),
                command: std::mem::take(&mut app.code.new_mcp_cmd),
                args: Vec::new(),
                env: Default::default(),
                enabled: true,
            });
            let _ = app.code.mcp.save();
        }
    });
}

// ------------------------------------------------------------ хуки, субагенты, память

fn show_hooks_memory(app: &mut App, ui: &mut Ui, c: &ExtCache) {
    let work_dir = c.work_dir.clone();
    ui.label(
        RichText::new(bflink_i18n::tr("Хуки (.bfcode/settings.json)"))
            .strong()
            .small()
            .color(theme::WARN),
    );
    if c.hooks.is_empty() {
        muted(
            ui,
            bflink_i18n::tr("Хуков нет. Хук — команда после события: AfterEdit, TurnComplete…"),
        );
    }
    for (event, matcher, command, enabled) in &c.hooks {
        ui.label(
            RichText::new(format!(
                "{event} [{matcher}] → {command}{}",
                if *enabled { "" } else { bflink_i18n::tr(" (выкл.)") }
            ))
            .small()
            .monospace()
            .color(if *enabled { theme::TEXT } else { theme::TEXT3 }),
        );
    }
    if ui.small_button(bflink_i18n::tr("+ Пример хука AfterEdit")).clicked() {
        let mut hooks = HooksConfig::load(&work_dir);
        hooks.hooks.push(HookRule {
            event: "AfterEdit".into(),
            matcher: ".rs".into(),
            command: "cargo check".into(),
            enabled: false,
        });
        let _ = hooks.save_project(&work_dir);
        invalidate(ui.ctx());
    }

    ui.separator();
    ui.label(RichText::new(bflink_i18n::tr("Субагенты")).strong().small().color(theme::OK));
    for (name, desc) in &c.subagents {
        ui.label(
            RichText::new(format!("● {name} — {desc}"))
                .small()
                .color(theme::TEXT2),
        );
    }

    ui.separator();
    ui.label(
        RichText::new(bflink_i18n::tr("Инструкции и память проекта"))
            .strong()
            .small()
            .color(theme::ACCENT),
    );
    if c.instructions_chars > 0 {
        muted(
            ui,
            bflink_i18n::trs(format!(
                "Инструкции проекта (BFCODE.md / CLAUDE.md / AGENTS.md): {} симв.",
                c.instructions_chars
            )),
        );
    }
    if ui.small_button(bflink_i18n::tr("Открыть BFCODE.md проекта")).clicked() {
        let p = work_dir.join("BFCODE.md");
        if !p.exists() {
            let _ = std::fs::write(&p, bflink_i18n::tr("# Инструкции проекта для BFCode\n\n"));
        }
        super::inspector::open_file_preview(app, "BFCODE.md", &p);
        app.code.dock_tab = DockTab::Files;
    }
    for (k, v) in &c.memory {
        ui.label(
            RichText::new(format!("· {k}: {v}"))
                .small()
                .color(theme::TEXT2),
        );
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.code.mem_key)
                .desired_width(70.0)
                .hint_text(bflink_i18n::tr("ключ")),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.code.mem_val)
                .desired_width(120.0)
                .hint_text(bflink_i18n::tr("заметка")),
        );
        if ui.small_button("+").clicked() && !app.code.mem_key.trim().is_empty() {
            let mut mem = MemoryStore::load(&work_dir);
            mem.upsert(
                std::mem::take(&mut app.code.mem_key),
                std::mem::take(&mut app.code.mem_val),
            );
            let _ = mem.save(&work_dir);
            invalidate(ui.ctx());
        }
    });
}

// ------------------------------------------------------------ фоновые действия

fn run_in_background(
    ctx: &egui::Context,
    res: &Results,
    key: String,
    job: impl FnOnce() -> String + Send + 'static,
) {
    if let Ok(mut m) = res.lock() {
        if matches!(m.get(&key), Some(None)) {
            return; // уже идёт
        }
        m.insert(key.clone(), None);
    }
    let (res, ctx) = (res.clone(), ctx.clone());
    std::thread::spawn(move || {
        let out = job();
        if let Ok(mut m) = res.lock() {
            m.insert(key, Some(out));
        }
        ctx.request_repaint();
    });
}

fn show_result(ui: &mut Ui, res: &Results, key: &str) {
    let state = res.lock().ok().and_then(|m| m.get(key).cloned());
    match state {
        Some(None) => {
            ui.horizontal(|ui| {
                ui.spinner();
                muted(ui, bflink_i18n::tr("выполняется…"));
            });
        }
        Some(Some(text)) => {
            let mut close = false;
            egui::Frame::new()
                .fill(theme::BG_INPUT)
                .stroke(egui::Stroke::new(1.0, theme::LINE))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt(("bfcode-ext-out", key))
                        .max_height(180.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(text.trim()).monospace().small())
                                    .wrap(),
                            );
                        });
                    if ui.small_button(bflink_i18n::tr("Скрыть")).clicked() {
                        close = true;
                    }
                });
            if close {
                if let Ok(mut m) = res.lock() {
                    m.remove(key);
                }
            }
        }
        None => {}
    }
}
