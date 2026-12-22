//! Программы BlackFox как одно целое: каждая описана манифестом `blackfox.app.v1`, и любая
//! из них (Link, пульт Multi-Harness, трей) одинаково видит, что запущено, и умеет открыть
//! остальные.
//!
//! Манифесты лежат в `%APPDATA%\BlackFox\ecosystem\apps\<id>.json` (папку `ecosystem` можно
//! заменить переменной `BLACKFOX_ECOSYSTEM`). Снаружи принимается только `id`: путь и
//! аргументы берутся из манифеста владельца. Останавливать чужие программы крейт не умеет.
//!
//! Тот же формат читает `hub/apps.py` в Multi-Harness; общие примеры — `tests/fixtures/app-v1.json`.

pub mod discover;
pub mod launch;
mod lnk;
pub mod manifest;
pub mod mcp;
pub mod probe;
mod win;

pub use launch::{LaunchError, launch};
pub use manifest::{Loaded, Manifest, apps_dir, load_dir};
pub use probe::{AppState, Refusal, Snapshot, Status, refusal};
