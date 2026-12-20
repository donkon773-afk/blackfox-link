//! Постоянный ключ устройства этого ПК для BlackFox Link.
//!
//! Пара X25519 лежит в `%APPDATA%\BlackFoxLink\device.bin` (или `BFLINK_HOME`), зашифрованная
//! DPAPI текущей учётной записи (`bf_core::vault`), — не в `terminal.json`. Открытый ключ —
//! «код этого ПК»: его показывает Link, его же видит человек у машины при сопряжении.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bflink_core::paths;

/// Закрытый и открытый ключ X25519.
pub type Secret = (Vec<u8>, Vec<u8>);

const LABEL: &[u8] = b"BlackFox Link/device/1";

pub fn path() -> PathBuf {
    paths::home_dir().join("device.bin")
}

/// Ключ из файла; нет файла — создаётся и сохраняется.
pub fn load_or_create(path: &Path) -> Result<Secret, String> {
    match bf_core::vault::load::<Secret>(path, LABEL).map_err(|e| e.to_string())? {
        Some(s) if s.0.len() == 32 && s.1.len() == 32 => Ok(s),
        Some(_) => Err(bflink_i18n::trs(format!("Повреждён ключ этого ПК: {}", path.display()))),
        None => {
            let s = bf_core::wire::generate().map_err(|e| e.to_string())?;
            bf_core::vault::save(path, LABEL, &s).map_err(|e| e.to_string())?;
            Ok(s)
        }
    }
}

static THIS_PC: Mutex<Option<Secret>> = Mutex::new(None);

/// Ключ этого ПК (читается один раз за запуск; создаётся при первом обращении).
pub fn this_pc() -> Result<Secret, String> {
    let mut cached = THIS_PC.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = cached.as_ref() {
        return Ok(s.clone());
    }
    let s = load_or_create(&path())?;
    *cached = Some(s.clone());
    Ok(s)
}

/// Код устройства по ключу.
pub fn code(secret: &Secret) -> String {
    bf_core::wire::code(&secret.1)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn key_is_created_once_and_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("device.bin");
        let a = load_or_create(&p).unwrap();
        assert_eq!(load_or_create(&p).unwrap(), a, "код устройства постоянный");
        let raw = std::fs::read(&p).unwrap();
        assert!(
            !raw.windows(32).any(|w| w == a.0.as_slice()),
            "ключ зашифрован"
        );
        assert_eq!(bf_core::wire::decode(&code(&a)).unwrap().to_vec(), a.1);
    }
}
