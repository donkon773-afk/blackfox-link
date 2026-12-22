//! Встроенные наборы параметров и выбор подходящих к моделям на диске.
//!
//! Наборы под семейство (`family`) рассчитаны на этот ПК: видеокарта 12 ГБ, 6 ядер.
//! Точнее под конкретную модель и свободную память подбирает `tune`.

use std::collections::BTreeMap;

use bflink_core::config::Preset;
use serde_json::{json, Value as Json};

use crate::params::{BFMOE, LLAMA};

fn preset(engine: &str, family: &str, name: &str, note: &str, values: Json) -> Preset {
    let values: BTreeMap<String, Json> = values
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    Preset {
        name: name.into(),
        engine: engine.into(),
        model: String::new(),
        family: family.into(),
        values,
        note: note.into(),
        auto: false,
    }
}

/// Все встроенные наборы.
pub fn builtin() -> Vec<Preset> {
    let qwen_sampling = json!({"temp": 0.6, "top_k": 20, "top_p": 0.95, "min_p": 0.0});
    let oss_sampling = json!({"temp": 1.0, "top_k": 0, "top_p": 1.0, "min_p": 0.0});
    let merge = |a: Json, b: &Json| {
        let mut a = a;
        if let (Some(a), Some(b)) = (a.as_object_mut(), b.as_object()) {
            a.extend(b.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        a
    };
    vec![
        preset(
            LLAMA,
            "qwen3-0.6b",
            bflink_i18n::tr("Qwen3-0.6B — максимум скорости (видеокарта)"),
            bflink_i18n::tr("Вся модель и кэш на видеокарте, контекст 32К. Модель крошечная — занимает около \
             4 ГБ видеопамяти вместе с кэшем."),
            merge(
                json!({"mode": "manual", "ngl": 999, "n_cpu_moe": 0, "cpu_moe": false,
                       "use_rpc": false, "ctx": 32768, "flash_attn": "on",
                       "cache_k": "f16", "cache_v": "f16", "parallel": 1}),
                &qwen_sampling,
            ),
        ),
        preset(
            LLAMA,
            "qwen3-0.6b",
            bflink_i18n::tr("Qwen3-0.6B — только процессор"),
            bflink_i18n::tr("Видеокарта свободна для других задач; маленькая модель и на процессоре отвечает \
             достаточно быстро."),
            merge(
                json!({"mode": "manual", "ngl": 0, "use_rpc": false, "ctx": 8192,
                       "flash_attn": "auto", "threads": 6}),
                &qwen_sampling,
            ),
        ),
        preset(
            LLAMA,
            "gpt-oss-20b",
            bflink_i18n::tr("gpt-oss-20B — 12 ГБ видеокарта"),
            bflink_i18n::tr("Общие части и кэш на видеокарте, эксперты 4 первых слоёв — на процессоре: модель \
             (~11,5 ГБ) целиком в 12 ГБ не помещается. Если видеопамять занята другими \
             программами, нажмите «Подобрать автоматически»."),
            merge(
                json!({"mode": "manual", "ngl": 999, "n_cpu_moe": 4, "cpu_moe": false,
                       "use_rpc": false, "ctx": 16384, "flash_attn": "on",
                       "cache_k": "f16", "cache_v": "f16", "threads": 6}),
                &oss_sampling,
            ),
        ),
        preset(
            LLAMA,
            "gpt-oss-20b",
            bflink_i18n::tr("gpt-oss-20B — только процессор"),
            bflink_i18n::tr("Без видеокарты: модель MoE, на каждый токен работает лишь малая часть весов, \
             поэтому и на процессоре скорость терпимая. Нужно ~13 ГБ оперативной памяти."),
            merge(
                json!({"mode": "manual", "ngl": 0, "use_rpc": false, "ctx": 8192,
                       "flash_attn": "auto", "threads": 6, "threads_batch": 12}),
                &oss_sampling,
            ),
        ),
        preset(
            LLAMA,
            "",
            bflink_i18n::tr("Авто: llama.cpp решает сам (--fit)"),
            bflink_i18n::tr("llama.cpp при каждом запуске сам раскладывает модель по свободной видеопамяти, \
             оставляя 1 ГБ запаса. Надёжный выбор для любой модели."),
            json!({"mode": "auto", "fit_target": 1024, "flash_attn": "on"}),
        ),
        preset(
            LLAMA,
            "",
            bflink_i18n::tr("Экономия памяти"),
            bflink_i18n::tr("Короткий контекст 4К, сжатый кэш q8_0, маленькие пакеты: меньше всего видеопамяти \
             и ОЗУ. Подходит, когда параллельно работают игра или другие программы."),
            json!({"mode": "auto", "ctx": 4096, "cache_k": "q8_0", "cache_v": "q8_0",
                   "flash_attn": "on", "parallel": 1, "batch": 512, "ubatch": 256}),
        ),
        preset(
            LLAMA,
            "",
            bflink_i18n::tr("Длинный контекст"),
            bflink_i18n::tr("Контекст 32К для длинных документов и переписки, кэш сжат до q8_0, чтобы \
             поместился. Расположение модели llama.cpp подберёт сам."),
            json!({"mode": "auto", "ctx": 32768, "cache_k": "q8_0", "cache_v": "q8_0",
                   "flash_attn": "on", "parallel": 1}),
        ),
        preset(
            LLAMA,
            "",
            bflink_i18n::tr("Точные ответы (факты, код)"),
            bflink_i18n::tr("Меняет только выборку слов: низкая температура — ответы строже и предсказуемее."),
            json!({"temp": 0.2, "top_p": 0.9, "min_p": 0.05, "top_k": 40}),
        ),
        preset(
            LLAMA,
            "",
            bflink_i18n::tr("Творческий текст"),
            bflink_i18n::tr("Меняет только выборку слов: выше температура, лёгкий штраф за повторы — текст \
             разнообразнее."),
            json!({"temp": 1.0, "top_p": 0.95, "min_p": 0.05, "presence_penalty": 0.3}),
        ),
        preset(
            BFMOE,
            "qwen3-0.6b",
            bflink_i18n::tr("Qwen3-0.6B — bfmoe на видеокарте"),
            bflink_i18n::tr("Свой движок на видеокарте: контекст 8192 (предел bfmoe на карте)."),
            json!({"bfmoe_device": "cuda", "ctx": 8192, "threads": 6, "gpu_experts": -1}),
        ),
        preset(
            BFMOE,
            "gpt-oss-20b",
            bflink_i18n::tr("gpt-oss-20B — bfmoe, 12 ГБ видеокарта"),
            bflink_i18n::tr("bfmoe держит на карте столько слоёв экспертов, сколько поместится, остальное \
             считает процессор. Контекст 8192."),
            json!({"bfmoe_device": "auto", "ctx": 8192, "threads": 6, "gpu_experts": -1}),
        ),
        preset(
            BFMOE,
            "",
            bflink_i18n::tr("bfmoe — видеокарта"),
            bflink_i18n::tr("Быстрее всего, контекст не больше 8192."),
            json!({"bfmoe_device": "cuda", "ctx": 8192, "gpu_experts": -1}),
        ),
        preset(
            BFMOE,
            "",
            bflink_i18n::tr("bfmoe — только процессор"),
            bflink_i18n::tr("Медленнее, зато контекст любой и видеокарта свободна."),
            json!({"bfmoe_device": "cpu", "ctx": 16384, "threads": 6}),
        ),
    ]
}

/// Модель на диске глазами наборов.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalModel {
    pub path: String,
    pub family: Option<&'static str>,
    /// Какие движки её откроют.
    pub llama: bool,
    pub bfmoe: bool,
    /// `general.architecture` из заголовка (пусто — не прочитан).
    pub arch: String,
}

impl LocalModel {
    pub fn runs_on(&self, engine: &str) -> bool {
        match crate::runtimes::get(engine) {
            _ if engine == BFMOE => self.bfmoe,
            // у EXL3 модель — папка, у Strata — свой список: файлы GGUF им не подходят
            Some(r) if r.id == crate::runtimes::EXL3 || r.id == crate::strata::ENGINE => false,
            Some(r) if r.id == crate::runtimes::IK => {
                self.llama || r.archs.contains(&self.arch.as_str())
            }
            Some(r) => r.archs.contains(&self.arch.as_str()),
            None => self.llama,
        }
    }
}

/// Модель, к которой относится набор: своя (`model`), первая подходящая семейства или
/// `None` — набор общий.
pub fn target<'a>(p: &Preset, models: &'a [LocalModel]) -> Option<&'a LocalModel> {
    if !p.model.is_empty() {
        return models.iter().find(|m| m.path == p.model);
    }
    if p.family.is_empty() {
        return None;
    }
    models
        .iter()
        .find(|m| m.family == Some(p.family.as_str()) && m.runs_on(&p.engine))
}

/// Показывать ли набор при выбранном движке: движок совпадает, а модель набора есть на
/// диске и этим движком открывается.
pub fn available(p: &Preset, engine: &str, models: &[LocalModel]) -> bool {
    // наборы llama.cpp подходят и форку ik_llama.cpp: ключи те же
    let fits = p.engine == engine || (engine == crate::runtimes::IK && p.engine == LLAMA);
    if !fits {
        return false;
    }
    if p.model.is_empty() && p.family.is_empty() {
        return true;
    }
    target(p, models).is_some_and(|m| m.runs_on(engine))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{self, find, Val};

    fn model(path: &str, family: Option<&'static str>, bfmoe: bool) -> LocalModel {
        LocalModel {
            path: path.into(),
            family,
            llama: true,
            bfmoe,
            arch: "qwen3".into(),
        }
    }

    #[test]
    fn builtin_values_are_known_params_of_their_engine() {
        for p in builtin() {
            assert!(!p.note.is_empty(), "{}", p.name);
            for (id, v) in &p.values {
                let param = find(id).unwrap_or_else(|| panic!("{}: нет параметра {id}", p.name));
                assert!(
                    param.for_engine(&p.engine),
                    "{}: {id} не для {}",
                    p.name,
                    p.engine
                );
                let val = Val::from_json(v, param.kind)
                    .unwrap_or_else(|| panic!("{}: {id} неверного вида", p.name));
                assert_eq!(
                    val.clone().clamp(param.kind),
                    val,
                    "{}: {id} вне пределов",
                    p.name
                );
            }
        }
    }

    #[test]
    fn presets_are_filtered_by_local_models_and_engine() {
        let models = [
            model("q.gguf", Some("qwen3-0.6b"), true),
            model("oss.gguf", Some("gpt-oss-20b"), false),
        ];
        let names = |engine: &str| -> Vec<String> {
            builtin()
                .into_iter()
                .filter(|p| available(p, engine, &models))
                .map(|p| p.name)
                .collect()
        };
        let llama = names(LLAMA);
        assert!(llama.iter().any(|n| n.starts_with("gpt-oss-20B — 12")));
        assert!(llama.iter().any(|n| n == "Экономия памяти"));
        assert!(!llama.iter().any(|n| n.contains("bfmoe")));
        let own = names(BFMOE);
        assert!(own.iter().any(|n| n.starts_with("Qwen3-0.6B — bfmoe")));
        assert!(
            !own.iter().any(|n| n.starts_with("gpt-oss")),
            "bfmoe эту gpt-oss не откроет"
        );
        // без моделей на диске остаются только общие наборы
        assert!(builtin()
            .iter()
            .filter(|p| available(p, LLAMA, &[]))
            .all(|p| p.family.is_empty()));
    }

    #[test]
    fn applying_a_preset_changes_only_its_values() {
        let p = builtin()
            .into_iter()
            .find(|p| p.name == "Экономия памяти")
            .unwrap();
        let (mut l, mut pc) = Default::default();
        params::apply(&mut l, &mut pc, &p.values);
        assert_eq!((l.ctx, l.cache_k.as_str()), (4096, "q8_0"));
        assert_eq!(params::get(&l, &pc, "ubatch"), Val::Int(256));
        assert_eq!(l.threads, 6, "потоки набор не трогает");
    }
}
