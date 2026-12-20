//! bfmoe — исследовательский движок: плотные и MoE-модели на CPU и видеокарте NVIDIA.
//!
//! Этапы E1–E2 плана: прямой проход с KV-кэшем, router → top-k → эксперты, эксперты
//! раскладываются по «устройствам» внутри одного процесса. Сеть — дальше (E3). Видеокарта —
//! модуль [`gpu`]: одна карта; не поместившиеся эксперты считает процессор.
//! Правильность проверяется сверкой с llama.cpp (`tests/llama_oracle.rs`).

pub mod gpu;
pub mod kernel;
pub mod kquant;
mod mapped;
mod model;
pub mod pool;
pub mod sample;
pub mod serve;
pub mod template;
pub mod tensor;
pub mod tokenizer;
pub mod wire;

use std::collections::BTreeMap;
use std::ops::Range;

pub use model::{Config, Model, Yarn, ARCHITECTURES};

use kernel::{axpy, dot_f32};
use model::{Block, Ffn, Layer};
use pool::Pool;
use tensor::{rms_norm, silu, softmax, softmax_with_sink};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{0}")]
    Gguf(#[from] bflink_gguf::GgufError),
    #[error("ввод-вывод: {0}")]
    Io(#[from] std::io::Error),
    #[error("модель повреждена или неполна: {0}")]
    Model(String),
    #[error("не поддерживается: {0}")]
    Unsupported(String),
    #[error("неверный запрос: {0}")]
    Request(String),
    /// Воркер кластера недоступен или потерял KV: диалог надо пересчитать с начала.
    #[error("кластер: {0}")]
    Network(String),
}

/// Что происходило с экспертами: основа для оценки будущей сети (E3).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// Сколько раз на устройстве считали эксперта для одного токена.
    pub device_calls: Vec<u64>,
    /// То же по паре (слой, эксперт) — видно «горячих» экспертов.
    pub expert_calls: BTreeMap<(usize, usize), u64>,
    /// Слои, где понадобилось устройство кроме нулевого: каждый такой — минимум один RTT.
    pub remote_rounds: u64,
    /// Объём активаций туда и обратно в f16, если бы прочие устройства были в сети.
    pub remote_bytes: u64,
}

#[derive(Default)]
struct Cache {
    k: Vec<f32>,
    v: Vec<f32>,
}

/// Участок прохода: свои слои или слои воркера кластера.
enum Stage {
    Local(Range<usize>),
    Remote(Box<wire::Client>),
}

/// Одна последовательность токенов над моделью.
pub struct Session<'m> {
    model: &'m Model,
    cache: Vec<Cache>,
    past: usize,
    devices: usize,
    pool: Pool,
    /// Если есть, свои слои считаются на видеокарте.
    gpu: Option<gpu::Gpu>,
    /// Слои по порядку; обычно один участок со всеми слоями.
    plan: Vec<Stage>,
    pub stats: Stats,
}

impl<'m> Session<'m> {
    /// `devices` — на сколько «устройств» разложить экспертов (эксперт `e` → `e % devices`).
    pub fn new(model: &'m Model, devices: usize, threads: usize) -> Self {
        let devices = devices.max(1);
        Self {
            model,
            cache: model.layers.iter().map(|_| Cache::default()).collect(),
            past: 0,
            devices,
            pool: Pool::new(threads),
            gpu: None,
            plan: vec![Stage::Local(0..model.layers.len())],
            stats: Stats {
                device_calls: vec![0; devices],
                ..Stats::default()
            },
        }
    }

    /// То же на видеокарте; `positions` — предел длины диалога (не больше 8192). Если эксперты
    /// MoE не помещаются в видеопамять, часть слоёв считает процессор в `threads` потоков.
    pub fn on_gpu(model: &'m Model, positions: usize, threads: usize) -> Result<Self, EngineError> {
        Self::on_gpu_split(model, positions, threads, usize::MAX)
    }

    /// То же, но эксперты на карте не больше чем у `expert_layers` слоёв.
    pub fn on_gpu_split(
        model: &'m Model,
        positions: usize,
        threads: usize,
        expert_layers: usize,
    ) -> Result<Self, EngineError> {
        let mut session = Self::new(model, 1, threads);
        session.gpu = Some(gpu::Gpu::new(model, positions, expert_layers)?);
        Ok(session)
    }

    /// Участок воркера кластера: только слои `range` и их KV, без эмбеддингов и логитов.
    /// `gpu` — `(позиций KV, слоёв экспертов на карте)`; `None` — процессор.
    pub fn range(
        model: &'m Model,
        range: Range<usize>,
        threads: usize,
        gpu: Option<(usize, usize)>,
    ) -> Result<Self, EngineError> {
        let n = model.layers.len();
        if range.start >= range.end || range.end > n {
            return Err(EngineError::Request(bflink_i18n::trs(format!(
                "диапазон слоёв {range:?} вне 0..{n}"
            ))));
        }
        let mut session = Self::new(model, 1, threads);
        if let Some((positions, expert_layers)) = gpu {
            let held: Vec<bool> = (0..n).map(|i| range.contains(&i)).collect();
            session.gpu = Some(gpu::Gpu::new_for(
                model,
                positions,
                expert_layers,
                &held,
                false,
            )?);
        }
        session.plan = vec![Stage::Local(range)];
        Ok(session)
    }

    /// Координатор кластера: `remotes` — (адрес воркера, его слои); остальные слои,
    /// эмбеддинги и логиты — здесь. Ко всем воркерам подключается сразу.
    pub fn cluster(
        model: &'m Model,
        threads: usize,
        gpu: Option<(usize, usize)>,
        mut remotes: Vec<(String, Range<usize>)>,
        key: Option<Vec<u8>>,
    ) -> Result<Self, EngineError> {
        let n = model.layers.len();
        remotes.sort_by_key(|(_, r)| r.start);
        let mut at = 0;
        for (addr, r) in &remotes {
            if r.start < at || r.end > n || r.start >= r.end {
                return Err(EngineError::Request(bflink_i18n::trs(format!(
                    "слои {r:?} воркера {addr} пересекаются с другими или вне 0..{n}"
                ))));
            }
            at = r.end;
        }
        let session_id = wire::session_id()?;
        let mut plan = Vec::new();
        let mut held = vec![true; n];
        let mut at = 0;
        for (addr, r) in remotes {
            if at < r.start {
                plan.push(Stage::Local(at..r.start));
            }
            held[r.clone()].fill(false);
            at = r.end;
            let mut client = wire::Client::new(&addr, r, key.clone(), &session_id, model);
            client.connect()?;
            plan.push(Stage::Remote(Box::new(client)));
        }
        if at < n {
            plan.push(Stage::Local(at..n));
        }
        let mut session = Self::new(model, 1, threads);
        if let Some((positions, expert_layers)) = gpu {
            session.gpu = Some(gpu::Gpu::new_for(
                model,
                positions,
                expert_layers,
                &held,
                true,
            )?);
        }
        session.plan = plan;
        Ok(session)
    }

    /// Участки по порядку: (слои, где считаются — `local` или адрес и устройство воркера).
    pub fn stages(&self) -> Vec<(Range<usize>, String)> {
        self.plan
            .iter()
            .map(|s| match s {
                Stage::Local(r) => (r.clone(), "local".to_string()),
                Stage::Remote(c) => (c.range.clone(), format!("{} {}", c.addr, c.device)),
            })
            .collect()
    }

    /// Имя видеокарты, если считаем на ней.
    pub fn gpu_name(&self) -> Option<&str> {
        self.gpu.as_ref().map(gpu::Gpu::name)
    }

    /// Сколько слоёв с экспертами считает процессор, хотя остальное на видеокарте.
    pub fn cpu_expert_layers(&self) -> usize {
        self.gpu.as_ref().map_or(0, gpu::Gpu::cpu_expert_layers)
    }

    pub fn len(&self) -> usize {
        self.past
    }

    pub fn is_empty(&self) -> bool {
        self.past == 0
    }

    /// Забывает всё после первых `len` токенов. Кэш обрезается и при `len == len()`:
    /// после сбоя посреди порции в нём могут остаться записи сверх `past`.
    pub fn truncate(&mut self, len: usize) {
        if len > self.past {
            return;
        }
        let c = &self.model.config;
        let kept = len * c.n_kv_head * c.head_dim;
        for cache in &mut self.cache {
            cache.k.truncate(kept);
            cache.v.truncate(kept);
        }
        self.past = len;
    }

    /// Добавляет токены и возвращает логиты для следующего после них.
    pub fn feed(&mut self, tokens: &[u32]) -> Result<Vec<f32>, EngineError> {
        let c = &self.model.config;
        if tokens.is_empty() {
            return Err(EngineError::Request(bflink_i18n::tr("нет токенов").into()));
        }
        if let Some(&t) = tokens.iter().find(|&&t| t as usize >= c.n_vocab) {
            return Err(EngineError::Request(bflink_i18n::trs(format!(
                "токен {t} вне словаря ({})",
                c.n_vocab
            ))));
        }
        let whole = matches!(&self.plan[..], [Stage::Local(r)] if *r == (0..c.n_layers));
        if let (true, Some(gpu)) = (whole, &self.gpu) {
            let logits = gpu.feed(self.model, self.past, tokens, &self.pool)?;
            self.past += tokens.len();
            return Ok(logits);
        }
        let mut x = Vec::with_capacity(tokens.len() * c.n_embd);
        for &t in tokens {
            let at = x.len();
            x.resize(at + c.n_embd, 0.0);
            self.model.token_embd.row_to(t as usize, &mut x[at..]);
        }
        let past = self.past;
        for i in 0..self.plan.len() {
            match &mut self.plan[i] {
                Stage::Local(r) => {
                    let r = r.clone();
                    self.local(r, &mut x)?;
                }
                Stage::Remote(client) => client.forward(past, &mut x)?,
            }
        }
        self.past += tokens.len();
        let model = self.model;
        let mut last = x.split_off(x.len() - c.n_embd);
        if let Some(gpu) = &self.gpu {
            return gpu.logits(model, &last);
        }
        rms_norm(&mut last, &model.output_norm, c.rms_eps);
        Ok(model
            .output
            .as_ref()
            .unwrap_or(&model.token_embd)
            .mul(&last, &self.pool))
    }

    /// Шаг воркера кластера: свои слои над активациями `x` (строка на токен). KV
    /// сначала обрезается до `past` — так координатор откатывает диалог.
    pub fn forward(&mut self, past: usize, x: &mut [f32]) -> Result<(), EngineError> {
        let width = self.model.config.n_embd;
        if x.is_empty() || !x.len().is_multiple_of(width) {
            return Err(EngineError::Request(bflink_i18n::tr("неверная длина активаций").into()));
        }
        if past > self.past {
            return Err(EngineError::Request(bflink_i18n::trs(format!(
                "в KV {} позиций, запрошено {past}",
                self.past
            ))));
        }
        self.truncate(past);
        for i in 0..self.plan.len() {
            match &self.plan[i] {
                Stage::Local(r) => {
                    let r = r.clone();
                    self.local(r, x)?;
                }
                Stage::Remote(_) => {
                    return Err(EngineError::Request(bflink_i18n::tr("у воркера нет своих воркеров").into()))
                }
            }
        }
        self.past += x.len() / width;
        Ok(())
    }

    /// Свои слои `range` над активациями `x`, на видеокарте или процессоре.
    fn local(&mut self, range: Range<usize>, x: &mut [f32]) -> Result<(), EngineError> {
        if let Some(gpu) = &self.gpu {
            return gpu.forward(self.model, range, self.past, x, &self.pool);
        }
        let c = &self.model.config;
        let model = self.model;
        for index in range {
            let layer = &model.layers[index];
            let mut h = x.to_vec();
            rms_norm(&mut h, &layer.attn_norm, c.rms_eps);
            add(x, &self.attention(index, layer, &h));
            let mut h = x.to_vec();
            rms_norm(&mut h, &layer.ffn_norm, c.rms_eps);
            let y = match &layer.ffn {
                Block::Dense(f) => feed_forward(f, &h, false, &self.pool),
                Block::Moe {
                    router,
                    router_bias,
                    experts,
                } => self.moe(index, (router, router_bias), experts, &h),
            };
            add(x, &y);
        }
        Ok(())
    }

    fn attention(&mut self, index: usize, layer: &Layer, h: &[f32]) -> Vec<f32> {
        let model = self.model;
        let c = &model.config;
        let d = c.head_dim;
        let n = h.len() / c.n_embd;
        let project = |w: &tensor::Mat, bias: &Option<Vec<f32>>, norm: &Option<Vec<f32>>| {
            let mut out = w.mul(h, &self.pool);
            if let Some(b) = bias {
                for row in out.chunks_mut(b.len()) {
                    add(row, b);
                }
            }
            if let Some(weight) = norm {
                // нормировка каждой головы отдельно
                rms_norm(&mut out, weight, c.rms_eps);
            }
            out
        };
        let mut q = project(&layer.q, &layer.q_bias, &layer.q_norm);
        let mut k = project(&layer.k, &layer.k_bias, &layer.k_norm);
        let v = project(&layer.v, &layer.v_bias, &None);
        let angles = rope_angles(self.past, n, c);
        let half = c.rope_dim / 2;
        for (rows, heads) in [(&mut q, c.n_head), (&mut k, c.n_kv_head)] {
            for (i, head) in rows.chunks_mut(d).enumerate() {
                rope(head, &angles[(i / heads) * half..][..half], c.rope_neox);
            }
        }
        let cache = &mut self.cache[index];
        cache.k.extend_from_slice(&k);
        cache.v.extend_from_slice(&v);

        let group = c.n_head / c.n_kv_head;
        let kv_row = c.n_kv_head * d;
        let scale = 1.0 / (d as f32).sqrt();
        let mut joined = vec![0.0; n * c.n_head * d];
        let past = self.past;
        // каждая пара (токен, голова) считается независимо
        self.pool.chunks(&mut joined, d, |i, out| {
            let (t, head) = (i / c.n_head, i % c.n_head);
            let query = &q[i * d..][..d];
            let at = |j: usize| j * kv_row + head / group * d;
            // в окне видны сама позиция и `window - 1` предыдущих
            let end = past + t + 1;
            let start = layer.window.map_or(0, |w| end.saturating_sub(w));
            let mut weights: Vec<f32> = (start..end)
                .map(|j| dot_f32(query, &cache.k[at(j)..][..d]) * scale)
                .collect();
            match &layer.sinks {
                Some(sinks) => softmax_with_sink(&mut weights, sinks[head]),
                None => softmax(&mut weights),
            }
            for (j, &w) in (start..).zip(&weights) {
                axpy(w, &cache.v[at(j)..][..d], out);
            }
        });
        let mut out = layer.o.mul(&joined, &self.pool);
        add_bias(&mut out, &layer.o_bias);
        out
    }

    fn moe(
        &mut self,
        layer: usize,
        (router, router_bias): (&tensor::Mat, &Option<Vec<f32>>),
        experts: &[Ffn],
        h: &[f32],
    ) -> Vec<f32> {
        let c = &self.model.config;
        let width = c.n_embd;
        let mut scores = router.mul(h, &self.pool);
        add_bias(&mut scores, router_bias);
        let wanted = route(&scores, experts.len(), c.n_expert_used);

        let devices = self.devices;
        for (e, tokens) in wanted.iter().enumerate().filter(|(_, t)| !t.is_empty()) {
            self.stats.device_calls[e % devices] += tokens.len() as u64;
            *self.stats.expert_calls.entry((layer, e)).or_default() += tokens.len() as u64;
        }
        let remote: u64 = wanted
            .iter()
            .enumerate()
            .filter(|(e, _)| e % devices != 0)
            .map(|(_, t)| t.len() as u64)
            .sum();
        if remote > 0 {
            self.stats.remote_rounds += 1;
            self.stats.remote_bytes += remote * width as u64 * 2 * 2;
        }

        // «устройства» пока различаются только в счётчиках
        run_experts(experts, &wanted, h, width, c.swiglu_oai, &self.pool)
    }
}

/// router → top-k: для каждого эксперта список (токен, вес). `scores` — строка на токен.
fn route(scores: &[f32], experts: usize, used: usize) -> Vec<Vec<(usize, f32)>> {
    let mut wanted = vec![Vec::new(); experts];
    for (token, row) in scores.chunks(experts).enumerate() {
        for (e, weight) in top_experts(row, used) {
            wanted[e].push((token, weight));
        }
    }
    wanted
}

/// Взвешенная сумма ответов экспертов на процессоре; эксперты считаются параллельно.
fn run_experts(
    experts: &[Ffn],
    wanted: &[Vec<(usize, f32)>],
    h: &[f32],
    width: usize,
    swiglu_oai: bool,
    pool: &Pool,
) -> Vec<f32> {
    let used: Vec<usize> = (0..experts.len())
        .filter(|&e| !wanted[e].is_empty())
        .collect();
    let mut results: Vec<(usize, Vec<f32>)> = used.iter().map(|&e| (e, Vec::new())).collect();
    pool.chunks(&mut results, 1, |_, slot| {
        let (e, out) = &mut slot[0];
        let input: Vec<f32> = wanted[*e]
            .iter()
            .flat_map(|&(t, _)| h[t * width..][..width].iter().copied())
            .collect();
        *out = feed_forward(&experts[*e], &input, swiglu_oai, pool);
    });
    // складываем в порядке номеров экспертов: результат не зависит от раскладки
    let mut out = vec![0.0; h.len()];
    for (e, values) in results {
        for (&(t, weight), part) in wanted[e].iter().zip(values.chunks(width)) {
            for (o, v) in out[t * width..][..width].iter_mut().zip(part) {
                *o += weight * v;
            }
        }
    }
    out
}

fn add(to: &mut [f32], from: &[f32]) {
    for (a, b) in to.iter_mut().zip(from) {
        *a += b;
    }
}

/// Лучшие `used` экспертов по оценкам router'а и их веса (в сумме 1).
fn top_experts(scores: &[f32], used: usize) -> Vec<(usize, f32)> {
    let mut probs = scores.to_vec();
    softmax(&mut probs);
    let mut order: Vec<usize> = (0..probs.len()).collect();
    order.sort_by(|&a, &b| probs[b].total_cmp(&probs[a]).then(a.cmp(&b)));
    order.truncate(used);
    let total: f32 = order.iter().map(|&e| probs[e]).sum();
    order.into_iter().map(|e| (e, probs[e] / total)).collect()
}

/// Прибавляет смещение к каждой строке.
fn add_bias(rows: &mut [f32], bias: &Option<Vec<f32>>) {
    if let Some(b) = bias {
        for row in rows.chunks_mut(b.len()) {
            add(row, b);
        }
    }
}

fn feed_forward(f: &Ffn, x: &[f32], swiglu_oai: bool, pool: &Pool) -> Vec<f32> {
    let mut hidden = f.gate.mul(x, pool);
    add_bias(&mut hidden, &f.gate_bias);
    let mut up = f.up.mul(x, pool);
    add_bias(&mut up, &f.up_bias);
    if swiglu_oai {
        for (g, u) in hidden.iter_mut().zip(up) {
            let gate = g.min(7.0);
            *g = gate / (1.0 + (-1.702 * gate).exp()) * (u.clamp(-7.0, 7.0) + 1.0);
        }
    } else {
        for (g, u) in hidden.iter_mut().zip(up) {
            *g = silu(*g) * u;
        }
    }
    let mut out = f.down.mul(&hidden, pool);
    add_bias(&mut out, &f.down_bias);
    out
}

/// `(sin, cos)` углов RoPE для позиций `from..from + n`, по `rope_dim / 2` на позицию.
fn rope_angles(from: usize, n: usize, c: &Config) -> Vec<(f32, f32)> {
    let half = c.rope_dim / 2;
    let freqs: Vec<f32> = (0..half)
        .map(|i| c.rope_freq_base.powf(-2.0 * i as f32 / c.rope_dim as f32))
        .collect();
    let Some(yarn) = c.yarn else {
        return (from..from + n)
            .flat_map(|p| freqs.iter().map(move |f| (p as f32 * f).sin_cos()))
            .collect();
    };
    // YaRN: низкие частоты не трогаются, высокие растягиваются, между ними — переход
    let correction = |beta: f32| {
        c.rope_dim as f32 * (yarn.original_context as f32 / (beta * std::f32::consts::TAU)).ln()
            / (2.0 * c.rope_freq_base.ln())
    };
    let low = correction(yarn.beta_fast).floor().max(0.0);
    let high = correction(yarn.beta_slow)
        .ceil()
        .min(c.rope_dim as f32 - 1.0);
    let magnitude = yarn.attn_factor * (1.0 + 0.1 * (1.0 / yarn.freq_scale).ln());
    (from..from + n)
        .flat_map(|p| {
            freqs.iter().enumerate().map(move |(i, f)| {
                let plain = p as f32 * f;
                let y = (i as f32 - low) / (high - low).max(0.001);
                let ramp = 1.0 - y.clamp(0.0, 1.0);
                let theta = plain * yarn.freq_scale * (1.0 - ramp) + plain * ramp;
                let (sin, cos) = theta.sin_cos();
                (sin * magnitude, cos * magnitude)
            })
        })
        .collect()
}

fn rope(head: &mut [f32], angles: &[(f32, f32)], neox: bool) {
    let half = angles.len();
    for (i, &(sin, cos)) in angles.iter().enumerate() {
        let (a, b) = if neox {
            (i, i + half)
        } else {
            (2 * i, 2 * i + 1)
        };
        let (x, y) = (head[a], head[b]);
        head[a] = x * cos - y * sin;
        head[b] = x * sin + y * cos;
    }
}

/// Номер самого вероятного токена.
pub fn argmax(logits: &[f32]) -> u32 {
    logits
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or(0, |(i, _)| i as u32)
}
