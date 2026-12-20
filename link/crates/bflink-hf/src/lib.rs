//! Hugging Face: поиск GGUF-моделей, список файлов, докачка с проверкой sha256.
//!
//! Токен нужен только для закрытых моделей. Он хранится в отдельном `secrets.json`,
//! никуда не выводится и не уходит на чужие адреса при перенаправлениях.

mod client;
mod download;
pub mod secrets;

pub use client::{split_parts, HfClient, HfError, HfFile, HfModel};
pub use download::{target_path, Progress};
