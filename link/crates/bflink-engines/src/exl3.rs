//! Поиск моделей EXL3 (для ExLlamaV3 / TabbyAPI) в папках моделей.
//!
//! Модель EXL3 — это папка, а не файл: `config.json` с `quantization_config.quant_method =
//! "exl3"` и файлы `*.safetensors`. Обычные модели Hugging Face (без квантования EXL3) и
//! GGUF сюда не попадают.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Глубже не ищем: модели лежат в `папка/автор/модель` или ближе.
const MAX_DEPTH: u32 = 5;
const MAX_FOUND: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct Exl3Model {
    /// Папка модели — её и нужно передать в параметр `exl3_dir`.
    pub dir: PathBuf,
    /// Сумма размеров `*.safetensors`.
    pub size_bytes: u64,
    /// Средние биты на вес из `quantization_config.bits`, если указаны.
    pub bits: Option<f64>,
    /// `model_type` из `config.json` (например `qwen3`).
    pub arch: String,
}

impl Exl3Model {
    pub fn name(&self) -> String {
        self.dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Сведения о квантовании EXL3: из `config.json`, а у старых сборок — из
/// `quantization_config.json` рядом.
fn exl3_quant(dir: &Path) -> Option<(Value, Value)> {
    let read = |name: &str| -> Option<Value> {
        let text = std::fs::read_to_string(dir.join(name)).ok()?;
        serde_json::from_str(&text).ok()
    };
    let config = read("config.json")?;
    let is_exl3 = |q: &Value| {
        q["quant_method"]
            .as_str()
            .is_some_and(|m| m.eq_ignore_ascii_case("exl3"))
    };
    let quant = [
        config["quantization_config"].clone(),
        read("quantization_config.json").unwrap_or(Value::Null),
    ]
    .into_iter()
    .find(is_exl3)?;
    Some((config, quant))
}

/// Модель EXL3 в этой папке, если она там есть.
pub fn read_dir(dir: &Path) -> Option<Exl3Model> {
    let (config, quant) = exl3_quant(dir)?;
    let size_bytes: u64 = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .ends_with(".safetensors")
        })
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .sum();
    if size_bytes == 0 {
        return None;
    }
    Some(Exl3Model {
        dir: dir.to_path_buf(),
        size_bytes,
        bits: quant["bits"].as_f64(),
        arch: config["model_type"].as_str().unwrap_or("").to_string(),
    })
}

/// Все модели EXL3 в папках моделей, крупные первыми.
pub fn scan(dirs: &[String]) -> Vec<Exl3Model> {
    let mut found = Vec::new();
    for d in dirs {
        walk(Path::new(d), 0, &mut found);
    }
    found.sort_by_key(|m| std::cmp::Reverse(m.size_bytes));
    found.dedup_by(|a, b| a.dir == b.dir);
    found
}

fn walk(dir: &Path, depth: u32, found: &mut Vec<Exl3Model>) {
    if found.len() >= MAX_FOUND {
        return;
    }
    if let Some(m) = read_dir(dir) {
        found.push(m);
        return;
    }
    if depth >= MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let hidden = e.file_name().to_string_lossy().starts_with('.');
        if !hidden && e.file_type().is_ok_and(|t| t.is_dir()) {
            walk(&e.path(), depth + 1, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn model(dir: &Path, config: &str, weights: &[(&str, usize)]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("config.json"), config).unwrap();
        for (name, len) in weights {
            fs::write(dir.join(name), vec![0u8; *len]).unwrap();
        }
    }

    const EXL3: &str = r#"{"model_type":"qwen3",
        "quantization_config":{"quant_method":"exl3","version":"0.0.4","bits":4.0,"head_bits":6}}"#;

    #[test]
    fn finds_exl3_folders_and_skips_other_models() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        model(
            &r.join("turboderp").join("Qwen3-8B-exl3"),
            EXL3,
            &[
                ("model-00001-of-00002.safetensors", 300),
                ("model-00002-of-00002.safetensors", 200),
            ],
        );
        // обычная модель Hugging Face без EXL3
        model(
            &r.join("plain"),
            r#"{"model_type":"llama"}"#,
            &[("model.safetensors", 900)],
        );
        // GPTQ — тоже не EXL3
        model(
            &r.join("gptq"),
            r#"{"quantization_config":{"quant_method":"gptq"}}"#,
            &[("model.safetensors", 900)],
        );
        // EXL3 без весов (не докачана)
        model(&r.join("empty-exl3"), EXL3, &[]);
        // старая сборка: квантование в отдельном файле
        let old = r.join("old-exl3");
        model(&old, r#"{"model_type":"llama"}"#, &[("a.safetensors", 100)]);
        fs::write(
            old.join("quantization_config.json"),
            r#"{"quant_method":"EXL3","bits":3.5}"#,
        )
        .unwrap();

        let found = scan(&[r.to_string_lossy().into_owned()]);
        let names: Vec<String> = found.iter().map(Exl3Model::name).collect();
        assert_eq!(names, ["Qwen3-8B-exl3", "old-exl3"]);
        assert_eq!(found[0].size_bytes, 500);
        assert_eq!(
            (found[0].bits, found[0].arch.as_str()),
            (Some(4.0), "qwen3")
        );
        assert_eq!(found[1].bits, Some(3.5));
    }

    #[test]
    fn missing_folders_give_nothing() {
        assert!(scan(&["нет такой папки".into()]).is_empty());
        assert!(read_dir(Path::new("нет такой папки")).is_none());
    }
}
