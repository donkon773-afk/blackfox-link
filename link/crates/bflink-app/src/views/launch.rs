//! Выбор движка и модели, наборы, автоподбор, все параметры движка и готовая команда.
//!
//! Параметры не перечисляются здесь по одному: вкладка рисует реестр
//! `bflink_engines::params` — подпись, «?» со справкой и подходящий элемент управления.

use bflink_core::config::Preset;
use bflink_engines::bfmoe;
use bflink_engines::launch::{command, distributed, problems, warnings};
use bflink_engines::llama::{cmd_to_text, supported, tensor_split, RpcNode};
use bflink_engines::params::{self, Group, Kind, Param, Val, BFMOE, LLAMA};
use bflink_engines::presets::{self, LocalModel};
use bflink_engines::runtimes::{self, EXL3, IK};
use bflink_engines::strata;
use bflink_engines::tune::{self, Hardware, Tuning};
use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, cell, code, gb, help, muted, primary, section, title};
use crate::worker::{MachineState, Msg};

#[derive(Default)]
pub struct State {
    /// Имя для «Сохранить текущие».
    preset_name: String,
    /// Набор привязать к выбранной модели.
    preset_for_model: bool,
    /// Последний автоподбор на этой вкладке: для какой модели, что и почему выбрано.
    last_tuning: Option<(String, Tuning)>,
    /// Раскрыть все группы (для снимков экрана).
    pub expand_all: bool,
    /// Карточка «Команда»: проверки читают заголовок GGUF и смотрят файлы на диске, это
    /// десятки миллисекунд. Считаем заново, только когда меняются настройки, и раз в 2 с.
    command: Option<CommandCache>,
    /// Для каких настроек проверка сейчас идёт в фоне.
    pending: Option<String>,
}

struct CommandCache {
    key: String,
    at: std::time::Instant,
    errors: Vec<String>,
    notes: Vec<String>,
    text: String,
}

pub fn on_command(
    app: &mut App,
    key: String,
    errors: Vec<String>,
    notes: Vec<String>,
    text: String,
) {
    if app.launch.pending.as_ref() == Some(&key) {
        app.launch.pending = None;
    }
    app.launch.command = Some(CommandCache {
        key,
        at: std::time::Instant::now(),
        errors,
        notes,
        text,
    });
}

const COMMAND_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// Включённые машины с памятью первой видеокарты (свободной, если известна).
pub fn nodes(app: &App) -> Vec<(String, RpcNode)> {
    app.cfg
        .machines
        .iter()
        .filter(|m| m.enabled)
        .map(|m| {
            let device_mb = match app.machine_state(&m.id) {
                Some(MachineState::Online(s, _)) => s
                    .system
                    .gpus
                    .first()
                    .and_then(|g| g.mem_free_mb.or(g.mem_total_mb))
                    .map(|mb| vec![mb as u64])
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            (
                m.name.clone(),
                RpcNode {
                    addr: m.rpc_addr(),
                    device_mb,
                },
            )
        })
        .collect()
}

/// Железо этого ПК по последнему опросу.
pub fn hardware(app: &App) -> Hardware {
    let gpu = app.poll.pc.gpus.first();
    Hardware {
        vram_total_mb: gpu.and_then(|g| g.mem_total_mb).unwrap_or(0.0) as u64,
        vram_free_mb: gpu.and_then(|g| g.mem_free_mb).map(|mb| mb as u64),
        ram_total_gb: app.poll.pc.ram.total_gb,
        cpu_threads: std::thread::available_parallelism().map_or(4, |n| n.get() as u32),
        cpu_cores: bflink_sys::physical_cores().unwrap_or(0),
    }
}

/// Модели на диске для наборов.
fn local_models(app: &App) -> Vec<LocalModel> {
    app.models
        .rows
        .iter()
        .map(|r| {
            let arch = r.info.as_ref().map_or("", |i| i.arch());
            LocalModel {
                path: r.path.to_string_lossy().into_owned(),
                family: r.facts.as_ref().and_then(|f| f.family),
                llama: r.info.is_some() && !bflink_engines::llama::UNSUPPORTED_ARCH.contains(&arch),
                bfmoe: r.facts.as_ref().is_some_and(|f| f.bfmoe.is_ok()),
                arch: arch.to_string(),
            }
        })
        .collect()
}

/// Запоминает автоподбор как набор этой модели (заменяя прежний для того же движка).
fn store_auto(app: &mut App, model: &str, t: &Tuning) {
    app.cfg
        .presets
        .retain(|p| !(p.auto && p.model == model && p.engine == t.engine));
    app.cfg.presets.push(t.to_preset(model));
}

/// Автоподбор после скачивания: наборы для каждого движка, который откроет модель.
pub fn tune_downloaded(app: &mut App, path: &std::path::Path) {
    let Some(facts) = app
        .models
        .rows
        .iter()
        .find(|r| r.path == path)
        .and_then(|r| r.facts.clone())
    else {
        app.log(bflink_i18n::tr("Автоподбор: заголовок модели не читается."));
        return;
    };
    let hw = hardware(app);
    let model = path.to_string_lossy().into_owned();
    let mut engines = vec![LLAMA];
    if facts.bfmoe.is_ok() {
        engines.push(BFMOE);
    }
    for engine in engines {
        let t = tune::tune(&facts, &hw, engine);
        if !t.values.is_empty() {
            store_auto(app, &model, &t);
        }
    }
    app.log(bflink_i18n::trs(format!(
        "Автоподбор для {}: параметры сохранены как набор «Автоподбор» (вкладка «Запуск»).",
        file_name(&model)
    )));
    app.save();
}

/// Подбор для выбранной модели и движка с вкладки. `apply = false` — только показать.
fn tune_current(app: &mut App, apply: bool) {
    let model = app.cfg.launch.model.clone();
    let Some(facts) = app
        .models
        .rows
        .iter()
        .find(|r| r.path.to_string_lossy() == model)
        .and_then(|r| r.facts.clone())
    else {
        return;
    };
    let t = tune::tune(&facts, &hardware(app), &app.cfg.launch.engine);
    if apply && !t.values.is_empty() {
        let (l, pc) = (&mut app.cfg.launch, &mut app.cfg.pc);
        t.apply(l, pc);
        store_auto(app, &model, &t);
        app.log(bflink_i18n::trs(format!("Автоподбор для {} применён.", file_name(&model))));
        app.save();
    }
    app.launch.last_tuning = Some((model, t));
}

fn apply_preset(app: &mut App, p: &Preset) {
    let models = local_models(app);
    if let Some(m) = presets::target(p, &models) {
        // модель семейства уже выбрана — не меняем её на другую того же семейства
        let current_fits = !p.family.is_empty()
            && models
                .iter()
                .find(|x| x.path == app.cfg.launch.model)
                .is_some_and(|x| x.family == Some(p.family.as_str()) && x.runs_on(&p.engine));
        if !current_fits {
            app.cfg.launch.model = m.path.clone();
        }
    }
    // набор llama.cpp, применённый к ik_llama.cpp, движок не меняет: ключи у них общие
    if !(app.cfg.launch.engine == IK && p.engine == LLAMA) {
        app.cfg.launch.engine = p.engine.clone();
    }
    let (l, pc) = (&mut app.cfg.launch, &mut app.cfg.pc);
    params::apply(l, pc, &p.values);
    app.log(bflink_i18n::trs(format!("Применён набор «{}».", p.name)));
    app.save();
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

// ---------------------------------------------------------------- модель и движок

fn engine_card(app: &mut App, ui: &mut Ui) -> bool {
    let mut changed = false;
    let models = local_models(app);
    card(ui, |ui| {
        section(ui, bflink_i18n::tr("Модель и движок"));
        egui::Grid::new("engine-pick")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(320.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Движок"));
                    help(
                        ui,
                        bflink_i18n::tr("Движок"),
                        bflink_i18n::tr("Программа, которая считает модель. llama.cpp — проверенный движок: \
                         понимает почти любые модели GGUF и раскладывает модель по нескольким \
                         машинам. ik_llama.cpp — его форк с быстрыми квантами и MoE на \
                         процессоре. RustingStrata и QuestWend — для свежих Qwen3/3.5, \
                         ExLlamaV3 — для моделей EXL3 на видеокарте NVIDIA. bfmoe — наш \
                         собственный движок. Ollama и LM Studio запускаются своими программами."),
                    );
                });
                let found: Vec<bool> = runtimes::ALL
                    .iter()
                    .map(|r| app.engine_found(r.id))
                    .collect();
                let l = &mut app.cfg.launch;
                let list: Vec<(&str, &str, bool)> =
                    [(LLAMA, "llama.cpp", true), (BFMOE, bflink_i18n::tr("bfmoe (свой)"), true)]
                        .into_iter()
                        .chain(
                            runtimes::ALL
                                .iter()
                                .zip(found)
                                .map(|(r, f)| (r.id, r.title, f)),
                        )
                        .collect();
                let shown = list
                    .iter()
                    .find(|(id, _, _)| *id == l.engine)
                    .map_or(l.engine.clone(), |(_, t, _)| t.to_string());
                egui::ComboBox::from_id_salt("engine-pick")
                    .width(440.0)
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for (value, label, ok) in &list {
                            let text = if *ok {
                                RichText::new(*label).color(theme::TEXT)
                            } else {
                                RichText::new(bflink_i18n::trs(format!("{label} — не найден"))).color(theme::TEXT3)
                            };
                            let mut r = ui.selectable_label(l.engine == *value, text);
                            if !ok {
                                r = r.on_hover_text(
                                    bflink_i18n::tr("Программа движка не найдена — укажите её на вкладке «Движки»."),
                                );
                            }
                            if r.clicked() {
                                l.engine = value.to_string();
                                changed = true;
                            }
                        }
                    });
                ui.end_row();

                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Модель"));
                    help(
                        ui,
                        bflink_i18n::tr("Модель"),
                        bflink_i18n::tr("Файл нейросети в формате GGUF. В списке — модели из папок вкладки \
                         «Модели». Серым помечены модели, которые выбранный движок не откроет. \
                         Скачать новые можно на вкладке «Модели» с Hugging Face: после загрузки \
                         параметры для них подберутся автоматически."),
                    );
                });
                let engine = app.cfg.launch.engine.clone();
                if engine == EXL3 {
                    muted(
                        ui,
                        bflink_i18n::tr("у ExLlamaV3 модель — папка EXL3, её путь ниже в «Основном»"),
                    );
                    ui.end_row();
                    return;
                }
                if engine == strata::ENGINE {
                    changed |= strata_pick(app, ui);
                    ui.end_row();
                    return;
                }
                let current = &mut app.cfg.launch.model;
                let shown = if current.is_empty() {
                    bflink_i18n::tr("не выбрана").to_string()
                } else {
                    file_name(current)
                };
                egui::ComboBox::from_id_salt("model-pick")
                    .width(440.0)
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for m in &models {
                            let ok = m.runs_on(&engine);
                            let text = RichText::new(file_name(&m.path)).color(if ok {
                                theme::TEXT
                            } else {
                                theme::TEXT3
                            });
                            let mut r = ui.selectable_label(*current == m.path, text);
                            if !ok {
                                r = r.on_hover_text(bflink_i18n::tr("Этот движок модель не откроет."));
                            }
                            if r.clicked() {
                                *current = m.path.clone();
                                changed = true;
                            }
                        }
                    });
                ui.end_row();
            });
        if app.cfg.launch.engine == BFMOE {
            muted(
                ui,
                bflink_i18n::tr("bfmoe — наш собственный движок: только этот ПК (видеокарта NVIDIA или \
                 процессор), модели Qwen и gpt-oss. В режиме «авто» при нехватке видеопамяти \
                 считает процессор."),
            );
        } else if let Some(r) = runtimes::get(&app.cfg.launch.engine) {
            muted(ui, bflink_i18n::tr(r.about));
        }
    });
    changed
}

/// Список моделей Strata вместо файлов GGUF.
fn strata_pick(app: &mut App, ui: &mut Ui) -> bool {
    let current = params::get(&app.cfg.launch, &app.cfg.pc, "strata_pack").as_text();
    let packs = &app.models.strata;
    let ram = app.poll.pc.ram.total_gb;
    let mut picked = None;
    let shown = packs.iter().find(|p| p.id == current).map_or_else(
        || {
            if current.is_empty() {
                bflink_i18n::tr("не выбрана").to_string()
            } else {
                current.clone()
            }
        },
        |p| p.name.clone(),
    );
    egui::ComboBox::from_id_salt("strata-pick")
        .width(440.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            if packs.is_empty() {
                muted(ui, bflink_i18n::tr("моделей Strata не найдено"));
            }
            for p in packs {
                let slow = p.slow_for_agent(ram);
                let mut text = format!("{}   {}", p.name, gb(p.size_bytes));
                if slow {
                    text.push_str(&format!("   {}", bflink_i18n::tr("медленная для агента")));
                }
                let color = if p.missing.is_empty() && !slow { theme::TEXT } else { theme::TEXT3 };
                let mut r = ui.selectable_label(p.id == current, RichText::new(text).color(color));
                if !p.missing.is_empty() {
                    r = r.on_hover_text(bflink_i18n::tr("не хватает файлов"));
                }
                if r.clicked() {
                    picked = Some(p.id.clone());
                }
            }
        });
    let changed = picked.is_some();
    if let Some(id) = picked {
        crate::views::models::pick_strata(app, id);
    }
    changed
}

// ---------------------------------------------------------------- наборы

fn presets_card(app: &mut App, ui: &mut Ui) {
    let engine = app.cfg.launch.engine.clone();
    let models = local_models(app);
    let mut all: Vec<(Preset, bool)> = presets::builtin()
        .into_iter()
        .map(|p| (p, true))
        .chain(app.cfg.presets.iter().cloned().map(|p| (p, false)))
        .filter(|(p, _)| presets::available(p, &engine, &models))
        .collect();
    // сначала наборы выбранной модели, общие — в конце
    let current = app.cfg.launch.model.clone();
    all.sort_by_key(|(p, _)| {
        let mine = presets::target(p, &models).is_some_and(|m| m.path == current);
        (!mine, p.family.is_empty() && p.model.is_empty())
    });
    let mut apply = None;
    let mut remove = None;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, bflink_i18n::tr("Готовые наборы"));
            help(
                ui,
                bflink_i18n::tr("Готовые наборы"),
                bflink_i18n::tr("Набор — сразу несколько настроенных параметров под задачу или модель. Показаны \
                 только наборы выбранного движка и только для моделей, которые есть на этом ПК \
                 и открываются этим движком. «Применить» меняет лишь параметры набора (и при \
                 необходимости выбирает его модель), остальное остаётся как было. Потом любой \
                 параметр можно поправить вручную и сохранить как свой набор."),
            );
        });
        if all.is_empty() {
            muted(ui, bflink_i18n::tr("Для этого движка и моделей на диске наборов нет."));
        }
        egui::Grid::new("presets")
            .num_columns(4)
            .striped(true)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                for (i, (p, builtin)) in all.iter().enumerate() {
                    cell(ui, 430.0, |ui| {
                        let mut text = RichText::new(&p.name);
                        if p.auto {
                            text = text.color(theme::ACCENT);
                        }
                        ui.add(egui::Label::new(text).truncate());
                    });
                    let kind = match (builtin, p.auto) {
                        (true, _) => bflink_i18n::tr("встроенный"),
                        (false, true) => bflink_i18n::tr("автоподбор"),
                        (false, false) => bflink_i18n::tr("свой"),
                    };
                    ui.horizontal(|ui| {
                        help(ui, &p.name, &preset_text(p, &models));
                        muted(ui, kind);
                    });
                    if ui.button(bflink_i18n::tr("Применить")).clicked() {
                        apply = Some(p.clone());
                    }
                    if !builtin && ui.small_button(bflink_i18n::tr("Удалить")).clicked() {
                        remove = Some(i);
                    } else if *builtin {
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut app.launch.preset_name)
                    .hint_text(bflink_i18n::tr("имя своего набора"))
                    .desired_width(220.0),
            );
            ui.checkbox(&mut app.launch.preset_for_model, bflink_i18n::tr("только для этой модели"));
            let name = app.launch.preset_name.trim().to_string();
            if ui
                .add_enabled(!name.is_empty(), egui::Button::new(bflink_i18n::tr("Сохранить текущие")))
                .clicked()
            {
                save_own(app, &name, &engine);
            }
            help(
                ui,
                bflink_i18n::tr("Свой набор"),
                bflink_i18n::tr("Запоминает текущие значения всех параметров выбранного движка под вашим \
                 именем, чтобы вернуть их одной кнопкой. С галочкой «только для этой модели» \
                 набор показан, пока модель есть на диске, и при применении выбирает её. Набор \
                 с тем же именем заменяется."),
            );
        });
    });
    if let Some(p) = apply {
        apply_preset(app, &p);
    }
    if let Some(i) = remove {
        let p = &all[i].0;
        app.cfg
            .presets
            .retain(|x| !(x.name == p.name && x.engine == p.engine && x.model == p.model));
        app.save();
    }
}

fn save_own(app: &mut App, name: &str, engine: &str) {
    let model = if app.launch.preset_for_model {
        app.cfg.launch.model.clone()
    } else {
        String::new()
    };
    app.cfg
        .presets
        .retain(|p| p.auto || p.name != name || p.engine != engine);
    app.cfg.presets.push(Preset {
        name: name.into(),
        engine: engine.into(),
        model,
        family: String::new(),
        values: params::snapshot(&app.cfg.launch, &app.cfg.pc, engine),
        note: bflink_i18n::tr("Свой набор: значения параметров на момент сохранения.").into(),
        auto: false,
    });
    app.launch.preset_name.clear();
    app.log(bflink_i18n::trs(format!("Набор «{name}» сохранён.")));
    app.save();
}

/// Текст окна «?» набора: пояснение, модель и значения.
fn preset_text(p: &Preset, models: &[LocalModel]) -> String {
    let mut out = p.note.clone();
    if let Some(m) = presets::target(p, models) {
        out.push_str(&bflink_i18n::trs(format!("\n\nМодель: {}", file_name(&m.path))));
    }
    let values: Vec<String> = p
        .values
        .iter()
        .filter_map(|(id, v)| {
            let param = params::find(id)?;
            let val = Val::from_json(v, param.kind)?;
            Some(format!("• {}: {}", bflink_i18n::tr(param.label), shown(param, &val)))
        })
        .collect();
    if !values.is_empty() {
        out.push_str(bflink_i18n::tr("\n\nЧто меняет:\n"));
        out.push_str(&values.join("\n"));
    }
    out
}

/// Значение для человека: у списков — подпись, у флажков — да/нет.
fn shown(p: &Param, v: &Val) -> String {
    match p.kind {
        Kind::Bool => if v.as_bool() { bflink_i18n::tr("да") } else { bflink_i18n::tr("нет") }.into(),
        Kind::Choice(list) => {
            let t = v.as_text();
            list.iter()
                .find(|(value, _)| *value == t)
                .map_or(t, |(_, label)| bflink_i18n::tr(label).to_string())
        }
        Kind::Text(_) if v.as_text().is_empty() => bflink_i18n::tr("не задано").into(),
        _ => v.as_text(),
    }
}

// ---------------------------------------------------------------- автоподбор

fn tune_card(app: &mut App, ui: &mut Ui) {
    let model = app.cfg.launch.model.clone();
    let has_facts = app
        .models
        .rows
        .iter()
        .any(|r| r.path.to_string_lossy() == model && r.facts.is_some());
    let mut run = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, bflink_i18n::tr("Автоподбор"));
            help(
                ui,
                bflink_i18n::tr("Подобрать автоматически"),
                bflink_i18n::tr("Программа читает из файла модели её размер, число слоёв и экспертов MoE, \
                 размер кэша на один токен, смотрит, сколько сейчас свободно видеопамяти, \
                 оперативной памяти и ядер процессора, и вычисляет контекст, сколько слоёв или \
                 экспертов положить на видеокарту, потоки, сжатие кэша и рекомендуемую \
                 температуру. Результат сразу применяется и запоминается как набор \
                 «Автоподбор» этой модели; для только что скачанных моделей подбор делается \
                 сам. Если видеопамять занята игрой или другой моделью, закройте их и \
                 подберите заново."),
            );
            if primary(ui, has_facts, bflink_i18n::tr("Подобрать автоматически")).clicked() {
                run = true;
            }
        });
        if !has_facts {
            muted(ui, bflink_i18n::tr("Выберите модель, заголовок которой читается."));
        }
        let hw = hardware(app);
        muted(
            ui,
            bflink_i18n::trs(format!(
                "Этот ПК: видеокарта {} (свободно {}), ОЗУ {:.0} ГБ, ядер {} / потоков {}.",
                if hw.vram_total_mb == 0 {
                    bflink_i18n::tr("не найдена").to_string()
                } else {
                    bflink_i18n::trs(format!("{:.1} ГБ", hw.vram_total_mb as f64 / 1024.0))
                },
                hw.vram_free_mb.map_or("?".to_string(), |mb| bflink_i18n::trs(format!(
                    "{:.1} ГБ",
                    mb as f64 / 1024.0
                ))),
                hw.ram_total_gb,
                hw.cores(),
                hw.cpu_threads
            )),
        );
        if let Some((m, t)) = &app.launch.last_tuning {
            if *m == model && t.engine == app.cfg.launch.engine {
                for r in &t.reasons {
                    ui.add(egui::Label::new(format!("• {r}")).wrap());
                }
                if let Some(h) = &t.hint {
                    ui.colored_label(theme::SIGNAL, h);
                }
            }
        }
    });
    if run {
        tune_current(app, true);
    }
}

// ---------------------------------------------------------------- параметры

/// Элемент управления для значения. `true` — изменено.
fn control(ui: &mut Ui, p: &Param, v: &mut Val) -> bool {
    match (p.kind, v) {
        (Kind::Bool, Val::Bool(b)) => ui.checkbox(b, "").changed(),
        (Kind::Int { min, max }, Val::Int(i)) => {
            let speed = ((max - min) as f64 / 4000.0).clamp(0.05, 256.0);
            ui.add(egui::DragValue::new(i).range(min..=max).speed(speed))
                .changed()
        }
        (Kind::Float { min, max, step }, Val::Float(f)) => ui
            .add(
                egui::DragValue::new(f)
                    .range(min..=max)
                    .speed(step)
                    .max_decimals(2),
            )
            .changed(),
        (Kind::Choice(list), Val::Text(t)) if list.len() <= 4 => {
            let mut changed = false;
            for (value, label) in list {
                if ui.selectable_label(t == value, bflink_i18n::tr(label)).clicked() {
                    *t = value.to_string();
                    changed = true;
                }
            }
            changed
        }
        (Kind::Choice(list), Val::Text(t)) => {
            let mut changed = false;
            let label = list
                .iter()
                .find(|(value, _)| value == t)
                .map_or(t.clone(), |(_, l)| bflink_i18n::tr(l).to_string());
            egui::ComboBox::from_id_salt(p.id)
                .selected_text(label)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for (value, l) in list {
                        if ui.selectable_label(t == value, bflink_i18n::tr(l)).clicked() {
                            *t = value.to_string();
                            changed = true;
                        }
                    }
                });
            changed
        }
        (Kind::Text(hint), Val::Text(t)) => ui
            .add(
                egui::TextEdit::singleline(t)
                    .hint_text(bflink_i18n::tr(hint))
                    .desired_width(320.0),
            )
            .changed(),
        _ => false,
    }
}

/// Строка параметра: подпись с «?», элемент, пометки. `true` — значение изменено.
fn param_row(app: &mut App, ui: &mut Ui, p: &Param) -> bool {
    let engine = app.cfg.launch.engine.clone();
    let ok = !runtimes::llama_like(&engine) || supported(p, app.llama_flags.as_ref());
    ui.horizontal(|ui| {
        // подпись стоит на одной линии со своим полем
        ui.set_min_height(30.0);
        ui.label(RichText::new(bflink_i18n::tr(p.label)).color(if ok { theme::TEXT } else { theme::TEXT3 }));
        help(ui, bflink_i18n::tr(p.label), bflink_i18n::tr(p.help));
    });
    let mut v = params::get(&app.cfg.launch, &app.cfg.pc, p.id);
    let default = p.default.val();
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(ok, |ui| {
            ui.horizontal(|ui| changed = control(ui, p, &mut v));
        });
        if ok
            && v != default
            && ui
                .small_button(bflink_i18n::tr("сброс"))
                .on_hover_text(bflink_i18n::trs(format!("Вернуть по умолчанию: {}", shown(p, &default))))
                .clicked()
        {
            v = default.clone();
            changed = true;
        }
        if !ok {
            ui.colored_label(theme::WARN, bflink_i18n::tr("нет в этой сборке llama.cpp"))
                .on_hover_text(bflink_i18n::trs(format!(
                    "Найденный llama-server не знает ключ {}.",
                    p.emit.flag().unwrap_or("")
                )));
        }
        if p.id == "ctx" && engine == BFMOE && app.cfg.launch.bfmoe_device != "cpu" {
            muted(
                ui,
                bflink_i18n::trs(format!("на видеокарте не больше {}", bfmoe::GPU_CTX_LIMIT)),
            );
        }
    });
    ui.end_row();
    if changed {
        let (l, pc) = (&mut app.cfg.launch, &mut app.cfg.pc);
        params::set(l, pc, p.id, v);
    }
    changed
}

fn group_grid(app: &mut App, ui: &mut Ui, group: Group, list: &[&'static Param]) -> bool {
    let mut changed = false;
    egui::Grid::new(("params", group.title()))
        .num_columns(2)
        .spacing([16.0, 8.0])
        .min_col_width(320.0)
        .show(ui, |ui| {
            for p in list {
                changed |= param_row(app, ui, p);
            }
        });
    changed
}

fn params_card(app: &mut App, ui: &mut Ui) -> bool {
    let engine = app.cfg.launch.engine.clone();
    let mut changed = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            let name = match engine.as_str() {
                BFMOE => "bfmoe",
                LLAMA => "llama.cpp",
                other => runtimes::get(other).map_or(other, |r| r.title),
            };
            section(ui, &bflink_i18n::trs(format!("Параметры {name}")));
            help(
                ui,
                bflink_i18n::tr("Параметры"),
                bflink_i18n::tr("Все настройки выбранного движка по группам, у каждой — «?» с объяснением. \
                 «Основное» и «Память и видеокарта» нужны чаще всего; остальные группы \
                 свёрнуты — откройте их для тонкой настройки. Кнопка «сброс» возвращает значение по \
                 умолчанию. Параметры, которые сейчас не действуют (например, число слоёв в \
                 режиме «авто»), скрыты."),
            );
        });
        if runtimes::llama_like(&engine) && app.llama_flags.is_none() {
            muted(
                ui,
                bflink_i18n::tr("Сборка llama-server не проверена (файла нет или он ещё читается) — ключи не \
                 сверяются."),
            );
        }
        for group in Group::ALL {
            let list: Vec<&'static Param> = params::of_engine(&engine)
                .filter(|p| p.group == group)
                .filter(|p| params::relevant(p, &app.cfg.launch, &app.cfg.pc))
                .collect();
            let cluster = group == Group::Cluster && engine == BFMOE;
            if list.is_empty() && !cluster {
                continue;
            }
            ui.add_space(6.0);
            if group.advanced() {
                egui::CollapsingHeader::new(RichText::new(group.title()).strong())
                    .id_salt(("group", group.title(), engine.as_str()))
                    .default_open(false)
                    .open(app.launch.expand_all.then_some(true))
                    .show(ui, |ui| {
                        if list.is_empty() {
                            muted(
                                ui,
                                bflink_i18n::tr("Пока пусто: параметры работы bfmoe на нескольких машинах \
                                 появятся здесь, когда движок их получит."),
                            );
                        } else {
                            changed |= group_grid(app, ui, group, &list);
                        }
                    });
            } else {
                ui.label(RichText::new(group.title()).strong().color(theme::TEXT2));
                changed |= group_grid(app, ui, group, &list);
            }
        }
    });
    changed
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(
        ui,
        bflink_i18n::tr("Запуск"),
        bflink_i18n::tr("Модель, движок и все его настройки. У каждого параметра есть «?» с объяснением."),
    );
    let named = nodes(app);
    let list: Vec<RpcNode> = named.iter().map(|(_, n)| n.clone()).collect();

    crate::views::server::controls(app, ui);
    let shown_tuning = app.launch.last_tuning.as_ref().map(|(_, t)| t.engine);
    if app.launch.expand_all && shown_tuning != Some(app.cfg.launch.engine.as_str()) {
        tune_current(app, false); // снимок экрана: показать объяснение, ничего не меняя
    }
    let mut changed = engine_card(app, ui);
    presets_card(app, ui);
    // раскладку модели Strata подбирает сама, когда готовит её
    if app.cfg.launch.engine != strata::ENGINE {
        tune_card(app, ui);
    }
    changed |= params_card(app, ui);
    if changed {
        app.save_soon();
    }

    let l = &app.cfg.launch;
    let rpc = distributed(&l.engine);
    let own_split = params::get(l, &app.cfg.pc, "tensor_split").as_text();
    if rpc && l.use_rpc && l.mode == "manual" && !list.is_empty() && own_split.trim().is_empty() {
        card(ui, |ui| {
            section(ui, bflink_i18n::tr("Доли модели (-ts)"));
            let shares = tensor_split(l.split_pc_percent, &list);
            let names = std::iter::once(bflink_i18n::tr("Этот ПК")).chain(named.iter().map(|(n, _)| n.as_str()));
            for (name, share) in names.zip(shares) {
                ui.horizontal(|ui| {
                    cell(ui, 220.0, |ui| {
                        ui.add(egui::Label::new(name).truncate());
                    });
                    cell(ui, 44.0, |ui| {
                        ui.monospace(format!("{share}%"));
                    });
                    ui.add(
                        egui::ProgressBar::new(share as f32 / 100.0)
                            .desired_height(8.0)
                            .fill(theme::ACCENT),
                    );
                });
            }
            muted(
                ui,
                bflink_i18n::tr("Остаток после доли ПК делится пропорционально свободной видеопамяти машин."),
            );
        });
    }

    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, bflink_i18n::tr("Команда"));
            help(
                ui,
                bflink_i18n::tr("Команда"),
                bflink_i18n::tr("Так программа запустит движок с текущими настройками. Её можно скопировать и \
                 выполнить вручную в терминале. Параметры, равные умолчаниям самого движка, в \
                 команду не попадают — движок и так возьмёт эти значения."),
            );
        });
        let key = format!("{:?}", (l, &app.cfg.pc, &list, app.llama_flags.is_some()));
        let fresh = app
            .launch
            .command
            .as_ref()
            .is_some_and(|c| c.key == key && c.at.elapsed() < COMMAND_TTL);
        // проверка читает заголовок модели (десятки мс) — в фоне, а пока показываем прежнюю
        if !fresh && app.launch.pending.is_none() {
            app.launch.pending = Some(key.clone());
            let (l, pc, list) = (l.clone(), app.cfg.pc.clone(), list.clone());
            let flags = app.llama_flags.clone();
            app.tx.spawn(move |tx| {
                let errors = problems(&l, &pc);
                let notes = warnings(&l, &pc, flags.as_ref());
                let cmd = command(&l, &pc, &list, flags.as_ref());
                tx.send(Msg::Command(key, errors, notes, cmd_to_text(&cmd)));
            });
        }
        let Some(c) = &app.launch.command else {
            muted(ui, bflink_i18n::tr("Проверяю настройки…"));
            return;
        };
        for e in &c.errors {
            ui.colored_label(theme::WARN, e);
        }
        for n in &c.notes {
            ui.colored_label(theme::TEXT2, n);
        }
        code(ui, &c.text);
        if l.engine == strata::ENGINE {
            muted(
                ui,
                bflink_i18n::tr("Link добавит к ней случайный ключ доступа и свои служебные файлы. Для ручного запуска \
                 откройте терминал в папке control внутри Strata."),
            );
        }
        if ui.button(bflink_i18n::tr("Копировать")).clicked() {
            ui.ctx().copy_text(c.text.clone());
        }
    });
    crate::views::server::log_card(ui, &app.cfg.launch.engine);
}
