//! Автоподбор параметров запуска по модели (метаданные GGUF) и железу этого ПК.
//!
//! Чистые функции: на входе сведения о модели и памяти, на выходе значения параметров
//! из реестра и объяснение простыми словами, почему они такие.

use std::collections::BTreeMap;

use bflink_core::config::{LaunchConfig, PcConfig, Preset};
use bflink_gguf::{GgufInfo, Value as Meta};

use crate::params::{self, Val, BFMOE, LLAMA};

const GIB: f64 = (1u64 << 30) as f64;
const MIB: u64 = 1 << 20;
/// Служебные буферы видеокарты (вычисления, CUDA) сверх весов и кэша.
const GPU_OVERHEAD: u64 = 700 * MIB;
/// Запас видеопамяти для Windows и других программ (как `--fit-target` по умолчанию).
const GPU_MARGIN: u64 = 1024 * MIB;
/// Оперативная память, которую оставляем системе.
const RAM_RESERVE: f64 = 4.0;

/// Рекомендованная выборка слов из модели или от авторов семейства.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sampling {
    pub temp: Option<f64>,
    pub top_k: Option<i64>,
    pub top_p: Option<f64>,
    pub min_p: Option<f64>,
}

/// Что известно о модели для подбора.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelFacts {
    pub arch: String,
    pub family: Option<&'static str>,
    /// Размер всех частей файла.
    pub file_bytes: u64,
    pub layers: u32,
    pub experts: u32,
    pub experts_used: u32,
    /// Контекст, на котором модель обучена (0 — неизвестно).
    pub ctx_train: u32,
    /// Байт кэша контекста (f16) на токен по всем слоям с полным вниманием.
    pub kv_full_per_token: u64,
    /// Байт кэша на токен по слоям со «скользящим окном» и размер окна.
    pub kv_window_per_token: u64,
    pub window: u32,
    /// Сколько занимают все эксперты MoE (0 — модель не MoE).
    pub expert_bytes: u64,
    pub sampling: Sampling,
    /// Возьмётся ли за модель bfmoe (текст — почему нет).
    pub bfmoe: Result<(), String>,
}

impl ModelFacts {
    pub fn is_moe(&self) -> bool {
        self.experts > 1 && self.expert_bytes > 0
    }

    /// Кэш контекста на `ctx` токенов при `bytes_per_value` (2 — f16, ~1.06 — q8_0).
    pub fn kv_bytes(&self, ctx: u32, bytes_per_value: f64) -> u64 {
        let ctx = u64::from(ctx);
        let window = u64::from(self.window).min(ctx);
        let f16 = self.kv_full_per_token * ctx + self.kv_window_per_token * window;
        (f16 as f64 * bytes_per_value / 2.0) as u64
    }

    fn expert_per_layer(&self) -> u64 {
        self.expert_bytes / u64::from(self.layers.max(1))
    }
}

/// Семейство модели для встроенных наборов.
pub fn family(info: &GgufInfo) -> Option<&'static str> {
    let label = info
        .meta
        .get("general.size_label")
        .and_then(Meta::as_str)
        .unwrap_or("")
        .to_lowercase();
    let name = info.name().to_lowercase();
    match info.arch() {
        "qwen3" if label == "0.6b" || name.contains("0.6b") => Some("qwen3-0.6b"),
        "qwen3" => Some("qwen3"),
        "qwen3moe" => Some("qwen3-moe"),
        "gpt-oss" if info.experts() == 32 => Some("gpt-oss-20b"),
        "gpt-oss" => Some("gpt-oss"),
        _ => None,
    }
}

/// Сведения из заголовка GGUF. `part_bytes` — размер этого файла, `total_bytes` — всех
/// частей (для многофайловой модели таблица тензоров есть только у первой части).
pub fn facts(
    info: &GgufInfo,
    part_bytes: u64,
    total_bytes: u64,
    bfmoe: Result<(), String>,
) -> ModelFacts {
    let num = |k: &str| info.arch_num(k).unwrap_or(0.0);
    let layers = info.layers() as u32;
    let heads = num("attention.head_count").max(1.0);
    let heads_kv = match num("attention.head_count_kv") {
        0.0 => heads,
        n => n,
    };
    let head_dim = num("embedding_length") / heads;
    let k = match num("attention.key_length") {
        0.0 => head_dim,
        n => n,
    };
    let v = match num("attention.value_length") {
        0.0 => head_dim,
        n => n,
    };
    let per_layer = (heads_kv * (k + v) * 2.0) as u64;
    // гибриды (Qwen3-Next и т. п.): кэш только у каждого N-го слоя
    let interval = num("full_attention_interval").max(1.0) as u32;
    let kv_layers = layers / interval;
    let window = num("attention.sliding_window") as u32;
    // gpt-oss: слои с окном и с полным вниманием чередуются
    let (full, windowed) = if window > 0 {
        (kv_layers - kv_layers / 2, kv_layers / 2)
    } else {
        (kv_layers, 0)
    };

    // размеры тензоров — по разнице смещений
    let mut by_offset: Vec<_> = info.tensors.iter().collect();
    by_offset.sort_by_key(|t| t.offset);
    let data_bytes = part_bytes.saturating_sub(info.data_start);
    let (mut all, mut experts) = (0u64, 0u64);
    for (i, t) in by_offset.iter().enumerate() {
        let end = by_offset.get(i + 1).map_or(data_bytes, |n| n.offset);
        let size = end.saturating_sub(t.offset);
        all += size;
        if t.is_expert_tensor() {
            experts += size;
        }
    }
    let expert_bytes = if all > 0 {
        (experts as f64 / all as f64 * total_bytes as f64) as u64
    } else {
        0
    };

    let meta_f = |k: &str| info.meta.get(k).and_then(Meta::as_f64);
    let sampling = Sampling {
        temp: meta_f("general.sampling.temp"),
        top_k: meta_f("general.sampling.top_k").map(|v| v as i64),
        top_p: meta_f("general.sampling.top_p"),
        min_p: meta_f("general.sampling.min_p"),
    };
    ModelFacts {
        arch: info.arch().to_string(),
        family: family(info),
        file_bytes: total_bytes,
        layers,
        experts: info.experts() as u32,
        experts_used: info.experts_used() as u32,
        ctx_train: info.ctx_train().min(u64::from(u32::MAX)) as u32,
        kv_full_per_token: per_layer * u64::from(full),
        kv_window_per_token: per_layer * u64::from(windowed),
        window,
        expert_bytes,
        sampling,
        bfmoe,
    }
}

/// Железо этого ПК.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Hardware {
    /// Видеопамять первой карты, МБ (0 — видеокарты нет).
    pub vram_total_mb: u64,
    /// Свободно сейчас, если известно.
    pub vram_free_mb: Option<u64>,
    pub ram_total_gb: f64,
    /// Логических потоков процессора.
    pub cpu_threads: u32,
    /// Физических ядер, если система их сообщила (0 — неизвестно).
    pub cpu_cores: u32,
}

impl Hardware {
    /// Физических ядер. Если система не сообщила, считаем, что у процессора SMT
    /// и потоков вдвое больше ядер.
    pub fn cores(&self) -> u32 {
        if self.cpu_cores > 0 {
            self.cpu_cores.min(self.cpu_threads.max(1))
        } else {
            (self.cpu_threads / 2).max(1)
        }
    }

    /// Видеопамять, которую можно занять моделью, байт.
    fn gpu_budget(&self) -> u64 {
        if self.vram_total_mb == 0 {
            return 0;
        }
        let free = self
            .vram_free_mb
            .unwrap_or(self.vram_total_mb.saturating_sub(1500));
        (free * MIB).saturating_sub(GPU_MARGIN)
    }

    fn ram_budget(&self) -> u64 {
        ((self.ram_total_gb - RAM_RESERVE).max(1.0) * GIB) as u64
    }
}

/// Итог подбора.
#[derive(Debug, Clone, PartialEq)]
pub struct Tuning {
    pub engine: &'static str,
    pub values: Vec<(&'static str, Val)>,
    /// Почему так: короткие фразы для человека.
    pub reasons: Vec<String>,
    /// Совет про выбор движка.
    pub hint: Option<String>,
}

impl Tuning {
    pub fn get(&self, id: &str) -> Option<&Val> {
        self.values.iter().find(|(k, _)| *k == id).map(|(_, v)| v)
    }

    pub fn apply(&self, l: &mut LaunchConfig, pc: &mut PcConfig) {
        l.engine = self.engine.into();
        for (id, v) in &self.values {
            params::set(l, pc, id, v.clone());
        }
    }

    /// Набор «Автоподбор» для этой модели.
    pub fn to_preset(&self, model: &str) -> Preset {
        let stem = std::path::Path::new(model)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let engine = match crate::runtimes::get(self.engine) {
            Some(r) => r.title,
            None if self.engine == BFMOE => "bfmoe",
            None => "llama.cpp",
        };
        let mut note = self.reasons.join(" ");
        if let Some(h) = &self.hint {
            note = format!("{note} {h}");
        }
        Preset {
            name: bflink_i18n::trs(format!("Автоподбор: {stem} ({engine})")),
            engine: self.engine.into(),
            model: model.into(),
            family: String::new(),
            values: self
                .values
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_json()))
                .collect::<BTreeMap<_, _>>(),
            note,
            auto: true,
        }
    }
}

fn gb(bytes: u64) -> String {
    bflink_i18n::trs(format!("{:.1} ГБ", bytes as f64 / GIB))
}

/// Рекомендованная выборка: из файла модели, иначе советы авторов семейства.
fn sampling_values(m: &ModelFacts, out: &mut Vec<(&'static str, Val)>, why: &mut Vec<String>) {
    let s = if m.sampling != Sampling::default() {
        why.push(bflink_i18n::tr("Температура и отбор слов — как советует файл модели.").into());
        m.sampling
    } else {
        match m.family {
            Some(f) if f.starts_with("qwen3") => {
                why.push(bflink_i18n::tr("Температура 0.6, Top-K 20 — рекомендация авторов Qwen3 для режима размышлений.").into());
                Sampling {
                    temp: Some(0.6),
                    top_k: Some(20),
                    top_p: Some(0.95),
                    min_p: Some(0.0),
                }
            }
            Some(f) if f.starts_with("gpt-oss") => {
                why.push(bflink_i18n::tr("Температура 1.0 без отсечений — рекомендация OpenAI для gpt-oss.").into());
                Sampling {
                    temp: Some(1.0),
                    top_k: Some(0),
                    top_p: Some(1.0),
                    min_p: Some(0.0),
                }
            }
            _ => return,
        }
    };
    if let Some(v) = s.temp {
        out.push(("temp", Val::Float(v)));
    }
    if let Some(v) = s.top_k {
        out.push(("top_k", Val::Int(v)));
    }
    if let Some(v) = s.top_p {
        out.push(("top_p", Val::Float((v * 100.0).round() / 100.0)));
    }
    if let Some(v) = s.min_p {
        out.push(("min_p", Val::Float(v)));
    }
}

/// Контекст, к которому стремимся: маленьким моделям — побольше, большим — 16К.
fn wanted_ctx(m: &ModelFacts, cap: u32) -> u32 {
    let train = if m.ctx_train == 0 { 8192 } else { m.ctx_train };
    let want = if m.file_bytes < 4 * (1 << 30) {
        32_768
    } else {
        16_384
    };
    want.min(train).min(cap).max(256)
}

/// Подбор для выбранного движка.
pub fn tune(m: &ModelFacts, hw: &Hardware, engine: &str) -> Tuning {
    if engine == BFMOE {
        return tune_bfmoe(m, hw);
    }
    match crate::runtimes::get(engine) {
        None => tune_llama(m, hw),
        Some(r) if r.id == crate::runtimes::IK => Tuning {
            engine: r.id,
            ..tune_llama(m, hw)
        },
        // раскладку и контекст модели задаёт сама Strata при её подготовке
        Some(r) if r.id == crate::strata::ENGINE => Tuning {
            engine: r.id,
            values: Vec::new(),
            reasons: Vec::new(),
            hint: None,
        },
        Some(r) => tune_self_placing(m, hw, r),
    }
}

/// RustingStrata, QuestWend и TabbyAPI раскладывают модель сами: подбираем только контекст
/// и потоки, остальное оставляем движку.
fn tune_self_placing(
    m: &ModelFacts,
    hw: &Hardware,
    r: &'static crate::runtimes::Runtime,
) -> Tuning {
    let base = tune_llama(m, hw);
    let keep = |id: &str| {
        crate::params::find(id).is_some_and(|p| p.for_engine(r.id))
            && matches!(id, "ctx" | "threads")
    };
    let values: Vec<_> = base.values.into_iter().filter(|(id, _)| keep(id)).collect();
    let mut reasons: Vec<String> = base
        .reasons
        .into_iter()
        .filter(|why| bflink_i18n::contains_any(why, "онтекст") || bflink_i18n::contains_any(why, "ядер") || bflink_i18n::contains_any(why, "оток"))
        .collect();
    let mut values = values;
    reasons.push(bflink_i18n::trs(format!(
        "{} сам решает, что положить на видеокарту, — слои и эксперты здесь не подбираются.",
        r.title
    )));
    memory_limits(hw, r.id, &mut values, &mut reasons);
    Tuning {
        engine: r.id,
        values,
        reasons,
        hint: None,
    }
}

/// Сколько видеопамяти занято другими программами (по опросу карты), МБ.
fn vram_used_by_others(hw: &Hardware) -> Option<u64> {
    hw.vram_free_mb
        .map(|free| hw.vram_total_mb.saturating_sub(free))
}

/// Пределы видеопамяти для движков, которые раскладывают модель сами: бюджет QuestWend и
/// запас RustingStrata. Без видеокарты или без данных о свободной памяти ничего не задаём.
fn memory_limits(
    hw: &Hardware,
    engine: &str,
    values: &mut Vec<(&'static str, Val)>,
    reasons: &mut Vec<String>,
) {
    if hw.vram_total_mb == 0 || hw.vram_free_mb.is_none() {
        return;
    }
    let budget = hw.gpu_budget();
    match engine {
        crate::runtimes::QUESTWEND if budget > 0 => {
            // вниз до половины гигабайта: шаг параметра
            let gib = (budget as f64 / (1024.0 * MIB as f64) * 2.0).floor() / 2.0;
            if gib >= 0.5 {
                values.push(("qw_vram_gib", Val::Float(gib)));
                reasons.push(bflink_i18n::trs(format!(
                    "Бюджет видеопамяти {} ГБ — свободное сейчас минус 1 ГБ запаса.",
                    crate::params::fmt_float(gib)
                )));
            }
        }
        crate::runtimes::STRATA => {
            // карту уже делят с другими программами — оставим им запас
            let busy = vram_used_by_others(hw).unwrap_or(0) > 1536;
            let margin: i64 = if busy { 1024 } else { 0 };
            values.push(("vram_margin_mib", Val::Int(margin)));
            reasons.push(if busy {
                bflink_i18n::tr("Запас видеопамяти 1024 МБ: карту уже занимают другие программы.").into()
            } else {
                bflink_i18n::tr("Запас видеопамяти — по умолчанию движка: карта свободна.").into()
            });
        }
        _ => {}
    }
}

fn tune_llama(m: &ModelFacts, hw: &Hardware) -> Tuning {
    let mut v: Vec<(&'static str, Val)> = Vec::new();
    let mut why = Vec::new();
    if crate::llama::UNSUPPORTED_ARCH.contains(&m.arch.as_str()) || m.layers == 0 {
        return Tuning {
            engine: LLAMA,
            values: v,
            reasons: vec![bflink_i18n::trs(format!(
                "Эта сборка llama.cpp не загружает модели архитектуры «{}» — подбирать нечего.",
                m.arch
            ))],
            hint: None,
        };
    }
    let budget = hw.gpu_budget();
    let threads = hw.cores();
    v.push(("mode", Val::Text("manual".into())));
    v.push(("use_rpc", Val::Bool(false)));
    v.push(("threads", Val::Int(threads.into())));
    v.push(("parallel", Val::Int(1)));
    v.push(("mmap", Val::Bool(true)));
    why.push(bflink_i18n::trs(format!(
        "Потоков {threads} — по числу физических ядер процессора."
    )));
    if budget > 0 {
        why.push(bflink_i18n::trs(format!(
            "Под модель доступно {} видеопамяти (свободное минус 1 ГБ запаса).",
            gb(budget)
        )));
    }

    let ctx = wanted_ctx(m, u32::MAX);
    let fits = |ctx: u32, kv: f64| m.file_bytes + m.kv_bytes(ctx, kv) + GPU_OVERHEAD <= budget;
    let mut placed = None;
    // 1) всё на видеокарте: сначала без сжатия кэша, потом со сжатием, потом с меньшим контекстом
    'outer: for c in [ctx, ctx.min(16_384), ctx.min(8192), ctx.min(4096)] {
        for (cache, bytes) in [("f16", 2.0), ("q8_0", 1.0625)] {
            if fits(c, bytes) {
                placed = Some((c, cache));
                break 'outer;
            }
        }
    }
    let cpu_part;
    if let Some((c, cache)) = placed {
        v.extend([
            ("ctx", Val::Int(c.into())),
            ("ngl", Val::Int(999)),
            ("n_cpu_moe", Val::Int(0)),
            ("cpu_moe", Val::Bool(false)),
            ("flash_attn", Val::Text("on".into())),
            ("cache_k", Val::Text(cache.into())),
            ("cache_v", Val::Text(cache.into())),
        ]);
        why.push(bflink_i18n::trs(format!(
            "Модель ({}) и кэш контекста на {c} токенов помещаются в видеопамять целиком — \
             это самый быстрый вариант.",
            gb(m.file_bytes)
        )));
        if cache != "f16" {
            why.push(bflink_i18n::tr("Кэш контекста сжат до q8_0, чтобы всё поместилось на карту.").into());
        }
        cpu_part = 0;
    } else if budget > 0 && m.is_moe() {
        // 2) MoE: всё общее на карте, экспертов первых N слоёв — процессору
        let c = ctx.min(16_384);
        let dense = m.file_bytes - m.expert_bytes;
        let fixed = dense + m.kv_bytes(c, 2.0) + GPU_OVERHEAD;
        let per = m.expert_per_layer().max(1);
        let over = (m.file_bytes + m.kv_bytes(c, 2.0) + GPU_OVERHEAD).saturating_sub(budget);
        let n = over.div_ceil(per).min(u64::from(m.layers)) as u32;
        let all = fixed > budget || n >= m.layers;
        // даже без экспертов общие части не влезают — на карту идёт часть слоёв
        let layers = u64::from(m.layers.max(1));
        let ngl = if fixed > budget {
            let per_layer = (dense + m.kv_bytes(c, 2.0)) / (layers + 1);
            (budget.saturating_sub(GPU_OVERHEAD) / per_layer.max(1)).min(layers) as i64
        } else {
            999
        };
        v.extend([
            ("ctx", Val::Int(c.into())),
            ("ngl", Val::Int(ngl)),
            ("flash_attn", Val::Text("on".into())),
            ("cache_k", Val::Text("f16".into())),
            ("cache_v", Val::Text("f16".into())),
            ("cpu_moe", Val::Bool(all)),
            ("n_cpu_moe", Val::Int(if all { 0 } else { n.into() })),
        ]);
        cpu_part = if all {
            m.expert_bytes
        } else {
            per * u64::from(n)
        };
        why.push(bflink_i18n::trs(format!(
            "Модель MoE ({}) целиком не помещается. Общие части и кэш контекста остаются на \
             видеокарте, а {} — на процессоре: так теряется меньше всего скорости.",
            gb(m.file_bytes),
            if all {
                bflink_i18n::tr("все эксперты").to_string()
            } else {
                bflink_i18n::trs(format!(
                    "эксперты первых {n} из {} слоёв (по {} на слой)",
                    m.layers,
                    gb(per)
                ))
            }
        )));
        if ngl != 999 {
            why.push(bflink_i18n::trs(format!(
                "Общие части модели ({}) тоже больше видеопамяти — на карту идут только {ngl} \
                 из {} слоёв.",
                gb(dense),
                m.layers
            )));
        }
        if !all && budget.saturating_sub(fixed + per * u64::from(m.layers - n)) > 900 * MIB {
            v.push(("ubatch", Val::Int(1024)));
            why.push(
                bflink_i18n::tr("Микропакет 1024 ускоряет чтение длинных запросов, видеопамяти на это хватает.")
                    .into(),
            );
        }
    } else if budget > 0 {
        // 3) обычная модель: сколько слоёв влезет
        let c = ctx.min(8192);
        let layers = u64::from(m.layers.max(1));
        let per = (m.file_bytes + m.kv_bytes(c, 2.0)) / (layers + 1);
        let n = (budget.saturating_sub(GPU_OVERHEAD) / per.max(1)).min(layers);
        v.extend([
            ("ctx", Val::Int(c.into())),
            ("ngl", Val::Int(n as i64)),
            ("n_cpu_moe", Val::Int(0)),
            ("cpu_moe", Val::Bool(false)),
            ("flash_attn", Val::Text("on".into())),
            ("cache_k", Val::Text("f16".into())),
            ("cache_v", Val::Text("f16".into())),
        ]);
        cpu_part = m.file_bytes.saturating_sub(per * n);
        why.push(bflink_i18n::trs(format!(
            "Модель ({}) больше видеопамяти: на карту идут {n} из {} слоёв, остальное считает \
             процессор. Чем больше слоёв на карте, тем быстрее.",
            gb(m.file_bytes),
            m.layers
        )));
    } else {
        // 4) видеокарты нет
        let c = ctx.min(8192);
        v.extend([
            ("ctx", Val::Int(c.into())),
            ("ngl", Val::Int(0)),
            ("n_cpu_moe", Val::Int(0)),
            ("cpu_moe", Val::Bool(false)),
            ("flash_attn", Val::Text("auto".into())),
            ("cache_k", Val::Text("f16".into())),
            ("cache_v", Val::Text("f16".into())),
            ("threads_batch", Val::Int(hw.cpu_threads.into())),
        ]);
        cpu_part = m.file_bytes;
        why.push(bflink_i18n::trs(format!(
            "Видеокарты нет — модель считает процессор, контекст {c} токенов, чтобы ответы не \
             замедлялись."
        )));
    }
    if cpu_part > hw.ram_budget() {
        why.push(bflink_i18n::trs(format!(
            "Внимание: на процессор приходится {}, а свободной оперативной памяти меньше — часть \
             модели будет читаться с диска, это очень медленно.",
            gb(cpu_part)
        )));
    }
    sampling_values(m, &mut v, &mut why);
    let hint = m.bfmoe.is_ok().then(|| {
        bflink_i18n::tr("Эту модель может запустить и свой движок bfmoe (вкладка «Запуск» → bfmoe).").to_string()
    });
    Tuning {
        engine: LLAMA,
        values: v,
        reasons: why,
        hint,
    }
}

fn tune_bfmoe(m: &ModelFacts, hw: &Hardware) -> Tuning {
    let mut v: Vec<(&'static str, Val)> = Vec::new();
    let mut why = Vec::new();
    let threads = hw.cores();
    v.push(("threads", Val::Int(threads.into())));
    v.push(("gpu_experts", Val::Int(-1)));
    let limit = crate::bfmoe::GPU_CTX_LIMIT;
    if let Err(e) = &m.bfmoe {
        return Tuning {
            engine: BFMOE,
            values: v,
            reasons: vec![bflink_i18n::trs(format!("bfmoe эту модель не откроет: {e}."))],
            hint: Some(bflink_i18n::tr("Запускайте её через llama.cpp.").into()),
        };
    }
    let budget = hw.gpu_budget();
    if budget > 0 {
        let ctx = wanted_ctx(m, limit);
        v.push(("bfmoe_device", Val::Text("auto".into())));
        v.push(("ctx", Val::Int(ctx.into())));
        why.push(bflink_i18n::trs(format!(
            "Считает видеокарта; контекст {ctx} — на карте bfmoe держит не больше {limit} \
             токенов."
        )));
        let need = m.file_bytes + m.kv_bytes(ctx, 4.0) + GPU_OVERHEAD;
        if need > budget && m.is_moe() {
            why.push(bflink_i18n::trs(format!(
                "Модель ({}) больше свободной видеопамяти ({}): bfmoe сам оставит на карте \
                 столько слоёв экспертов, сколько поместится, остальные посчитает процессор.",
                gb(m.file_bytes),
                gb(budget)
            )));
        } else if need > budget {
            why.push(
                bflink_i18n::tr("Модель не помещается в видеопамять — в режиме «авто» bfmoe перейдёт на \
                 процессор.")
                    .into(),
            );
        } else {
            why.push(bflink_i18n::trs(format!(
                "Модель ({}) помещается в видеопамять целиком.",
                gb(m.file_bytes)
            )));
        }
    } else {
        let ctx = wanted_ctx(m, 8192);
        v.push(("bfmoe_device", Val::Text("cpu".into())));
        v.push(("ctx", Val::Int(ctx.into())));
        why.push(bflink_i18n::trs(format!(
            "Видеокарты нет — считает процессор, контекст {ctx} токенов."
        )));
    }
    why.push(bflink_i18n::trs(format!("Потоков {threads} — по числу физических ядер.")));
    Tuning {
        engine: BFMOE,
        values: v,
        reasons: why,
        hint: Some(
            bflink_i18n::tr("bfmoe — свой движок в разработке; llama.cpp пока обычно быстрее и надёжнее.").into(),
        ),
    }
}

/// Подбор по файлу модели: читает заголовок и спрашивает bfmoe, возьмётся ли он.
pub fn facts_from_file(path: &std::path::Path, total_bytes: u64) -> Result<ModelFacts, String> {
    let info = bflink_gguf::read_file(path).map_err(|e| e.to_string())?;
    let part = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let bfmoe = bflink_engine::serve::check_model(path).map_err(|e| e.to_string());
    Ok(facts(&info, part, total_bytes.max(part), bfmoe))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn qwen06() -> ModelFacts {
        ModelFacts {
            arch: "qwen3".into(),
            family: Some("qwen3-0.6b"),
            file_bytes: 640 * MIB,
            layers: 28,
            experts: 0,
            experts_used: 0,
            ctx_train: 40_960,
            kv_full_per_token: 28 * 8 * 256 * 2,
            kv_window_per_token: 0,
            window: 0,
            expert_bytes: 0,
            sampling: Sampling::default(),
            bfmoe: Ok(()),
        }
    }

    fn gpt_oss_20b() -> ModelFacts {
        ModelFacts {
            arch: "gpt-oss".into(),
            family: Some("gpt-oss-20b"),
            file_bytes: 11_549 * MIB,
            layers: 24,
            experts: 32,
            experts_used: 4,
            ctx_train: 131_072,
            kv_full_per_token: 12 * 8 * 128 * 2,
            kv_window_per_token: 12 * 8 * 128 * 2,
            window: 128,
            expert_bytes: 10_400 * MIB,
            sampling: Sampling::default(),
            bfmoe: Ok(()),
        }
    }

    fn rtx3060(free_mb: u64) -> Hardware {
        Hardware {
            vram_total_mb: 12_288,
            vram_free_mb: Some(free_mb),
            ram_total_gb: 32.0,
            cpu_threads: 12,
            cpu_cores: 0,
        }
    }

    fn int(t: &Tuning, id: &str) -> i64 {
        t.get(id).map(Val::as_int).unwrap_or(-999)
    }
    fn text(t: &Tuning, id: &str) -> String {
        t.get(id).map(Val::as_text).unwrap_or_default()
    }

    #[test]
    fn small_dense_model_goes_entirely_to_gpu_with_long_context() {
        let t = tune(&qwen06(), &rtx3060(11_500), LLAMA);
        assert_eq!(int(&t, "ngl"), 999);
        assert_eq!(int(&t, "n_cpu_moe"), 0);
        assert_eq!(int(&t, "ctx"), 32_768);
        assert_eq!(text(&t, "cache_k"), "f16");
        assert_eq!(int(&t, "threads"), 6);
        assert_eq!(int(&t, "top_k"), 20, "советы авторов Qwen3");
    }

    #[test]
    fn moe_20b_on_12gb_puts_some_expert_layers_on_cpu() {
        let t = tune(&gpt_oss_20b(), &rtx3060(11_500), LLAMA);
        assert_eq!(int(&t, "ngl"), 999);
        let n = int(&t, "n_cpu_moe");
        assert!((1..24).contains(&n), "n_cpu_moe = {n}");
        assert!(t.get("cpu_moe").is_some_and(|v| !v.as_bool()));
        // меньше свободной памяти — больше экспертов на процессоре
        let busy = tune(&gpt_oss_20b(), &rtx3060(8_000), LLAMA);
        assert!(int(&busy, "n_cpu_moe") > n);
        assert_eq!(text(&t, "temp"), "1");
    }

    #[test]
    fn big_card_fits_moe_entirely() {
        let hw = Hardware {
            vram_total_mb: 24_576,
            vram_free_mb: Some(23_000),
            ..rtx3060(0)
        };
        let t = tune(&gpt_oss_20b(), &hw, LLAMA);
        assert_eq!((int(&t, "ngl"), int(&t, "n_cpu_moe")), (999, 0));
        assert_eq!(int(&t, "ctx"), 16_384);
    }

    #[test]
    fn dense_model_bigger_than_vram_gets_partial_layers() {
        let mut m = qwen06();
        m.file_bytes = 20 * GB;
        m.layers = 40;
        m.family = None;
        let t = tune(&m, &rtx3060(11_500), LLAMA);
        let n = int(&t, "ngl");
        assert!((10..40).contains(&n), "ngl = {n}");
        assert_eq!(int(&t, "ctx"), 8192);
        assert!(
            t.get("temp").is_none(),
            "у неизвестной модели выборку не трогаем"
        );
    }

    #[test]
    fn huge_moe_keeps_experts_on_cpu_and_trims_layers_when_needed() {
        let mut m = gpt_oss_20b();
        m.family = None;
        m.file_bytes = 33 * GB;
        m.expert_bytes = 18 * GB;
        m.layers = 41;
        let t = tune(&m, &rtx3060(8_900), LLAMA);
        assert!(t.get("cpu_moe").is_some_and(Val::as_bool));
        let ngl = int(&t, "ngl");
        assert!((1..41).contains(&ngl), "ngl = {ngl}");
    }

    #[test]
    fn unsupported_architecture_is_explained_not_tuned() {
        let mut m = qwen06();
        m.arch = "strata-ple".into();
        let t = tune(&m, &rtx3060(11_500), LLAMA);
        assert!(t.values.is_empty() && t.reasons[0].contains("strata-ple"));
    }

    #[test]
    fn no_gpu_means_cpu_only() {
        let hw = Hardware {
            vram_total_mb: 0,
            vram_free_mb: None,
            ram_total_gb: 32.0,
            cpu_threads: 12,
            cpu_cores: 0,
        };
        let t = tune(&gpt_oss_20b(), &hw, LLAMA);
        assert_eq!(int(&t, "ngl"), 0);
        assert_eq!(int(&t, "threads_batch"), 12);
        let b = tune(&gpt_oss_20b(), &hw, BFMOE);
        assert_eq!(text(&b, "bfmoe_device"), "cpu");
    }

    #[test]
    fn bfmoe_respects_gpu_context_limit_and_refusals() {
        let t = tune(&qwen06(), &rtx3060(11_500), BFMOE);
        assert_eq!(int(&t, "ctx"), 8192);
        assert_eq!(text(&t, "bfmoe_device"), "auto");
        let mut m = qwen06();
        m.bfmoe = Err("архитектура «qwen4exp»".into());
        let t = tune(&m, &rtx3060(11_500), BFMOE);
        assert!(t.get("ctx").is_none() && t.reasons[0].contains("qwen4exp"));
    }

    #[test]
    fn tuning_applies_and_becomes_a_preset() {
        let t = tune(&gpt_oss_20b(), &rtx3060(11_500), LLAMA);
        let (mut l, mut pc) = (LaunchConfig::default(), PcConfig::default());
        t.apply(&mut l, &mut pc);
        assert_eq!(l.mode, "manual");
        assert_eq!(i64::from(l.n_cpu_moe), int(&t, "n_cpu_moe"));
        let p = t.to_preset(r"H:\m\gpt-oss-20b.gguf");
        assert!(p.auto && p.name.contains("gpt-oss-20b") && !p.note.is_empty());
        assert_eq!(p.values["ngl"], 999);
    }

    #[test]
    fn kv_cache_counts_sliding_window_layers_only_up_to_the_window() {
        let m = gpt_oss_20b();
        let per = 12 * 8 * 128 * 2;
        assert_eq!(m.kv_bytes(1000, 2.0), per * 1000 + per * 128);
        assert_eq!(m.kv_bytes(100, 2.0), per * 200);
    }

    #[test]
    fn cores_come_from_the_system_when_known() {
        let guess = rtx3060(0);
        assert_eq!(guess.cores(), 6);
        // процессор без SMT: 8 ядер, 8 потоков
        let no_smt = Hardware {
            cpu_threads: 8,
            cpu_cores: 8,
            ..guess
        };
        assert_eq!(no_smt.cores(), 8);
        // гибридный: 6 больших с SMT + 8 малых = 14 ядер, 20 потоков
        let hybrid = Hardware {
            cpu_threads: 20,
            cpu_cores: 14,
            ..guess
        };
        assert_eq!(hybrid.cores(), 14);
    }

    #[test]
    fn self_placing_engines_get_memory_limits() {
        use crate::runtimes::{QUESTWEND, STRATA};
        let m = gpt_oss_20b();
        // свободно 9000 МБ из 12288: бюджет QuestWend = (9000 − 1024) МБ ≈ 7,79 → 7,5 ГБ
        let t = tune(&m, &rtx3060(9000), QUESTWEND);
        assert!(
            t.values.contains(&("qw_vram_gib", Val::Float(7.5))),
            "{:?}",
            t.values
        );
        // занято 3288 МБ другими программами — RustingStrata оставит запас
        let t = tune(&m, &rtx3060(9000), STRATA);
        assert!(t.values.contains(&("vram_margin_mib", Val::Int(1024))));
        let t = tune(&m, &rtx3060(11_500), STRATA);
        assert!(t.values.contains(&("vram_margin_mib", Val::Int(0))));
        // без карты пределы не задаются
        let cpu_only = Hardware {
            vram_total_mb: 0,
            vram_free_mb: None,
            ..rtx3060(0)
        };
        let t = tune(&m, &cpu_only, QUESTWEND);
        assert!(!t.values.iter().any(|(id, _)| *id == "qw_vram_gib"));
    }
}
