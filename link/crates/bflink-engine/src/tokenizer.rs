//! Токенизатор из GGUF: байтовый BPE (`tokenizer.ggml.model = gpt2`, предразбиение `qwen2`
//! или `gpt-4o`).
//!
//! Другие семейства (SentencePiece, Llama 3) пока не поддержаны: сверять не с чем.
//! Правильность проверяется сравнением с `/tokenize` у llama-server (`tests/llama_oracle.rs`).

use std::collections::HashMap;
use std::path::Path;

use bflink_gguf::{GgufInfo, Value};
use regex::Regex;

use crate::EngineError;

/// Типы токенов в GGUF.
const CONTROL: u64 = 3;
const USER_DEFINED: u64 = 4;

/// Предразбиение qwen2. `\s+(?!\S)` из оригинала заменено проверкой в `split`.
const QWEN2: &str = r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+";

/// Предразбиение `o200k` (модели `gpt-oss`): слова делятся по смене регистра, числа по три цифры.
const O200K: &str = r"[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]*[\p{Ll}\p{Lm}\p{Lo}\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?|[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]+[\p{Ll}\p{Lm}\p{Lo}\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+";

/// Подходит ли предразбиение: имя из `tokenizer.ggml.pre` → регулярное выражение.
pub(crate) fn pattern(pre: &str) -> Option<&'static str> {
    match pre {
        "qwen2" => Some(QWEN2),
        "gpt-4o" => Some(O200K),
        _ => None,
    }
}

const ARRAYS: [&str; 3] = [
    "tokenizer.ggml.tokens",
    "tokenizer.ggml.token_type",
    "tokenizer.ggml.merges",
];

pub struct Tokenizer {
    tokens: Vec<String>,
    types: Vec<u64>,
    ids: HashMap<String, u32>,
    /// (левый, правый) → (очередь слияния, результат).
    merges: HashMap<(u32, u32), (u32, u32)>,
    /// Служебные токены, длинные впереди.
    special: Vec<(String, u32)>,
    pieces: Regex,
    byte_chars: [char; 256],
    char_bytes: HashMap<char, u8>,
    bos: Option<u32>,
    add_bos: bool,
    stop: Vec<u32>,
    harmony: bool,
}

/// Байты, записанные в словаре как есть; остальные получают символы начиная с U+0100.
fn byte_alphabet() -> [char; 256] {
    let mut next = 0x100;
    std::array::from_fn(|b| {
        if matches!(b, 33..=126 | 161..=172 | 174..=255) {
            char::from(b as u8)
        } else {
            next += 1;
            char::from_u32(next - 1).unwrap_or('?')
        }
    })
}

fn strings(info: &GgufInfo, key: &str) -> Result<Vec<String>, EngineError> {
    let items = info
        .arrays
        .get(key)
        .ok_or_else(|| EngineError::Unsupported(bflink_i18n::trs(format!("в модели нет {key}"))))?;
    Ok(items
        .iter()
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect())
}

impl Tokenizer {
    pub fn load(path: &Path) -> Result<(Self, GgufInfo), EngineError> {
        let info = bflink_gguf::read_file_with_arrays(path, &ARRAYS)?;
        Ok((Self::new(&info)?, info))
    }

    pub fn new(info: &GgufInfo) -> Result<Self, EngineError> {
        let meta = |key: &str| info.meta.get(key);
        let text = |key: &str| meta(key).and_then(Value::as_str).unwrap_or(bflink_i18n::tr("нет"));
        let (model, pre) = (text("tokenizer.ggml.model"), text("tokenizer.ggml.pre"));
        let Some(pattern) = pattern(pre).filter(|_| model == "gpt2") else {
            return Err(EngineError::Unsupported(bflink_i18n::trs(format!(
                "токенизатор {model}/{pre}: поддержаны семейства Qwen и gpt-oss"
            ))));
        };
        let harmony = pre == "gpt-4o";
        let tokens = strings(info, "tokenizer.ggml.tokens")?;
        let types: Vec<u64> = info
            .arrays
            .get("tokenizer.ggml.token_type")
            .map(|a| a.iter().map(|v| v.as_u64().unwrap_or(1)).collect())
            .unwrap_or_default();
        let ids: HashMap<String, u32> = tokens
            .iter()
            .enumerate()
            .map(|(i, t)| (t.clone(), i as u32))
            .collect();
        let merges = strings(info, "tokenizer.ggml.merges")?
            .iter()
            .enumerate()
            .filter_map(|(rank, line)| {
                let (a, b) = line.split_once(' ')?;
                let joined = *ids.get(&format!("{a}{b}"))?;
                Some(((*ids.get(a)?, *ids.get(b)?), (rank as u32, joined)))
            })
            .collect();
        let kind = |i: usize| types.get(i).copied().unwrap_or(1);
        let mut special: Vec<(String, u32)> = tokens
            .iter()
            .enumerate()
            .filter(|(i, t)| matches!(kind(*i), CONTROL | USER_DEFINED) && !t.is_empty())
            .map(|(i, t)| (t.clone(), i as u32))
            .collect();
        special.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.1.cmp(&b.1)));

        let byte_chars = byte_alphabet();
        let char_bytes = (0..=255u8)
            .map(|b| (byte_chars[usize::from(b)], b))
            .collect();
        let id_of = |key: &str| {
            meta(key)
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        };
        let mut stop: Vec<u32> = ["tokenizer.ggml.eos_token_id", "tokenizer.ggml.eot_token_id"]
            .into_iter()
            .filter_map(id_of)
            .chain(
                // `<|end|>` у `gpt-oss` концом ответа не является: после него идёт канал ответа
                ["<|im_end|>", "<|endoftext|>", "<|return|>", "<|call|>"]
                    .into_iter()
                    .filter_map(|t| ids.get(t).copied()),
            )
            .collect();
        stop.sort_unstable();
        stop.dedup();
        Ok(Self {
            bos: id_of("tokenizer.ggml.bos_token_id"),
            add_bos: meta("tokenizer.ggml.add_bos_token") == Some(&Value::Bool(true)),
            stop,
            harmony,
            pieces: Regex::new(pattern).map_err(|e| EngineError::Model(e.to_string()))?,
            tokens,
            types,
            ids,
            merges,
            special,
            byte_chars,
            char_bytes,
        })
    }

    /// Ответ размечен каналами Harmony (`gpt-oss`), а не тегами `<think>`.
    pub fn is_harmony(&self) -> bool {
        self.harmony
    }

    /// Метка разметки вида `<|…|>`, если токен — служебный.
    pub fn marker(&self, token: u32) -> Option<&str> {
        let special = matches!(
            self.types.get(token as usize),
            Some(&CONTROL) | Some(&USER_DEFINED)
        );
        self.tokens
            .get(token as usize)
            .map(String::as_str)
            .filter(|t| special && t.starts_with("<|") && t.ends_with("|>"))
    }

    /// Токены, после которых ответ закончен.
    pub fn is_stop(&self, token: u32) -> bool {
        self.stop.contains(&token)
    }

    /// Служебный токен (разметка диалога), в текст ответа не идёт.
    pub fn is_control(&self, token: u32) -> bool {
        self.types.get(token as usize) == Some(&CONTROL)
    }

    /// Текст в номера. `parse_special` — понимать ли `<|im_start|>` и прочую разметку.
    pub fn encode(&self, text: &str, parse_special: bool) -> Vec<u32> {
        let mut out = Vec::new();
        let special: Vec<&(String, u32)> = self
            .special
            .iter()
            .filter(|(_, id)| parse_special || !self.is_control(*id))
            .collect();
        let (mut plain_from, mut at) = (0, 0);
        while at < text.len() {
            let rest = &text[at..];
            match special.iter().find(|(t, _)| rest.starts_with(t.as_str())) {
                Some((t, id)) => {
                    self.split(&text[plain_from..at], &mut out);
                    out.push(*id);
                    at += t.len();
                    plain_from = at;
                }
                None => at += rest.chars().next().map_or(1, char::len_utf8),
            }
        }
        self.split(&text[plain_from..], &mut out);
        match self.bos {
            Some(bos) if self.add_bos && out.first() != Some(&bos) => out.insert(0, bos),
            _ => {}
        }
        out
    }

    /// Предразбиение обычного текста и BPE каждого куска.
    fn split(&self, text: &str, out: &mut Vec<u32>) {
        let mut at = 0;
        while let Some(found) = self.pieces.find_at(text, at) {
            let mut end = found.end();
            let piece = found.as_str();
            // `\s+(?!\S)`: перед словом последний пробел остаётся слову
            if piece.chars().all(char::is_whitespace)
                && !piece.ends_with(['\r', '\n'])
                && end < text.len()
            {
                let last = piece.chars().next_back().map_or(0, char::len_utf8);
                if piece.len() > last {
                    end -= last;
                }
            }
            self.bpe(&text[found.start()..end], out);
            at = end;
        }
    }

    fn bpe(&self, piece: &str, out: &mut Vec<u32>) {
        let mut symbols: Vec<u32> = piece
            .bytes()
            .filter_map(|b| {
                let c = self.byte_chars[usize::from(b)];
                self.ids.get(c.encode_utf8(&mut [0; 4]) as &str).copied()
            })
            .collect();
        // каждый раз сливается самая ранняя по списку пара
        while let Some((_, at, joined)) = symbols
            .windows(2)
            .enumerate()
            .filter_map(|(i, w)| {
                let &(rank, joined) = self.merges.get(&(w[0], w[1]))?;
                Some((rank, i, joined))
            })
            .min()
        {
            symbols[at] = joined;
            symbols.remove(at + 1);
        }
        out.extend(symbols);
    }

    /// Байты токена. Один токен может нести только часть буквы.
    pub fn bytes(&self, token: u32) -> Vec<u8> {
        let Some(text) = self.tokens.get(token as usize) else {
            return Vec::new();
        };
        if matches!(
            self.types.get(token as usize),
            Some(&CONTROL) | Some(&USER_DEFINED)
        ) {
            return text.as_bytes().to_vec();
        }
        let mut out = Vec::with_capacity(text.len());
        for c in text.chars() {
            match self.char_bytes.get(&c) {
                Some(&b) => out.push(b),
                None => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Tokenizer {
        let alphabet = byte_alphabet();
        let mut tokens: Vec<String> = alphabet.iter().map(char::to_string).collect();
        tokens.extend(["he", "ll", "hell", "<|im_end|>"].map(str::to_string));
        let mut types = vec![1u64; tokens.len()];
        types[259] = CONTROL;
        let mut info = GgufInfo::default();
        info.meta
            .insert("tokenizer.ggml.model".into(), Value::Str("gpt2".into()));
        info.meta
            .insert("tokenizer.ggml.pre".into(), Value::Str("qwen2".into()));
        let text = |v: Vec<String>| v.into_iter().map(Value::Str).collect();
        info.arrays
            .insert("tokenizer.ggml.tokens".into(), text(tokens));
        info.arrays.insert(
            "tokenizer.ggml.token_type".into(),
            types.into_iter().map(Value::U).collect(),
        );
        info.arrays.insert(
            "tokenizer.ggml.merges".into(),
            text(vec!["h e".into(), "l l".into(), "he ll".into()]),
        );
        Tokenizer::new(&info).unwrap()
    }

    #[test]
    fn merges_follow_rank_and_special_tokens_are_kept_whole() {
        let t = tiny();
        // номер буквы в тестовом словаре равен её байту
        let o = u32::from(b'o');
        assert_eq!(t.encode("hello<|im_end|>", true), [258, o, 259]);
        // без разбора разметки это обычный текст
        assert!(!t.encode("<|im_end|>", false).contains(&259));
        assert!(t.is_stop(259));
    }

    #[test]
    fn bytes_of_tokens_give_the_text_back() {
        let t = tiny();
        let text = "Привет,  мир!\n\tдва  пробела ";
        let bytes: Vec<u8> = t
            .encode(text, true)
            .into_iter()
            .flat_map(|id| t.bytes(id))
            .collect();
        assert_eq!(String::from_utf8(bytes).unwrap(), text);
    }
}
