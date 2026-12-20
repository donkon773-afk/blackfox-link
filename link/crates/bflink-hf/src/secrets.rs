use std::io;
use std::path::Path;

use serde_json::{Map, Value};

const KEY: &str = "hf_token";

pub fn load_token(path: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    v[KEY]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// Пустой токен удаляет запись.
pub fn save_token(path: &Path, token: &str) -> io::Result<()> {
    let mut map: Map<String, Value> = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if token.trim().is_empty() {
        map.remove(KEY);
    } else {
        map.insert(KEY.into(), token.trim().into());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(&map)?)
}
