//! Модели на диске и скачивание с Hugging Face.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bflink_core::paths;
use bflink_core::strata::Pack;
use bflink_engines::exl3::Exl3Model;
use bflink_engines::llama::{estimate_fit, Memory, Verdict, UNSUPPORTED_ARCH};
use bflink_engines::params::{self, Val};
use bflink_engines::runtimes::EXL3;
use bflink_engines::strata;
use bflink_hf::{secrets, split_parts, HfClient, HfFile, HfModel, Progress};
use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, cell, gb, muted, primary, section, title};
use crate::worker::{MachineState, ModelRow, Msg};

#[derive(Default)]
pub struct State {
    pub rows: Vec<ModelRow>,
    /// Папки моделей EXL3 (для ExLlamaV3).
    pub exl3: Vec<Exl3Model>,
    /// Модели, подготовленные в Strata.
    pub strata: Vec<Pack>,
    scanning: bool,
    query: String,
    hf_models: Vec<HfModel>,
    hf_busy: bool,
    hf_note: String,
    repo: String,
    files: Vec<HfFile>,
    token_input: String,
    target_dir: String,
    pub progress: Option<(String, Progress)>,
    cancel: Option<Arc<AtomicBool>>,
    /// Скачанный файл: после пересканирования для него запускается автоподбор.
    tune_after: Option<PathBuf>,
}

pub fn rescan(app: &mut App) {
    let dirs = app.cfg.pc.model_dirs.clone();
    app.models.scanning = true;
    rescan_strata(app);
    app.tx.spawn(move |tx| {
        let mut rows: Vec<ModelRow> = bflink_gguf::scan_models(&dirs)
            .into_iter()
            .map(|m| ModelRow {
                info: bflink_gguf::read_file(&m.path).ok(),
                facts: bflink_engines::tune::facts_from_file(&m.path, m.size_bytes).ok(),
                size_bytes: m.size_bytes,
                path: m.path,
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.size_bytes));
        tx.send(Msg::Exl3(bflink_engines::exl3::scan(&dirs)));
        tx.send(Msg::Models(rows));
    });
}

/// Список Strata читается отдельно: его обновляют и после смены её папки на вкладке «Движки».
pub fn rescan_strata(app: &mut App) {
    let pc = app.cfg.pc.clone();
    app.tx.spawn(move |tx| tx.send(Msg::Strata(strata::places(&pc).packs())));
}

pub fn on_models(app: &mut App, rows: Vec<ModelRow>) {
    app.log(bflink_i18n::trs(format!("Найдено моделей: {}", rows.len())));
    app.models.rows = rows;
    app.models.scanning = false;
    if let Some(done) = app.models.tune_after.take() {
        let base = split_base(&done);
        let found = app
            .models
            .rows
            .iter()
            .find(|r| r.path.parent() == done.parent() && split_base(&r.path) == base)
            .map(|r| r.path.clone());
        match found {
            Some(path) => crate::views::launch::tune_downloaded(app, &path),
            None => app.log(bflink_i18n::tr("Автоподбор: скачанная модель не найдена в папках моделей.")),
        }
    }
}

/// Имя файла без номера части: `m-00002-of-00003.gguf` → `m`.
fn split_base(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    name.strip_suffix(".gguf")
        .and_then(|stem| stem.rsplit_once("-of-"))
        .filter(|(_, total)| digits(total))
        .and_then(|(head, _)| head.rsplit_once('-'))
        .filter(|(_, part)| digits(part))
        .map_or_else(|| name.clone(), |(head, _)| head.to_string())
}

pub fn on_hf_models(app: &mut App, result: Result<Vec<HfModel>, String>) {
    app.models.hf_busy = false;
    match result {
        Ok(m) => {
            app.models.hf_note = if m.is_empty() {
                bflink_i18n::tr("Ничего не найдено.").into()
            } else {
                String::new()
            };
            app.models.hf_models = m;
        }
        Err(e) => app.models.hf_note = e,
    }
}

pub fn on_hf_files(app: &mut App, repo: String, result: Result<Vec<HfFile>, String>) {
    app.models.hf_busy = false;
    match result {
        Ok(files) => {
            app.models.repo = repo;
            app.models.files = files;
            app.models.hf_note.clear();
        }
        Err(e) => app.models.hf_note = e,
    }
}

pub fn on_hf_done(app: &mut App, result: Result<PathBuf, String>) {
    app.models.progress = None;
    app.models.cancel = None;
    match result {
        Ok(p) => {
            app.log(bflink_i18n::trs(format!("Модель скачана: {}", p.display())));
            app.models.tune_after = Some(p);
            rescan(app);
        }
        Err(e) => {
            app.log(bflink_i18n::trs(format!("Загрузка: {e}")));
            app.models.hf_note = e;
        }
    }
}

fn client() -> HfClient {
    HfClient::new(secrets::load_token(&paths::secrets_path()))
}

/// Память этого ПК и машин, участвующих в схеме.
pub fn memory(app: &App) -> (Memory, Vec<Memory>) {
    let of = |s: &bflink_core::Snapshot| Memory {
        vram_gb: s.gpus.first().and_then(|g| g.mem_total_mb).unwrap_or(0.0) / 1024.0,
        ram_gb: s.ram.total_gb,
    };
    let others = app
        .cfg
        .machines
        .iter()
        .filter(|m| m.enabled)
        .filter_map(|m| match app.machine_state(&m.id) {
            Some(MachineState::Online(s, _)) => Some(of(&s.system)),
            _ => None,
        })
        .collect();
    (of(&app.poll.pc), others)
}

fn verdict(ui: &mut Ui, app: &App, bytes: u64) {
    if app.poll.pc.ram.total_gb == 0.0 {
        return;
    }
    let (pc, others) = memory(app);
    let (text, color) = match estimate_fit(bytes as f64 / (1u64 << 30) as f64, pc, &others) {
        Verdict::Fits => (bflink_i18n::tr("в видеопамять"), theme::OK),
        Verdict::Partly => (bflink_i18n::tr("частично на CPU"), theme::SIGNAL),
        Verdict::MostlyRam => (bflink_i18n::tr("в основном на CPU"), theme::WARN),
        Verdict::Disk => (bflink_i18n::tr("не помещается"), theme::ERR),
    };
    ui.colored_label(color, text).on_hover_text(
        bflink_i18n::tr("Грубая оценка по этому ПК и включённым машинам на связи, без кэша контекста."),
    );
}

fn local(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        section(ui, bflink_i18n::tr("На этом ПК"));
        if ui
            .add_enabled(!app.models.scanning, egui::Button::new(bflink_i18n::tr("Обновить")))
            .clicked()
        {
            rescan(app);
        }
        if app.models.scanning {
            crate::widgets::working(ui);
        }
    });
    muted(ui, app.cfg.pc.model_dirs.join("  ·  "));
    let mut picked = None;
    egui::Grid::new("local-models")
        .num_columns(6)
        .striped(true)
        .show(ui, |ui| {
            for h in [
                bflink_i18n::tr("Файл"),
                bflink_i18n::tr("Размер"),
                bflink_i18n::tr("Архитектура"),
                bflink_i18n::tr("Слои · эксперты"),
                bflink_i18n::tr("Поместится"),
                "",
            ] {
                muted(ui, h);
            }
            ui.end_row();
            for r in &app.models.rows {
                let name = r
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                cell(ui, 320.0, |ui| {
                    ui.add(egui::Label::new(&name).truncate())
                        .on_hover_text(r.path.display().to_string());
                });
                ui.label(RichText::new(gb(r.size_bytes)).monospace());
                match &r.info {
                    Some(i) => {
                        if UNSUPPORTED_ARCH.contains(&i.arch()) {
                            ui.colored_label(theme::ERR, i.arch())
                                .on_hover_text(bflink_i18n::tr("Эта сборка llama.cpp такую модель не загрузит."));
                        } else {
                            ui.label(format!("{} {}", i.arch(), i.quant()));
                        }
                        ui.label(if i.is_moe() {
                            format!("{} · MoE {}/{}", i.layers(), i.experts_used(), i.experts())
                        } else {
                            format!("{}", i.layers())
                        });
                    }
                    None => {
                        ui.colored_label(theme::WARN, bflink_i18n::tr("не читается"));
                        ui.label("");
                    }
                }
                verdict(ui, app, r.size_bytes);
                if app.cfg.launch.model == r.path.to_string_lossy() {
                    ui.colored_label(theme::ACCENT, bflink_i18n::tr("выбрана"));
                } else if ui.button(bflink_i18n::tr("Выбрать")).clicked() {
                    picked = Some(r.path.to_string_lossy().into_owned());
                }
                ui.end_row();
            }
        });
    if let Some(path) = picked {
        app.cfg.launch.model = path;
        app.save();
    }
}

fn target_dir(app: &App) -> String {
    app.cfg
        .pc
        .model_dirs
        .iter()
        .find(|d| std::path::Path::new(d).is_dir())
        .or_else(|| app.cfg.pc.model_dirs.first())
        .cloned()
        .unwrap_or_default()
}

fn download(app: &mut App, parts: Vec<HfFile>) {
    let repo = app.models.repo.clone();
    let dir = PathBuf::from(&app.models.target_dir);
    let cancel = Arc::new(AtomicBool::new(false));
    app.models.cancel = Some(cancel.clone());
    let name = parts.first().map(|f| f.path.clone()).unwrap_or_default();
    app.models.progress = Some((name, Progress { done: 0, total: 1 }));
    app.log(bflink_i18n::trs(format!("Загрузка из {repo} в {}", dir.display())));
    app.tx.spawn(move |tx| {
        let hf = client();
        let mut last = Err(bflink_i18n::tr("нет файлов").to_string());
        for file in &parts {
            let mut shown = Instant::now();
            let result = hf.download(&repo, file, &dir, &cancel, |p| {
                if shown.elapsed() >= Duration::from_millis(200) {
                    shown = Instant::now();
                    tx.send(Msg::HfProgress(file.path.clone(), p));
                }
            });
            last = result.map_err(|e| e.to_string());
            if last.is_err() {
                break;
            }
        }
        tx.send(Msg::HfDone(last));
    });
}

fn hub(app: &mut App, ui: &mut Ui) {
    section(ui, "Hugging Face");
    if app.models.target_dir.is_empty() {
        app.models.target_dir = target_dir(app);
    }
    ui.horizontal(|ui| {
        let edit = ui.add(
            egui::TextEdit::singleline(&mut app.models.query)
                .hint_text(bflink_i18n::tr("например, qwen3 8b"))
                .desired_width(300.0),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ready = !app.models.hf_busy && !app.models.query.trim().is_empty();
        if (primary(ui, ready, bflink_i18n::tr("Найти")).clicked() || enter) && ready {
            app.models.hf_busy = true;
            app.models.files.clear();
            app.models.repo.clear();
            let query = app.models.query.trim().to_string();
            app.tx.spawn(move |tx| {
                tx.send(Msg::HfModels(
                    client().search(&query, 20).map_err(|e| e.to_string()),
                ))
            });
        }
        if app.models.hf_busy {
            crate::widgets::working(ui);
        }
    });
    ui.horizontal(|ui| {
        ui.label(bflink_i18n::tr("Скачивать в"));
        ui.add(egui::TextEdit::singleline(&mut app.models.target_dir).desired_width(300.0));
        if let Some(free) = bflink_sys::disk_free_gb(std::path::Path::new(&app.models.target_dir)) {
            muted(ui, bflink_i18n::trs(format!("свободно {free:.0} ГБ")));
        }
    });
    ui.collapsing(
        bflink_i18n::tr("Токен Hugging Face (только для закрытых моделей)"),
        |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut app.models.token_input)
                        .password(true)
                        .hint_text("hf_…"),
                );
                if ui.button(bflink_i18n::tr("Сохранить")).clicked() {
                    let saved =
                        secrets::save_token(&paths::secrets_path(), &app.models.token_input);
                    app.models.token_input.clear();
                    app.log(match saved {
                        Ok(()) => bflink_i18n::tr("Токен Hugging Face записан в secrets.json.").into(),
                        Err(e) => bflink_i18n::trs(format!("Токен не сохранён: {e}")),
                    });
                }
            });
            muted(ui, bflink_i18n::tr("Пустое поле и «Сохранить» — удалить токен."));
        },
    );

    if let Some((name, p)) = app.models.progress.clone() {
        ui.label(bflink_i18n::trs(format!("{name}: {} из {}", gb(p.done), gb(p.total))));
        ui.add(
            egui::ProgressBar::new((p.done as f64 / p.total.max(1) as f64) as f32)
                .fill(theme::ACCENT),
        );
        if ui.button(bflink_i18n::tr("Отменить")).clicked() {
            if let Some(c) = &app.models.cancel {
                c.store(true, Ordering::Relaxed);
            }
        }
    }
    if !app.models.hf_note.is_empty() {
        ui.colored_label(theme::WARN, &app.models.hf_note);
    }

    if app.models.repo.is_empty() {
        let mut open = None;
        for m in &app.models.hf_models {
            ui.horizontal(|ui| {
                if ui.button(bflink_i18n::tr("Файлы")).clicked() {
                    open = Some(m.id.clone());
                }
                ui.label(&m.id);
                muted(ui, bflink_i18n::trs(format!("скачиваний {}  ♥ {}", m.downloads, m.likes)));
            });
        }
        if let Some(repo) = open {
            app.models.hf_busy = true;
            app.tx.spawn(move |tx| {
                let files = client().files(&repo).map_err(|e| e.to_string());
                tx.send(Msg::HfFiles(repo, files));
            });
        }
        return;
    }

    ui.horizontal(|ui| {
        if ui.button(bflink_i18n::tr("← К списку")).clicked() {
            app.models.repo.clear();
            app.models.files.clear();
        }
        ui.label(RichText::new(&app.models.repo).strong());
    });
    let mut wanted = None;
    for f in &app.models.files {
        let parts = split_parts(&app.models.files, &f.path);
        // многочастную модель показываем одной строкой — по первой части
        if parts.first().is_some_and(|p| p.path != f.path) {
            continue;
        }
        let size: u64 = parts.iter().map(|p| p.size).sum();
        ui.horizontal(|ui| {
            let idle = app.models.progress.is_none();
            if ui.add_enabled(idle, egui::Button::new(bflink_i18n::tr("Скачать"))).clicked() {
                wanted = Some(parts.iter().map(|&p| p.clone()).collect::<Vec<_>>());
            }
            ui.label(RichText::new(gb(size)).monospace());
            verdict(ui, app, size);
            ui.label(&f.path);
            if parts.len() > 1 {
                muted(ui, bflink_i18n::trs(format!("{} части", parts.len())));
            }
        });
    }
    if let Some(parts) = wanted {
        download(app, parts);
    }
}

/// Папки EXL3 для ExLlamaV3: выбор записывается в параметр «Папка модели EXL3».
fn exl3(app: &mut App, ui: &mut Ui) {
    section(ui, bflink_i18n::tr("Модели EXL3 (ExLlamaV3)"));
    if app.models.exl3.is_empty() {
        muted(
            ui,
            bflink_i18n::tr("В папках моделей нет моделей EXL3. Это папка с config.json и файлами .safetensors, \
             квантованная в EXL3; такие модели есть на Hugging Face (в названии обычно exl3)."),
        );
        return;
    }
    let current = params::get(&app.cfg.launch, &app.cfg.pc, "exl3_dir").as_text();
    let mut picked = None;
    egui::Grid::new("exl3-models")
        .num_columns(4)
        .striped(true)
        .show(ui, |ui| {
            for h in [bflink_i18n::tr("Папка"), bflink_i18n::tr("Размер"), bflink_i18n::tr("Архитектура"), ""] {
                muted(ui, h);
            }
            ui.end_row();
            for m in &app.models.exl3 {
                cell(ui, 320.0, |ui| {
                    ui.add(egui::Label::new(m.name()).truncate())
                        .on_hover_text(m.dir.display().to_string());
                });
                ui.label(RichText::new(gb(m.size_bytes)).monospace());
                let bits = m
                    .bits
                    .map(|b| bflink_i18n::trs(format!(" {} бит", params::fmt_float(b))))
                    .unwrap_or_default();
                ui.label(format!("{}{bits}", m.arch));
                let path = m.dir.to_string_lossy().into_owned();
                if current.trim() == path {
                    ui.colored_label(theme::ACCENT, bflink_i18n::tr("выбрана"));
                } else if ui.button(bflink_i18n::tr("Выбрать")).clicked() {
                    picked = Some(path);
                }
                ui.end_row();
            }
        });
    if let Some(path) = picked {
        params::set(
            &mut app.cfg.launch,
            &mut app.cfg.pc,
            "exl3_dir",
            Val::Text(path),
        );
        app.save();
    }
}

/// Модели Strata: выбор записывается в параметр «Модель Strata».
fn strata_packs(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        section(ui, bflink_i18n::tr("Модели Strata"));
        if ui.button(bflink_i18n::tr("Обновить")).clicked() {
            rescan_strata(app);
        }
    });
    if app.models.strata.is_empty() {
        muted(
            ui,
            bflink_i18n::tr("Strata не найдена или в ней нет готовых моделей. Модели скачиваются и готовятся в самой \
             Strata; если она установлена в необычном месте, укажите её папку на вкладке «Движки»."),
        );
        return;
    }
    let current = params::get(&app.cfg.launch, &app.cfg.pc, "strata_pack").as_text();
    let ram = app.poll.pc.ram.total_gb;
    let mut picked = None;
    egui::Grid::new("strata-models")
        .num_columns(5)
        .striped(true)
        .show(ui, |ui| {
            for h in [bflink_i18n::tr("Модель"), bflink_i18n::tr("Размер"), bflink_i18n::tr("Контекст"), bflink_i18n::tr("Архитектура"), ""] {
                muted(ui, h);
            }
            ui.end_row();
            for p in &app.models.strata {
                cell(ui, 320.0, |ui| {
                    ui.add(egui::Label::new(&p.name).truncate())
                        .on_hover_text(p.config.display().to_string());
                });
                ui.label(RichText::new(gb(p.size_bytes)).monospace());
                let ctx = if p.ctx == 0 { "?".into() } else { p.ctx.to_string() };
                ui.label(RichText::new(ctx).monospace());
                let vision = if p.vision { bflink_i18n::tr(", видит изображения") } else { "" };
                let arch = if p.arch.is_empty() { "MoE" } else { &p.arch };
                ui.label(format!("{arch}{vision}"));
                ui.horizontal(|ui| {
                    if current.trim() == p.id {
                        ui.colored_label(theme::ACCENT, bflink_i18n::tr("выбрана"));
                    } else if ui.button(bflink_i18n::tr("Выбрать")).clicked() {
                        picked = Some(p.id.clone());
                    }
                    if !p.missing.is_empty() {
                        let list: Vec<String> = p.missing.iter().map(|m| m.display().to_string()).collect();
                        ui.colored_label(theme::ERR, bflink_i18n::tr("не хватает файлов"))
                            .on_hover_text(list.join("\n"));
                    } else if p.slow_for_agent(ram) {
                        ui.colored_label(theme::WARN, bflink_i18n::tr("медленная для агента")).on_hover_text(
                            bflink_i18n::tr("Модель намного больше памяти этого ПК: части читаются с диска, это 2–3 токена в секунду."),
                        );
                    }
                });
                ui.end_row();
            }
        });
    if let Some(id) = picked {
        pick_strata(app, id);
        app.save();
    }
}

pub fn pick_strata(app: &mut App, id: String) {
    let (l, pc) = (&mut app.cfg.launch, &mut app.cfg.pc);
    params::set(l, pc, "strata_pack", Val::Text(id));
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(
        ui,
        bflink_i18n::tr("Модели"),
        bflink_i18n::tr("Файлы GGUF и папки EXL3 на этом ПК, каталог Hugging Face."),
    );
    if app.cfg.launch.engine == EXL3 {
        card(ui, |ui| exl3(app, ui));
    }
    if app.cfg.launch.engine == strata::ENGINE || !app.models.strata.is_empty() {
        card(ui, |ui| strata_packs(app, ui));
    }
    card(ui, |ui| local(app, ui));
    card(ui, |ui| hub(app, ui));
}

#[cfg(test)]
mod tests {
    use super::split_base;
    use std::path::Path;

    #[test]
    fn split_parts_share_a_base_name() {
        assert_eq!(
            split_base(Path::new(r"C:\m\Big-Q4-00002-of-00003.gguf")),
            "big-q4"
        );
        assert_eq!(
            split_base(Path::new(r"C:\m\Big-Q4-00001-of-00003.gguf")),
            "big-q4"
        );
        assert_eq!(
            split_base(Path::new(r"C:\m\Qwen3-0.6B-Q8_0.gguf")),
            "qwen3-0.6b-q8_0.gguf"
        );
    }
}
