//! Крошечные GGUF-модели со случайными весами: скачивать ничего не нужно.

use std::path::{Path, PathBuf};

pub const VOCAB: usize = 64;
pub const EMBD: usize = 64;
const FF: usize = 96;
const HEADS: usize = 4;
const KV_HEADS: usize = 2;
const HEAD_DIM: usize = 16;
const LAYERS: usize = 3;
pub const EXPERTS: usize = 6;
pub const EXPERTS_USED: usize = 2;

#[derive(Clone, Copy)]
pub struct Spec {
    pub name: &'static str,
    pub arch: &'static str,
    pub moe: bool,
    pub qk_norm: bool,
    pub qkv_bias: bool,
    /// Смещения экспертов у архитектуры, где они необязательны (у `gpt-oss` есть всегда).
    pub expert_bias: bool,
}

pub const DENSE: [Spec; 3] = [
    Spec {
        name: "llama",
        arch: "llama",
        moe: false,
        qk_norm: false,
        qkv_bias: false,
        expert_bias: false,
    },
    Spec {
        name: "qwen2",
        arch: "qwen2",
        moe: false,
        qk_norm: false,
        qkv_bias: true,
        expert_bias: false,
    },
    Spec {
        name: "qwen3",
        arch: "qwen3",
        moe: false,
        qk_norm: true,
        qkv_bias: false,
        expert_bias: false,
    },
];

#[allow(dead_code)]
pub const MOE: [Spec; 2] = [
    Spec {
        name: "qwen3moe",
        arch: "qwen3moe",
        moe: true,
        qk_norm: true,
        qkv_bias: false,
        expert_bias: false,
    },
    // Mixtral в GGUF — это архитектура llama с экспертами
    Spec {
        name: "mixtral",
        arch: "llama",
        moe: true,
        qk_norm: false,
        qkv_bias: false,
        expert_bias: false,
    },
];

/// `qwen3moe` со смещениями экспертов: на карте они идут мимо слитого ядра.
#[allow(dead_code)]
pub const MOE_BIAS: Spec = Spec {
    name: "qwen3moe-bias",
    arch: "qwen3moe",
    moe: true,
    qk_norm: true,
    qkv_bias: false,
    expert_bias: true,
};

/// `gpt-oss`: смещения, «стоки», окно на чётных слоях, YaRN. Второй вариант — эксперты MXFP4.
#[allow(dead_code)]
pub const GPT_OSS: [Spec; 2] = [
    Spec {
        name: "gpt-oss",
        arch: "gpt-oss",
        moe: true,
        qk_norm: false,
        qkv_bias: true,
        expert_bias: false,
    },
    Spec {
        name: "gpt-oss-mxfp4",
        arch: "gpt-oss",
        moe: true,
        qk_norm: false,
        qkv_bias: true,
        expert_bias: false,
    },
];

/// Меньше длины промпта, чтобы окно действительно обрезало.
pub const WINDOW: usize = 4;

/// Повторяемый генератор (xorshift): веса одинаковы от запуска к запуску.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
}

fn string(out: &mut Vec<u8>, v: &str) {
    out.extend((v.len() as u64).to_le_bytes());
    out.extend(v.as_bytes());
}

#[derive(Default)]
struct Kv {
    bytes: Vec<u8>,
    count: u64,
}

impl Kv {
    fn key(&mut self, key: &str, kind: u32) {
        string(&mut self.bytes, key);
        self.bytes.extend(kind.to_le_bytes());
        self.count += 1;
    }
    fn u32(&mut self, key: &str, v: usize) {
        self.key(key, 4);
        self.bytes.extend((v as u32).to_le_bytes());
    }
    fn f32(&mut self, key: &str, v: f32) {
        self.key(key, 6);
        self.bytes.extend(v.to_le_bytes());
    }
    fn str(&mut self, key: &str, v: &str) {
        self.key(key, 8);
        string(&mut self.bytes, v);
    }
    fn array(&mut self, key: &str, kind: u32, len: usize) {
        self.key(key, 9);
        self.bytes.extend(kind.to_le_bytes());
        self.bytes.extend((len as u64).to_le_bytes());
    }
}

/// Минимальный словарь SentencePiece: llama.cpp без токенизатора модель не откроет.
fn tokenizer(kv: &mut Kv) {
    kv.str("tokenizer.ggml.model", "llama");
    kv.array("tokenizer.ggml.tokens", 8, VOCAB);
    for i in 0..VOCAB {
        match i {
            0 => string(&mut kv.bytes, "<unk>"),
            1 => string(&mut kv.bytes, "<s>"),
            2 => string(&mut kv.bytes, "</s>"),
            _ => string(&mut kv.bytes, &format!("t{i}")),
        }
    }
    kv.array("tokenizer.ggml.scores", 6, VOCAB);
    for i in 0..VOCAB {
        kv.bytes.extend((-(i as f32)).to_le_bytes());
    }
    kv.array("tokenizer.ggml.token_type", 5, VOCAB);
    for i in 0..VOCAB {
        let kind: i32 = match i {
            0 => 2,
            1 | 2 => 3,
            _ => 1,
        };
        kv.bytes.extend(kind.to_le_bytes());
    }
    kv.u32("tokenizer.ggml.bos_token_id", 1);
    kv.u32("tokenizer.ggml.eos_token_id", 2);
    kv.u32("tokenizer.ggml.unknown_token_id", 0);
}

fn tensors(spec: Spec) -> Vec<(String, Vec<usize>, Vec<f32>)> {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut out = Vec::new();
    let mut push = |name: String, dims: Vec<usize>, scale: f32, shift: f32| {
        let n = dims.iter().product();
        let data = (0..n).map(|_| shift + scale * rng.next()).collect();
        out.push((name, dims, data));
    };
    push("token_embd.weight".into(), vec![EMBD, VOCAB], 0.5, 0.0);
    push("output_norm.weight".into(), vec![EMBD], 0.2, 1.0);
    push("output.weight".into(), vec![EMBD, VOCAB], 0.3, 0.0);
    let (q, kv) = (HEADS * HEAD_DIM, KV_HEADS * HEAD_DIM);
    for i in 0..LAYERS {
        let name = |part: &str| format!("blk.{i}.{part}");
        push(name("attn_norm.weight"), vec![EMBD], 0.2, 1.0);
        push(name("attn_q.weight"), vec![EMBD, q], 0.3, 0.0);
        push(name("attn_k.weight"), vec![EMBD, kv], 0.3, 0.0);
        push(name("attn_v.weight"), vec![EMBD, kv], 0.3, 0.0);
        push(name("attn_output.weight"), vec![q, EMBD], 0.3, 0.0);
        if spec.qkv_bias {
            push(name("attn_q.bias"), vec![q], 0.3, 0.0);
            push(name("attn_k.bias"), vec![kv], 0.3, 0.0);
            push(name("attn_v.bias"), vec![kv], 0.3, 0.0);
        }
        if spec.qk_norm {
            push(name("attn_q_norm.weight"), vec![HEAD_DIM], 0.2, 1.0);
            push(name("attn_k_norm.weight"), vec![HEAD_DIM], 0.2, 1.0);
        }
        let oss = spec.arch == "gpt-oss";
        let norm = if oss {
            "post_attention_norm.weight"
        } else {
            "ffn_norm.weight"
        };
        push(name(norm), vec![EMBD], 0.2, 1.0);
        if oss {
            push(name("attn_output.bias"), vec![EMBD], 0.3, 0.0);
            push(name("attn_sinks.weight"), vec![HEADS], 1.0, 1.0);
            push(name("ffn_gate_inp.bias"), vec![EXPERTS], 0.6, 0.0);
        }
        if oss || spec.expert_bias {
            push(name("ffn_gate_exps.bias"), vec![FF, EXPERTS], 0.3, 0.0);
            push(name("ffn_up_exps.bias"), vec![FF, EXPERTS], 0.3, 0.0);
            push(name("ffn_down_exps.bias"), vec![EMBD, EXPERTS], 0.3, 0.0);
        }
        if spec.moe {
            push(name("ffn_gate_inp.weight"), vec![EMBD, EXPERTS], 0.6, 0.0);
            push(
                name("ffn_gate_exps.weight"),
                vec![EMBD, FF, EXPERTS],
                0.3,
                0.0,
            );
            push(
                name("ffn_up_exps.weight"),
                vec![EMBD, FF, EXPERTS],
                0.3,
                0.0,
            );
            push(
                name("ffn_down_exps.weight"),
                vec![FF, EMBD, EXPERTS],
                0.3,
                0.0,
            );
        } else {
            push(name("ffn_gate.weight"), vec![EMBD, FF], 0.3, 0.0);
            push(name("ffn_up.weight"), vec![EMBD, FF], 0.3, 0.0);
            push(name("ffn_down.weight"), vec![FF, EMBD], 0.3, 0.0);
        }
    }
    out
}

/// Блоки MXFP4 из случайных чисел: полубайты любые, масштаб `2^-6` или `2^-5`.
fn mxfp4_blocks(noise: &[f32]) -> Vec<u8> {
    let byte = |v: f32| ((v + 10.0) * 7919.0) as u32 as u8;
    noise
        .chunks(32)
        .flat_map(|block| {
            let mut out = [0u8; 17];
            out[0] = 122 + byte(block[0]) % 2;
            for (o, &v) in out[1..].iter_mut().zip(&block[1..]) {
                *o = byte(v);
            }
            out
        })
        .collect()
}

/// Пишет модель F32 в `dir` и возвращает путь.
pub fn write_model(dir: &Path, spec: Spec) -> PathBuf {
    write_model_with(dir, spec, &[])
}

/// То же с лишними тензорами (имя и форма), которых движок не знает.
#[allow(dead_code)]
pub fn write_model_with(dir: &Path, spec: Spec, extra: &[(&str, &[usize])]) -> PathBuf {
    let a = spec.arch;
    let mut kv = Kv::default();
    kv.str("general.architecture", a);
    kv.str("general.name", spec.name);
    kv.u32(&format!("{a}.vocab_size"), VOCAB);
    kv.u32(&format!("{a}.context_length"), 256);
    kv.u32(&format!("{a}.embedding_length"), EMBD);
    kv.u32(&format!("{a}.block_count"), LAYERS);
    kv.u32(&format!("{a}.feed_forward_length"), FF);
    kv.u32(&format!("{a}.attention.head_count"), HEADS);
    kv.u32(&format!("{a}.attention.head_count_kv"), KV_HEADS);
    kv.u32(&format!("{a}.attention.key_length"), HEAD_DIM);
    kv.u32(&format!("{a}.attention.value_length"), HEAD_DIM);
    kv.f32(&format!("{a}.attention.layer_norm_rms_epsilon"), 1e-5);
    kv.u32(&format!("{a}.rope.dimension_count"), HEAD_DIM);
    kv.f32(&format!("{a}.rope.freq_base"), 10_000.0);
    if spec.moe {
        kv.u32(&format!("{a}.expert_count"), EXPERTS);
        kv.u32(&format!("{a}.expert_used_count"), EXPERTS_USED);
        kv.u32(&format!("{a}.expert_feed_forward_length"), FF);
    }
    if a == "gpt-oss" {
        kv.str("gpt-oss.rope.scaling.type", "yarn");
        kv.f32("gpt-oss.rope.scaling.factor", 8.0);
        kv.u32("gpt-oss.rope.scaling.original_context_length", 64);
        kv.f32("gpt-oss.rope.scaling.yarn_beta_fast", 32.0);
        kv.f32("gpt-oss.rope.scaling.yarn_beta_slow", 1.0);
        kv.u32("gpt-oss.attention.sliding_window", WINDOW);
    }
    tokenizer(&mut kv);

    let mut tensors = tensors(spec);
    for (name, dims) in extra {
        let n = dims.iter().product();
        tensors.push((name.to_string(), dims.to_vec(), vec![0.5; n]));
    }
    let mut file = b"GGUF".to_vec();
    file.extend(3u32.to_le_bytes());
    file.extend((tensors.len() as u64).to_le_bytes());
    file.extend(kv.count.to_le_bytes());
    file.extend(kv.bytes);
    let mut data = Vec::new();
    for (name, dims, values) in &tensors {
        data.resize(data.len().div_ceil(32) * 32, 0);
        string(&mut file, name);
        file.extend((dims.len() as u32).to_le_bytes());
        for d in dims {
            file.extend((*d as u64).to_le_bytes());
        }
        // веса экспертов во втором варианте gpt-oss — случайные блоки MXFP4
        let mxfp4 = spec.name.ends_with("mxfp4") && name.ends_with("_exps.weight");
        file.extend(if mxfp4 { 39u32 } else { 0 }.to_le_bytes());
        file.extend((data.len() as u64).to_le_bytes());
        if mxfp4 {
            data.extend(mxfp4_blocks(values));
        } else {
            data.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        }
    }
    file.resize(file.len().div_ceil(32) * 32, 0);
    file.extend(data);
    let path = dir.join(format!("{}.gguf", spec.name));
    std::fs::write(&path, file).expect("не записать модель");
    path
}
