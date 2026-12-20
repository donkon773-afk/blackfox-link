//! Загрузка весов из GGUF в память. Матрицы остаются в формате файла.

use std::fs::File;
use std::path::Path;

use bflink_gguf::{type_name, GgufInfo, TensorInfo, Value};

use crate::mapped::Bytes;
use crate::tensor::{byte_size, dequantize, Mat};
use crate::EngineError;

#[derive(Debug, Clone)]
pub struct Config {
    pub arch: String,
    pub n_layers: usize,
    pub n_embd: usize,
    pub n_head: usize,
    pub n_kv_head: usize,
    pub head_dim: usize,
    pub rope_dim: usize,
    pub rope_freq_base: f32,
    /// Пары RoPE: соседние числа (`llama`) или половины вектора (семейство Qwen).
    pub rope_neox: bool,
    pub rms_eps: f32,
    pub n_expert: usize,
    pub n_expert_used: usize,
    pub n_vocab: usize,
    /// Окно внимания на чётных слоях, 0 — нет (`gpt-oss`).
    pub sliding_window: usize,
    pub yarn: Option<Yarn>,
    /// Активация экспертов `gpt-oss` вместо `silu(gate) * up`.
    pub swiglu_oai: bool,
}

/// Растяжение RoPE на длинный контекст.
#[derive(Debug, Clone, Copy)]
pub struct Yarn {
    pub freq_scale: f32,
    pub original_context: usize,
    pub beta_fast: f32,
    pub beta_slow: f32,
    pub attn_factor: f32,
}

pub(crate) struct Ffn {
    pub gate: Mat,
    pub up: Mat,
    pub down: Mat,
    pub gate_bias: Option<Vec<f32>>,
    pub up_bias: Option<Vec<f32>>,
    pub down_bias: Option<Vec<f32>>,
}

pub(crate) enum Block {
    Dense(Ffn),
    Moe {
        router: Mat,
        router_bias: Option<Vec<f32>>,
        experts: Vec<Ffn>,
    },
}

pub(crate) struct Layer {
    pub attn_norm: Vec<f32>,
    pub q: Mat,
    pub k: Mat,
    pub v: Mat,
    pub o: Mat,
    pub o_bias: Option<Vec<f32>>,
    /// По числу на голову (`gpt-oss`).
    pub sinks: Option<Vec<f32>>,
    pub window: Option<usize>,
    pub q_bias: Option<Vec<f32>>,
    pub k_bias: Option<Vec<f32>>,
    pub v_bias: Option<Vec<f32>>,
    pub q_norm: Option<Vec<f32>>,
    pub k_norm: Option<Vec<f32>>,
    pub ffn_norm: Vec<f32>,
    pub ffn: Block,
}

pub struct Model {
    pub config: Config,
    /// Сколько байт занимают веса в формате файла.
    bytes: u64,
    /// Отпечаток файла: координатор и воркер кластера сверяют, что модель одна.
    fingerprint: u64,
    pub(crate) token_embd: Mat,
    pub(crate) layers: Vec<Layer>,
    pub(crate) output_norm: Vec<f32>,
    /// `None` — выходная матрица общая с таблицей эмбеддингов.
    pub(crate) output: Option<Mat>,
}

pub const ARCHITECTURES: &[&str] = &["llama", "qwen2", "qwen3", "qwen3moe", "gpt-oss"];

struct Loader {
    file: Bytes,
    info: GgufInfo,
    /// Прочитанные тензоры: остальные модель не использует, и загрузка отказывает.
    used: std::cell::RefCell<std::collections::HashSet<String>>,
}

impl Loader {
    fn find(&self, name: &str) -> Option<&TensorInfo> {
        self.info.tensors.iter().find(|t| t.name == name)
    }

    fn read(&self, name: &str) -> Result<(Vec<u64>, u32, Bytes), EngineError> {
        let t = self
            .find(name)
            .ok_or_else(|| EngineError::Model(bflink_i18n::trs(format!("нет тензора {name}"))))?;
        let (dims, ty, offset, n) = (t.dims.clone(), t.ggml_type, t.offset, t.n_elements());
        let size = byte_size(ty, n).ok_or_else(|| {
            EngineError::Unsupported(bflink_i18n::trs(format!("тип весов {} ({ty}) у {name}", type_name(ty))))
        })?;
        self.used.borrow_mut().insert(name.to_string());
        let start = self.info.data_start.checked_add(offset);
        let range = start
            .zip(start.and_then(|s| s.checked_add(size)))
            .and_then(|(from, to)| usize::try_from(from).ok().zip(usize::try_from(to).ok()));
        let raw = range
            .and_then(|(from, to)| self.file.slice(from..to))
            .ok_or_else(|| EngineError::Model(bflink_i18n::trs(format!("файл обрывается на тензоре {name}"))))?;
        Ok((dims, ty, raw))
    }

    fn matrix(&self, name: &str, cols: usize, rows: usize) -> Result<Mat, EngineError> {
        let (dims, ty, raw) = self.read(name)?;
        if dims != [cols as u64, rows as u64] {
            return Err(shape(name, &dims));
        }
        Mat::from_bytes(ty, cols, rows, raw).ok_or_else(|| shape(name, &dims))
    }

    fn vector(&self, name: &str, len: usize) -> Result<Vec<f32>, EngineError> {
        let (dims, ty, raw) = self.read(name)?;
        if dims != [len as u64] {
            return Err(shape(name, &dims));
        }
        Ok(dequantize(ty, &raw))
    }

    fn optional(&self, name: &str, len: usize) -> Result<Option<Vec<f32>>, EngineError> {
        if self.find(name).is_none() {
            return Ok(None);
        }
        self.vector(name, len).map(Some)
    }

    /// Тензор `[cols, rows, n_expert]` → матрица на каждого эксперта.
    fn experts(
        &self,
        name: &str,
        cols: usize,
        rows: usize,
        n: usize,
    ) -> Result<Vec<Mat>, EngineError> {
        let (dims, ty, raw) = self.read(name)?;
        if dims != [cols as u64, rows as u64, n as u64] {
            return Err(shape(name, &dims));
        }
        let size = raw.len() / n;
        (0..n)
            .map(|e| {
                raw.slice(e * size..(e + 1) * size)
                    .and_then(|c| Mat::from_bytes(ty, cols, rows, c))
                    .ok_or_else(|| shape(name, &dims))
            })
            .collect()
    }

    /// Тензор `[len, n_expert]` → смещение на каждого эксперта.
    fn expert_bias(
        &self,
        name: &str,
        len: usize,
        n: usize,
    ) -> Result<Vec<Option<Vec<f32>>>, EngineError> {
        if self.find(name).is_none() {
            return Ok(vec![None; n]);
        }
        let (dims, ty, raw) = self.read(name)?;
        if dims != [len as u64, n as u64] {
            return Err(shape(name, &dims));
        }
        let values = dequantize(ty, &raw);
        Ok(values.chunks(len).map(|c| Some(c.to_vec())).collect())
    }
}

/// Данные каждого тензора лежат внутри файла и не пересекаются с другими.
fn check_layout(info: &GgufInfo, file_len: u64) -> Result<(), EngineError> {
    let mut ranges = Vec::with_capacity(info.tensors.len());
    for t in &info.tensors {
        // размер неизвестного типа проверит чтение (и откажет)
        let Some(size) = byte_size(t.ggml_type, t.n_elements()) else {
            continue;
        };
        let start = info.data_start.checked_add(t.offset);
        let end = start.and_then(|s| s.checked_add(size));
        match start.zip(end) {
            Some((start, end)) if end <= file_len => ranges.push((start, end, &t.name)),
            _ => {
                return Err(EngineError::Model(bflink_i18n::trs(format!(
                    "тензор {} выходит за конец файла",
                    t.name
                ))));
            }
        }
    }
    ranges.sort_unstable();
    if let Some(w) = ranges.windows(2).find(|w| w[0].1 > w[1].0) {
        return Err(EngineError::Model(bflink_i18n::trs(format!(
            "данные тензоров {} и {} пересекаются",
            w[0].2, w[1].2
        ))));
    }
    Ok(())
}

/// FNV-1a по архитектуре, таблице тензоров (имя, тип, форма, смещение) и длине файла.
fn fingerprint(info: &GgufInfo, file_len: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    eat(info.arch().as_bytes());
    eat(&file_len.to_le_bytes());
    for t in &info.tensors {
        eat(t.name.as_bytes());
        eat(&t.ggml_type.to_le_bytes());
        for d in &t.dims {
            eat(&d.to_le_bytes());
        }
        eat(&t.offset.to_le_bytes());
    }
    h
}

fn shape(name: &str, dims: &[u64]) -> EngineError {
    EngineError::Model(bflink_i18n::trs(format!("неожиданная форма тензора {name}: {dims:?}")))
}

impl Model {
    pub(crate) fn weight_bytes(&self) -> usize {
        self.bytes as usize
    }

    /// `memory_limit` — сколько байт разрешено занять распакованными весами.
    pub fn load(path: &Path, memory_limit: u64) -> Result<Self, EngineError> {
        let info = bflink_gguf::read_file(path)?;
        let arch = info.arch().to_string();
        if !ARCHITECTURES.contains(&arch.as_str()) {
            return Err(EngineError::Unsupported(bflink_i18n::trs(format!(
                "архитектура «{arch}» (поддерживаются: {})",
                ARCHITECTURES.join(", ")
            ))));
        }
        // веса остаются сжатыми; тип, который не умеем читать, отсеется при загрузке тензора
        let needed: u64 = info
            .tensors
            .iter()
            .map(|t| byte_size(t.ggml_type, t.n_elements()).unwrap_or(0))
            .fold(0u64, u64::saturating_add);
        if needed > memory_limit {
            return Err(EngineError::Unsupported(bflink_i18n::trs(format!(
                "модель займёт {:.1} ГБ, разрешено {:.1} ГБ",
                needed as f64 / 1e9,
                memory_limit as f64 / 1e9
            ))));
        }

        let key = |name: &str| info.meta.get(&format!("{arch}.{name}"));
        let int = |name: &str| key(name).and_then(Value::as_u64).map(|v| v as usize);
        let need = |name: &str| {
            int(name)
                .filter(|&v| v > 0)
                .ok_or_else(|| EngineError::Model(bflink_i18n::trs(format!("нет параметра {arch}.{name}"))))
        };
        let float = |name: &str, default: f32| match key(name) {
            Some(Value::F(v)) => *v as f32,
            _ => default,
        };
        let n_embd = need("embedding_length")?;
        let n_head = need("attention.head_count")?;
        let n_kv_head = int("attention.head_count_kv").unwrap_or(n_head);
        let head_dim = int("attention.key_length").unwrap_or(n_embd / n_head);
        let n_ff = need("feed_forward_length")?;
        // у экспертов может быть своя ширина, отличная от плотной сети
        let n_ff_exp = int("expert_feed_forward_length")
            .filter(|&v| v > 0)
            .unwrap_or(n_ff);
        let token_embd_dims = info
            .tensors
            .iter()
            .find(|t| t.name == "token_embd.weight")
            .map(|t| t.dims.clone())
            .ok_or_else(|| EngineError::Model(bflink_i18n::tr("нет тензора token_embd.weight").into()))?;
        let gpt_oss = arch == "gpt-oss";
        let yarn = match key("rope.scaling.type").and_then(Value::as_str) {
            Some("yarn") if gpt_oss => Some(Yarn {
                freq_scale: 1.0 / float("rope.scaling.factor", 1.0),
                original_context: need("rope.scaling.original_context_length")?,
                beta_fast: float("rope.scaling.yarn_beta_fast", 32.0),
                beta_slow: float("rope.scaling.yarn_beta_slow", 1.0),
                attn_factor: float("rope.scaling.attn_factor", 1.0),
            }),
            _ => None,
        };
        let config = Config {
            sliding_window: if gpt_oss {
                int("attention.sliding_window").unwrap_or(0)
            } else {
                0
            },
            yarn,
            swiglu_oai: gpt_oss,
            n_layers: need("block_count")?,
            n_embd,
            n_head,
            n_kv_head,
            head_dim,
            rope_dim: int("rope.dimension_count").unwrap_or(head_dim),
            rope_freq_base: float("rope.freq_base", 10_000.0),
            rope_neox: arch != "llama",
            rms_eps: float("attention.layer_norm_rms_epsilon", 1e-5),
            n_expert: int("expert_count").unwrap_or(0),
            n_expert_used: int("expert_used_count").unwrap_or(0),
            n_vocab: token_embd_dims.get(1).copied().unwrap_or(0) as usize,
            arch,
        };
        let positive = |v: f32| v.is_finite() && v > 0.0;
        let rope_ok = positive(config.rope_freq_base)
            && positive(config.rms_eps)
            && config.yarn.is_none_or(|y| {
                positive(y.freq_scale)
                    && y.beta_fast.is_finite()
                    && y.beta_slow.is_finite()
                    && positive(y.attn_factor)
            });
        if !rope_ok {
            return Err(EngineError::Model(
                bflink_i18n::tr("неверные параметры RoPE или нормализации").into(),
            ));
        }
        if n_kv_head == 0
            || !n_head.is_multiple_of(n_kv_head)
            || head_dim == 0
            || config.rope_dim > head_dim
            || config.n_vocab == 0
        {
            return Err(EngineError::Model(bflink_i18n::tr("несогласованные параметры").into()));
        }
        let known = gpt_oss && (yarn.is_some() || !info.meta.keys().any(|k| k.contains("scaling")));
        if let Some(other) = info
            .meta
            .keys()
            .filter(|_| !known)
            .find(|k| k.contains("rope.scaling") || k.contains("sliding_window"))
        {
            return Err(EngineError::Unsupported(bflink_i18n::trs(format!("параметр {other}"))));
        }

        let file = Bytes::file(&File::open(path)?)?;
        check_layout(&info, file.len() as u64)?;
        let fingerprint = fingerprint(&info, file.len() as u64);
        let l = Loader {
            file,
            info,
            used: Default::default(),
        };
        let token_embd = l.matrix("token_embd.weight", n_embd, config.n_vocab)?;
        let output_norm = l.vector("output_norm.weight", n_embd)?;
        let output = if l.find("output.weight").is_some() {
            Some(l.matrix("output.weight", n_embd, config.n_vocab)?)
        } else {
            None
        };
        let mut layers = Vec::with_capacity(config.n_layers);
        for i in 0..config.n_layers {
            let name = |part: &str| format!("blk.{i}.{part}");
            let q_dim = n_head * head_dim;
            let kv_dim = n_kv_head * head_dim;
            let moe = l.find(&name("ffn_gate_inp.weight")).is_some();
            let ffn = if moe {
                let n = config.n_expert;
                if n == 0 || config.n_expert_used == 0 || config.n_expert_used > n {
                    return Err(EngineError::Model(bflink_i18n::tr("неверное число экспертов").into()));
                }
                let router = l.matrix(&name("ffn_gate_inp.weight"), n_embd, n)?;
                let gate = l.experts(&name("ffn_gate_exps.weight"), n_embd, n_ff_exp, n)?;
                let up = l.experts(&name("ffn_up_exps.weight"), n_embd, n_ff_exp, n)?;
                let down = l.experts(&name("ffn_down_exps.weight"), n_ff_exp, n_embd, n)?;
                let gate_bias = l.expert_bias(&name("ffn_gate_exps.bias"), n_ff_exp, n)?;
                let up_bias = l.expert_bias(&name("ffn_up_exps.bias"), n_ff_exp, n)?;
                let down_bias = l.expert_bias(&name("ffn_down_exps.bias"), n_embd, n)?;
                let experts = gate
                    .into_iter()
                    .zip(up)
                    .zip(down)
                    .zip(gate_bias.into_iter().zip(up_bias).zip(down_bias))
                    .map(
                        |(((gate, up), down), ((gate_bias, up_bias), down_bias))| Ffn {
                            gate,
                            up,
                            down,
                            gate_bias,
                            up_bias,
                            down_bias,
                        },
                    )
                    .collect();
                Block::Moe {
                    router,
                    router_bias: l.optional(&name("ffn_gate_inp.bias"), n)?,
                    experts,
                }
            } else {
                Block::Dense(Ffn {
                    gate: l.matrix(&name("ffn_gate.weight"), n_embd, n_ff)?,
                    up: l.matrix(&name("ffn_up.weight"), n_embd, n_ff)?,
                    down: l.matrix(&name("ffn_down.weight"), n_ff, n_embd)?,
                    gate_bias: None,
                    up_bias: None,
                    down_bias: None,
                })
            };
            layers.push(Layer {
                attn_norm: l.vector(&name("attn_norm.weight"), n_embd)?,
                q: l.matrix(&name("attn_q.weight"), n_embd, q_dim)?,
                k: l.matrix(&name("attn_k.weight"), n_embd, kv_dim)?,
                v: l.matrix(&name("attn_v.weight"), n_embd, kv_dim)?,
                o: l.matrix(&name("attn_output.weight"), q_dim, n_embd)?,
                o_bias: l.optional(&name("attn_output.bias"), n_embd)?,
                sinks: l.optional(&name("attn_sinks.weight"), n_head)?,
                window: (config.sliding_window > 0 && i % 2 == 0).then_some(config.sliding_window),
                q_bias: l.optional(&name("attn_q.bias"), q_dim)?,
                k_bias: l.optional(&name("attn_k.bias"), kv_dim)?,
                v_bias: l.optional(&name("attn_v.bias"), kv_dim)?,
                q_norm: l.optional(&name("attn_q_norm.weight"), head_dim)?,
                k_norm: l.optional(&name("attn_k_norm.weight"), head_dim)?,
                ffn_norm: l.vector(
                    &name(if gpt_oss {
                        "post_attention_norm.weight"
                    } else {
                        "ffn_norm.weight"
                    }),
                    n_embd,
                )?,
                ffn,
            });
        }
        // тензор, который мы не читаем (смещения плотной сети, rope_freqs…), меняет результат
        let used = l.used.borrow();
        if let Some(extra) = l.info.tensors.iter().find(|t| !used.contains(&t.name)) {
            return Err(EngineError::Unsupported(bflink_i18n::trs(format!(
                "тензор {} (движок его не учитывает)",
                extra.name
            ))));
        }
        drop(used);
        Ok(Self {
            bytes: needed,
            fingerprint,
            config,
            token_embd,
            layers,
            output_norm,
            output,
        })
    }

    /// Отпечаток GGUF (16 шестнадцатеричных цифр): архитектура, таблица тензоров и длина файла.
    /// Не криптографический — защищает от ошибки «у воркера другая модель», а не от подделки.
    pub fn fingerprint(&self) -> String {
        format!("{:016x}", self.fingerprint)
    }

    pub fn is_moe(&self) -> bool {
        self.layers
            .iter()
            .any(|l| matches!(l.ffn, Block::Moe { .. }))
    }
}
