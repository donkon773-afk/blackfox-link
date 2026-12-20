//! Загрузчик отказывает на файлах, которые иначе дали бы неверный результат.

mod common;

use bflink_engine::Model;
use common::{write_model, write_model_with, DENSE, EMBD};

fn error(path: &std::path::Path) -> String {
    match Model::load(path, 1 << 30) {
        Ok(_) => panic!("модель загрузилась"),
        Err(e) => e.to_string(),
    }
}

/// Позиция первого вхождения `what` в `file`.
fn find(file: &[u8], what: &[u8]) -> usize {
    file.windows(what.len())
        .position(|w| w == what)
        .expect("нет в файле")
}

#[test]
fn unknown_tensor_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_model_with(dir.path(), DENSE[0], &[("blk.0.ffn_down.bias", &[EMBD])]);
    assert!(error(&path).contains("blk.0.ffn_down.bias"));
}

#[test]
fn zero_rope_base_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_model(dir.path(), DENSE[0]);
    let mut file = std::fs::read(&path).unwrap();
    // ключ, тип (4 байта), значение f32
    let at = find(&file, b"llama.rope.freq_base") + "llama.rope.freq_base".len() + 4;
    file[at..at + 4].copy_from_slice(&0f32.to_le_bytes());
    std::fs::write(&path, file).unwrap();
    assert!(error(&path).contains("RoPE"));
}

#[test]
fn tensor_offset_past_the_end_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_model(dir.path(), DENSE[0]);
    let mut file = std::fs::read(&path).unwrap();
    // имя, число измерений (4), два измерения (16), тип (4), смещение (8)
    let at = find(&file, b"token_embd.weight") + "token_embd.weight".len() + 4 + 16 + 4;
    file[at..at + 8].copy_from_slice(&(u64::MAX - 64).to_le_bytes());
    std::fs::write(&path, file).unwrap();
    assert!(error(&path).contains("token_embd.weight"));
}

#[test]
fn overlapping_tensors_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_model(dir.path(), DENSE[0]);
    let mut file = std::fs::read(&path).unwrap();
    let at = find(&file, b"output_norm.weight") + "output_norm.weight".len() + 4 + 8 + 4;
    file[at..at + 8].copy_from_slice(&0u64.to_le_bytes());
    std::fs::write(&path, file).unwrap();
    assert!(error(&path).contains("пересекаются"));
}
