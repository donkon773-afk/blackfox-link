//! Прямой проход на видеокарте NVIDIA.
//!
//! Веса лежат в видеопамяти в формате файла, KV-кэш тоже там. На порцию токенов данные
//! пересекают шину дважды: эмбеддинги туда, логиты обратно (у MoE ещё оценки router'а).
//!
//! Если эксперты MoE не помещаются, у части слоёв их считает процессор: на таком слое по шине
//! туда и обратно идут только активации. Внимание и router всегда на карте.

mod driver;
mod gemm;
mod ptx;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use driver::{Arg, Buffer, Device, DevicePtr, Kernel};
pub use ptx::MAX_POSITIONS;
use ptx::{
    pack_mxfp4, pack_q8, ADD, EXPERT_KERNELS, EXPERT_ROW, FORMATS, GATE, MXFP4_KERNELS, Q8_KERNELS,
    Q8_WIDE, ROWS_PER_BLOCK, STORE, WIDE_ROWS,
};

use crate::model::{Block, Ffn, Layer, Model};
use crate::pool::Pool;
use crate::tensor::Mat;
use crate::{add_bias, rope_angles, route, run_experts, EngineError};

/// Столько токенов считается за один проход.
const BATCH: usize = 512;
/// Сколько видеопамяти оставить свободной: Windows при переполнении молча выносит буферы в ОЗУ.
const RESERVE: usize = 768 << 20;

struct Kernels {
    mul: HashMap<u32, Kernel>,
    /// `Q8_0` и `MXFP4`: по одному токену и по `Q8_WIDE`.
    q8: [Kernel; 2],
    mxfp4: [Kernel; 2],
    rms_norm: Kernel,
    add_to: Kernel,
    rope: Kernel,
    attention: Kernel,
    gather: Kernel,
    scatter_add: Kernel,
    swiglu_oai: Kernel,
    swiglu_silu: Kernel,
    /// Эксперты слоя пачкой: `(up, down)` по одному токену и по `Q8_WIDE`.
    expert: [(Kernel, Kernel); 2],
    expert_sum: Kernel,
    route_one: Kernel,
}

/// Кусок общего выделения: веса и смещения.
#[derive(Clone, Copy)]
struct Slice {
    ptr: DevicePtr,
    bytes: usize,
}

/// Крупные выделения, из которых нарезаются веса. Драйвер округляет каждое выделение вверх,
/// и на тысячах матриц экспертов по отдельности это стоило около двух лишних гигабайт.
#[derive(Default)]
struct Arena {
    /// Выделение и сколько в нём занято.
    chunks: Vec<(Buffer, usize)>,
}

const CHUNK: usize = 64 << 20;

impl Arena {
    fn take(&mut self, device: &Device, bytes: usize) -> Result<Slice, EngineError> {
        // ядра читают веса по 16 байт, выравнивание берётся с запасом
        let size = bytes.max(4).next_multiple_of(256);
        let found = self
            .chunks
            .iter()
            .position(|(b, used)| b.bytes - used >= size);
        let at = match found {
            Some(at) => at,
            None => {
                self.chunks.push((device.alloc(size.max(CHUNK))?, 0));
                self.chunks.len() - 1
            }
        };
        let (buffer, used) = &mut self.chunks[at];
        let ptr = buffer.ptr + *used as u64;
        *used += size;
        Ok(Slice { ptr, bytes })
    }
}

/// Матрица в видеопамяти.
struct Weights {
    ggml_type: u32,
    data: Slice,
    kernel: Kernel,
    /// Если есть, полные группы по `Q8_WIDE` токенов считаются этим ядром.
    wide: Option<Kernel>,
    rows: usize,
    cols: usize,
    row_bytes: usize,
}

struct GpuFfn {
    gate: Weights,
    up: Weights,
    down: Weights,
    gate_bias: Option<Slice>,
    up_bias: Option<Slice>,
    down_bias: Option<Slice>,
}

// по одному значению на слой — разный размер вариантов ничего не стоит
#[allow(clippy::large_enum_variant)]
enum GpuBlock {
    Dense(GpuFfn),
    Moe {
        router: Weights,
        /// `None` — эксперты этого слоя считает процессор.
        experts: Option<Vec<GpuFfn>>,
        /// Адреса весов всех экспертов — если слой можно считать пачкой (`EXPERT_ROW` на эксперта).
        table: Option<Slice>,
        /// Смещение роутера на карте: эксперты одного токена выбираются там же.
        router_bias: Option<Slice>,
    },
}

struct GpuLayer {
    attn_norm: Slice,
    q: Weights,
    k: Weights,
    v: Weights,
    o: Weights,
    q_bias: Option<Slice>,
    k_bias: Option<Slice>,
    v_bias: Option<Slice>,
    q_norm: Option<Slice>,
    k_norm: Option<Slice>,
    o_bias: Option<Slice>,
    sinks: Option<Slice>,
    ffn_norm: Slice,
    ffn: GpuBlock,
    key_cache: Buffer,
    value_cache: Buffer,
}

/// Рабочие буферы на порцию.
struct Scratch {
    x: Buffer,
    h: Buffer,
    q: Buffer,
    joined: Buffer,
    y: Buffer,
    gate: Buffer,
    /// Вторая половина swiglu `gpt-oss`.
    up: Buffer,
    /// Вход и выход эксперта, номера и веса его токенов.
    picked: Buffer,
    expert_out: Buffer,
    index: Buffer,
    weight: Buffer,
    scores: Buffer,
    angles: Buffer,
    /// Списки пачки экспертов: группы, токены слотов, веса и слоты токенов.
    plan: Buffer,
    hidden: Buffer,
    outputs: Buffer,
    last: Buffer,
    logits: Buffer,
}

/// `y[token][row]` = строка матрицы на `x[token]`; что делать с прежним `y`, задаёт `mode`.
/// Строк на блок и потоков в блоке: у широких ядер поток — строка, у обычных варпа — строка.
fn block_shape(wide: bool) -> (usize, u32) {
    if wide {
        (WIDE_ROWS, WIDE_ROWS as u32)
    } else {
        (ROWS_PER_BLOCK, 32 * ROWS_PER_BLOCK as u32)
    }
}

/// Плиточное умножение для промпта (модуль `gemm`, карты sm_61 и новее).
struct Gemm {
    quantize: Kernel,
    q8: Kernel,
    /// Активации порции в int8 и их масштабы по блокам из 32.
    xq: Buffer,
    xs: Buffer,
    /// Самая длинная строка, под которую выделены буферы.
    cols: usize,
}

/// С какой порции токенов выгоднее плиточное умножение.
const GEMM_MIN: usize = 8;

impl Gemm {
    fn new(device: &Device, cols: usize) -> Option<Self> {
        // модуль не собирается на картах старше sm_61 — тогда считают обычные ядра
        let module = device.compile(&gemm::source()).ok()?;
        Some(Self {
            quantize: module.kernel("quantize_q8").ok()?,
            q8: module.kernel("q8_gemm").ok()?,
            xq: device.alloc(gemm::TILE_TOKENS * cols).ok()?,
            xs: device.alloc(gemm::TILE_TOKENS * cols / 32 * 4).ok()?,
            cols,
        })
    }

    fn fits(&self, w: &Weights, tokens: usize) -> bool {
        w.ggml_type == 8 && tokens >= GEMM_MIN && w.cols <= self.cols && w.cols.is_multiple_of(32)
    }

    fn run(
        &self,
        device: &Device,
        w: &Weights,
        x: DevicePtr,
        y: DevicePtr,
        tokens: usize,
        mode: u32,
    ) -> Result<(), EngineError> {
        for first in (0..tokens).step_by(gemm::TILE_TOKENS) {
            let n = (tokens - first).min(gemm::TILE_TOKENS);
            let blocks = n * w.cols / 32;
            let args = [
                Arg::Ptr(x + (first * w.cols * 4) as u64),
                Arg::Ptr(self.xq.ptr),
                Arg::Ptr(self.xs.ptr),
                Arg::U(blocks as u32),
            ];
            // SAFETY: в `x` от `first` лежат `n` строк по `cols`; буферы рассчитаны на
            // `TILE_TOKENS` строк длиной до `self.cols`.
            unsafe {
                device.launch(self.quantize, [blocks.div_ceil(8) as u32, 1], 256, &args)?;
            }
            let args = [
                Arg::Ptr(w.data.ptr),
                Arg::Ptr(self.xq.ptr),
                Arg::Ptr(self.xs.ptr),
                Arg::Ptr(y + (first * w.rows * 4) as u64),
                Arg::U(w.rows as u32),
                Arg::U(w.cols as u32),
                Arg::U(n as u32),
                Arg::U(mode),
            ];
            let grid = w.rows.div_ceil(gemm::TILE_ROWS) as u32;
            // SAFETY: веса в раскладке `pack_q8`, `y` вмещает `tokens` строк по `rows`.
            unsafe {
                device.launch(self.q8, [grid, 1], gemm::THREADS, &args)?;
            }
        }
        Ok(())
    }
}

fn multiply(
    device: &Device,
    w: &Weights,
    x: DevicePtr,
    y: DevicePtr,
    tokens: usize,
    mode: u32,
    gemm: Option<&Gemm>,
) -> Result<(), EngineError> {
    if let Some(g) = gemm.filter(|g| g.fits(w, tokens)) {
        return g.run(device, w, x, y, tokens, mode);
    }
    // широким ядром — группы до `Q8_WIDE` токенов; одинокий остаток считает узкое
    let groups = match w.wide {
        Some(_) if tokens % Q8_WIDE == 1 => tokens / Q8_WIDE,
        Some(_) => tokens.div_ceil(Q8_WIDE),
        None => 0,
    };
    let wide_tokens = (groups * Q8_WIDE).min(tokens);
    // полные группы токенов одним ядром, остаток — обычным
    let parts = [
        (w.wide.unwrap_or(w.kernel), 0, groups),
        (w.kernel, wide_tokens, tokens - wide_tokens),
    ];
    for (i, (kernel, first, count)) in parts.into_iter().enumerate() {
        // сколько токенов в этой части; у широкого ядра `count` — число групп
        let here = if i == 0 { wide_tokens } else { count };
        let (per_block, threads) = block_shape(i == 0 && w.wide.is_some());
        let rows = w.rows.div_ceil(per_block) as u32;
        let args = [
            Arg::Ptr(w.data.ptr),
            Arg::Ptr(x + (first * w.cols * 4) as u64),
            Arg::Ptr(y + (first * w.rows * 4) as u64),
            Arg::U(w.rows as u32),
            Arg::U(w.cols as u32),
            Arg::U(w.row_bytes as u32),
            Arg::U(mode),
            Arg::U(here as u32),
        ];
        // SAFETY: в `x` лежат `tokens` строк по `cols`, `y` вмещает `tokens` строк по `rows`.
        unsafe {
            device.launch(kernel, [rows, count as u32], threads, &args)?;
        }
    }
    Ok(())
}

pub(crate) struct Gpu {
    device: Device,
    kernels: Kernels,
    /// По номеру слоя модели; `None` — слой считает другая машина кластера.
    layers: Vec<Option<GpuLayer>>,
    /// Память весов: на неё указывают `Slice` слоёв.
    _weights: Vec<(Buffer, usize)>,
    output_norm: Slice,
    /// Нет у воркера кластера: логиты считает координатор.
    output: Option<Weights>,
    scratch: Scratch,
    gemm: Option<Gemm>,
    guest: Option<Guest>,
    profile: Option<RefCell<Profile>>,
    /// Сколько позиций помещается в KV-кэш.
    pub positions: usize,
}

struct Upload<'a> {
    device: &'a Device,
    mul: &'a HashMap<u32, Kernel>,
    q8: [Kernel; 2],
    mxfp4: [Kernel; 2],
    arena: RefCell<Arena>,
    swiglu_oai: bool,
}

impl Upload<'_> {
    fn weights(&self, m: &Mat) -> Result<Weights, EngineError> {
        let (ggml_type, mut row_bytes, mut bytes) = m.stored();
        let mut wide = None;
        let kernel = if ggml_type == 8 {
            bytes = pack_q8(&bytes).into();
            row_bytes = m.cols;
            wide = Some(self.q8[1]);
            self.q8[0]
        } else if ggml_type == 39 {
            bytes = pack_mxfp4(&bytes).into();
            row_bytes = m.cols / 2;
            wide = Some(self.mxfp4[1]);
            self.mxfp4[0]
        } else {
            *self.mul.get(&ggml_type).ok_or_else(|| {
                EngineError::Unsupported(bflink_i18n::trs(format!("на видеокарте нет ядра для типа {ggml_type}")))
            })?
        };
        let data = self.arena.borrow_mut().take(self.device, bytes.len())?;
        self.device.upload(data.ptr, &bytes)?;
        Ok(Weights {
            ggml_type,
            data,
            kernel,
            wide,
            rows: m.rows,
            cols: m.cols,
            row_bytes,
        })
    }

    fn vector(&self, v: &[f32]) -> Result<Slice, EngineError> {
        let data = self.arena.borrow_mut().take(self.device, v.len() * 4)?;
        self.device.upload(data.ptr, v)?;
        Ok(data)
    }

    fn optional(&self, v: &Option<Vec<f32>>) -> Result<Option<Slice>, EngineError> {
        v.as_deref().map(|v| self.vector(v)).transpose()
    }

    fn ffn(&self, f: &Ffn) -> Result<GpuFfn, EngineError> {
        Ok(GpuFfn {
            gate: self.weights(&f.gate)?,
            up: self.weights(&f.up)?,
            down: self.weights(&f.down)?,
            gate_bias: self.optional(&f.gate_bias)?,
            up_bias: self.optional(&f.up_bias)?,
            down_bias: self.optional(&f.down_bias)?,
        })
    }

    fn table(&self, experts: &[GpuFfn]) -> Result<Slice, EngineError> {
        let bias = |b: &Option<Slice>| b.map_or(0, |b| b.ptr);
        let rows: Vec<u64> = experts
            .iter()
            .flat_map(|e| -> [u64; EXPERT_ROW] {
                [
                    e.gate.data.ptr,
                    e.up.data.ptr,
                    e.down.data.ptr,
                    bias(&e.gate_bias),
                    bias(&e.up_bias),
                    bias(&e.down_bias),
                ]
            })
            .collect();
        let data = self.arena.borrow_mut().take(self.device, rows.len() * 8)?;
        self.device.upload(data.ptr, &rows)?;
        Ok(data)
    }

    fn layer(
        &self,
        l: &Layer,
        kv_bytes: usize,
        experts_here: bool,
    ) -> Result<GpuLayer, EngineError> {
        Ok(GpuLayer {
            attn_norm: self.vector(&l.attn_norm)?,
            q: self.weights(&l.q)?,
            k: self.weights(&l.k)?,
            v: self.weights(&l.v)?,
            o: self.weights(&l.o)?,
            q_bias: self.optional(&l.q_bias)?,
            k_bias: self.optional(&l.k_bias)?,
            v_bias: self.optional(&l.v_bias)?,
            q_norm: self.optional(&l.q_norm)?,
            k_norm: self.optional(&l.k_norm)?,
            o_bias: self.optional(&l.o_bias)?,
            sinks: self.optional(&l.sinks)?,
            ffn_norm: self.vector(&l.ffn_norm)?,
            ffn: match &l.ffn {
                Block::Dense(f) => GpuBlock::Dense(self.ffn(f)?),
                Block::Moe {
                    router,
                    experts,
                    router_bias,
                } => {
                    let router_bias = self.optional(router_bias)?;
                    let router = self.weights(router)?;
                    let on_card: Option<Vec<GpuFfn>> = experts_here
                        .then(|| experts.iter().map(|e| self.ffn(e)).collect())
                        .transpose()?;
                    let table = match &on_card {
                        Some(list) if batchable(experts, self.swiglu_oai) => {
                            Some(self.table(list)?)
                        }
                        _ => None,
                    };
                    GpuBlock::Moe {
                        router,
                        experts: on_card,
                        table,
                        router_bias,
                    }
                }
            },
            key_cache: self.device.alloc(kv_bytes)?,
            value_cache: self.device.alloc(kv_bytes)?,
        })
    }
}

/// Считаются ли эксперты слоя пачковыми ядрами: они написаны для `MXFP4` и swiglu `gpt-oss`.
fn batchable(experts: &[Ffn], swiglu_oai: bool) -> bool {
    swiglu_oai
        && experts.iter().all(|f| {
            [&f.gate, &f.up, &f.down].iter().all(|m| m.stored().0 == 39)
                && f.gate_bias.is_some()
                && f.up_bias.is_some()
                && f.down_bias.is_some()
        })
}

/// Сколько байт занимают эксперты слоя.
fn expert_bytes(layer: &Layer) -> usize {
    match &layer.ffn {
        Block::Dense(_) => 0,
        Block::Moe { experts, .. } => experts
            .iter()
            .flat_map(|f| [&f.gate, &f.up, &f.down])
            .map(|m| m.stored().2.len())
            .sum(),
    }
}

/// С какой порции промпта эксперты слоя, не поместившиеся на карту, копируются на неё
/// и считаются там, а не процессором: копирование слоя ~40 мс, процессор ~0,8 мс на токен.
const GUEST_MIN: usize = 64;
/// Выравнивание кусков в гостевом буфере (ядра читают по 16 байт).
const GUEST_ALIGN: usize = 256;

/// Фазы профиля (`BFMOE_PROFILE=1`): время каждой с синхронизацией карты на границах.
const PHASES: [&str; 8] = [
    "прочее",
    "внимание",
    "router и план",
    "эксперты на карте",
    "перенос гостя",
    "эксперты гостя",
    "эксперты на ЦП",
    "плотная сеть",
];

struct Profile {
    seconds: [f64; PHASES.len()],
    last: std::time::Instant,
    tokens: usize,
}

/// «Гостевой» слой: место на карте под экспертов одного слоя из тех, что живут в ОЗУ.
struct Guest {
    weights: Buffer,
    table: Buffer,
    /// Номер слоя → упакованные эксперты и таблица адресов для них в `weights`.
    layers: HashMap<usize, (Vec<u8>, Vec<u64>)>,
    /// Какой слой сейчас лежит в буфере.
    current: Cell<Option<usize>>,
}

/// Эксперты слоя в раскладке ядер: данные подряд и смещения шести полей каждого эксперта.
fn guest_pack(experts: &[Ffn]) -> (Vec<u8>, Vec<usize>) {
    let mut bytes = Vec::new();
    let mut offsets = Vec::new();
    let mut put = |chunk: &[u8]| {
        bytes.resize(bytes.len().next_multiple_of(GUEST_ALIGN), 0);
        offsets.push(bytes.len());
        bytes.extend_from_slice(chunk);
    };
    for f in experts {
        for m in [&f.gate, &f.up, &f.down] {
            put(&pack_mxfp4(&m.stored().2));
        }
        for b in [&f.gate_bias, &f.up_bias, &f.down_bias] {
            let floats = b.as_deref().unwrap_or_default();
            put(&floats
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>());
        }
    }
    (bytes, offsets)
}

/// Сколько места нужно гостевому слою (самому большому из подходящих).
fn guest_bytes(layer: &Layer, swiglu_oai: bool) -> usize {
    match &layer.ffn {
        Block::Moe { experts, .. } if batchable(experts, swiglu_oai) => {
            let per_expert: usize = experts[0]
                .gate
                .stored()
                .2
                .len()
                .next_multiple_of(GUEST_ALIGN);
            // три матрицы и три смещения на эксперта, с запасом на выравнивание
            experts.len() * (3 * per_expert + 3 * (experts[0].gate.rows * 4 + GUEST_ALIGN))
        }
        _ => 0,
    }
}

/// Байты весов слоя в формате файла (без нормировок и смещений — они малы).
fn layer_bytes(layer: &Layer) -> usize {
    let size = |m: &Mat| m.stored().2.len();
    let ffn = match &layer.ffn {
        Block::Dense(f) => size(&f.gate) + size(&f.up) + size(&f.down),
        Block::Moe { router, .. } => size(router) + expert_bytes(layer),
    };
    [&layer.q, &layer.k, &layer.v, &layer.o]
        .into_iter()
        .map(size)
        .sum::<usize>()
        + ffn
}

/// Байты весов вне слоёв, которые на карту не кладутся: таблица эмбеддингов читается
/// процессором (строка на токен), выходная матрица нужна только с `head`. Без этого воркер
/// кластера на карте 4 ГБ резервировал ~1–2 ГБ под то, чего у него нет.
fn off_card(model: &Model, head: bool) -> usize {
    let size = |m: &Mat| m.stored().2.len();
    let embd = size(&model.token_embd);
    match (&model.output, head) {
        // общая матрица: на карте как выходной слой
        (None, true) => 0,
        (None, false) => embd,
        (Some(_), true) => embd,
        (Some(out), false) => embd + size(out),
    }
}

impl Gpu {
    /// Вся модель на карте.
    pub fn new(model: &Model, positions: usize, expert_layers: usize) -> Result<Self, EngineError> {
        let all = vec![true; model.layers.len()];
        Self::new_for(model, positions, expert_layers, &all, true)
    }

    /// Только слои, где `held[i]`; `head` — нужна ли выходная матрица (логиты).
    pub fn new_for(
        model: &Model,
        positions: usize,
        expert_layers: usize,
        held: &[bool],
        head: bool,
    ) -> Result<Self, EngineError> {
        let c = &model.config;
        let positions = positions.clamp(1, MAX_POSITIONS);
        if c.head_dim > 512 {
            return Err(EngineError::Unsupported(
                bflink_i18n::tr("слишком широкая голова внимания").into(),
            ));
        }
        let device = Device::open()?;
        // всё, кроме экспертов, и KV-кэш должны поместиться целиком; чужие слои не грузим
        let per_layer: Vec<usize> = model
            .layers
            .iter()
            .zip(held)
            .map(|(l, &h)| if h { expert_bytes(l) } else { 0 })
            .collect();
        let foreign: usize = model
            .layers
            .iter()
            .zip(held)
            .filter(|(_, &h)| !h)
            .map(|(l, _)| layer_bytes(l))
            .sum();
        let fixed = model
            .weight_bytes()
            .saturating_sub(per_layer.iter().sum::<usize>() + foreign + off_card(model, head));
        let own = held.iter().filter(|&&h| h).count();
        let cache = 2 * own * positions * c.n_kv_head * c.head_dim * 4;
        let free = device.free_memory()?;
        let Some(room) = free.checked_sub(fixed + cache + RESERVE) else {
            return Err(EngineError::Unsupported(bflink_i18n::trs(format!(
                "не хватает видеопамяти: нужно {:.1} ГБ, свободно {:.1} ГБ",
                (fixed + cache + RESERVE) as f64 / 1e9,
                free as f64 / 1e9
            ))));
        };
        // эксперты — на скольких слоях хватит
        let place = |mut room: usize| -> (Vec<bool>, usize) {
            let mut on_card = 0;
            let here = per_layer
                .iter()
                .map(|&bytes| {
                    let fits = bytes > 0 && bytes <= room && on_card < expert_layers;
                    if fits {
                        room -= bytes;
                        on_card += 1;
                    }
                    fits
                })
                .collect();
            (here, room)
        };
        let (mut here, left) = place(room);
        // часть экспертов в ОЗУ: под один такой слой держим место на карте для промпта
        let guest_size = model
            .layers
            .iter()
            .zip(&here)
            .zip(held)
            .filter(|((_, &on), &h)| h && !on)
            .map(|((l, _), _)| guest_bytes(l, c.swiglu_oai))
            .max()
            .unwrap_or(0);
        let guest_size = if std::env::var_os("BFMOE_NO_GUEST").is_some() {
            0
        } else {
            guest_size
        };
        // не хватает — на один слой экспертов меньше: декод чуть медленнее, промпт быстрее
        if guest_size > 0 && left < guest_size {
            if let Some(smaller) = room.checked_sub(guest_size) {
                here = place(smaller).0;
            }
        }
        let module = device.compile(&ptx::source())?;
        let kernels = Kernels {
            mul: FORMATS
                .iter()
                .map(|&(ty, name)| Ok((ty, module.kernel(name)?)))
                .collect::<Result<_, EngineError>>()?,
            q8: [
                module.kernel(Q8_KERNELS[0].1)?,
                module.kernel(Q8_KERNELS[1].1)?,
            ],
            mxfp4: [
                module.kernel(MXFP4_KERNELS[0].1)?,
                module.kernel(MXFP4_KERNELS[1].1)?,
            ],
            rms_norm: module.kernel("rms_norm")?,
            add_to: module.kernel("add_to")?,
            rope: module.kernel("rope")?,
            attention: module.kernel("attention")?,
            gather: module.kernel("gather")?,
            scatter_add: module.kernel("scatter_add")?,
            swiglu_oai: module.kernel("swiglu_oai")?,
            swiglu_silu: module.kernel("swiglu_silu")?,
            expert: {
                let pair = |i: usize| -> Result<(Kernel, Kernel), EngineError> {
                    let (_, up, down) = EXPERT_KERNELS[i];
                    Ok((module.kernel(up)?, module.kernel(down)?))
                };
                [pair(0)?, pair(1)?]
            },
            expert_sum: module.kernel("expert_sum")?,
            route_one: module.kernel("route_one")?,
        };
        let up = Upload {
            device: &device,
            mul: &kernels.mul,
            q8: kernels.q8,
            mxfp4: kernels.mxfp4,
            arena: RefCell::default(),
            swiglu_oai: c.swiglu_oai,
        };
        let kv_bytes = positions * c.n_kv_head * c.head_dim * 4;
        let layers: Vec<Option<GpuLayer>> = model
            .layers
            .iter()
            .zip(&here)
            .zip(held)
            .map(|((l, &here), &held)| held.then(|| up.layer(l, kv_bytes, here)).transpose())
            .collect::<Result<_, _>>()?;
        let output_norm = up.vector(&model.output_norm)?;
        let output = if head {
            Some(up.weights(model.output.as_ref().unwrap_or(&model.token_embd))?)
        } else {
            None
        };
        let weights = up.arena.into_inner().chunks;

        let wide = model
            .layers
            .iter()
            .map(|l| match &l.ffn {
                Block::Dense(f) => f.gate.rows,
                Block::Moe { experts, .. } => {
                    experts.iter().map(|e| e.gate.rows).max().unwrap_or(0)
                }
            })
            .max()
            .unwrap_or(0);
        let batch = |width: usize| device.alloc(BATCH * width * 4);
        let scratch = Scratch {
            x: batch(c.n_embd)?,
            h: batch(c.n_embd)?,
            q: batch(c.n_head * c.head_dim)?,
            joined: batch(c.n_head * c.head_dim)?,
            y: batch(c.n_embd)?,
            gate: batch(wide)?,
            up: batch(wide)?,
            picked: batch(c.n_embd)?,
            expert_out: batch(c.n_embd)?,
            index: batch(1)?,
            weight: batch(1)?,
            scores: batch(c.n_expert.max(1))?,
            angles: batch(c.rope_dim)?,
            // на токен и эксперта: группа (3 числа), токен, вес и слот
            plan: batch(c.n_expert_used.max(1) * 6)?,
            hidden: batch(c.n_expert_used.max(1) * wide)?,
            outputs: batch(c.n_expert_used.max(1) * c.n_embd)?,
            last: device.alloc(c.n_embd * 4)?,
            logits: device.alloc(c.n_vocab * 4)?,
        };
        let longest = c.n_embd.max(c.n_head * c.head_dim).max(wide);
        // место под гостя вычтено при раскладке; свободную память здесь не спрашиваем: в WDDM
        // у границы бюджета процесса она показывает 0, хотя веса ещё в видеопамяти
        let guest = if guest_size > 0 {
            let mut layers = HashMap::new();
            let base = device.alloc(guest_size)?;
            for (i, l) in model.layers.iter().enumerate() {
                let Block::Moe { experts, .. } = &l.ffn else {
                    continue;
                };
                if !held[i] || here[i] || !batchable(experts, c.swiglu_oai) {
                    continue;
                }
                let (bytes, offsets) = guest_pack(experts);
                if bytes.len() > guest_size {
                    continue;
                }
                let table = offsets.iter().map(|&o| base.ptr + o as u64).collect();
                layers.insert(i, (bytes, table));
            }
            eprintln!(
                "bfmoe: промпт от {GUEST_MIN} токенов считает экспертов {} слоёв ОЗУ на карте ({:.0} МБ буфер)",
                layers.len(),
                guest_size as f64 / 1e6
            );
            Some(Guest {
                table: device.alloc(c.n_expert * EXPERT_ROW * 8)?,
                weights: base,
                layers,
                current: Cell::new(None),
            })
        } else {
            None
        };
        let gemm = if std::env::var_os("BFMOE_NO_GEMM").is_some() {
            None
        } else {
            Gemm::new(&device, longest)
        };
        device.synchronize()?;
        Ok(Self {
            device,
            kernels,
            layers,
            _weights: weights,
            output_norm,
            output,
            scratch,
            gemm,
            guest,
            profile: std::env::var_os("BFMOE_PROFILE").map(|_| {
                RefCell::new(Profile {
                    seconds: [0.0; PHASES.len()],
                    last: std::time::Instant::now(),
                    tokens: 0,
                })
            }),
            positions,
        })
    }

    pub fn cpu_expert_layers(&self) -> usize {
        self.layers
            .iter()
            .flatten()
            .filter(|l| matches!(l.ffn, GpuBlock::Moe { experts: None, .. }))
            .count()
    }

    pub fn name(&self) -> &str {
        &self.device.name
    }

    fn mul(
        &self,
        w: &Weights,
        x: DevicePtr,
        y: DevicePtr,
        tokens: usize,
        mode: u32,
    ) -> Result<(), EngineError> {
        multiply(&self.device, w, x, y, tokens, mode, self.gemm.as_ref())
    }

    fn norm(
        &self,
        src: DevicePtr,
        weight: &Slice,
        dst: DevicePtr,
        rows: usize,
        eps: f32,
    ) -> Result<(), EngineError> {
        let args = [
            Arg::Ptr(src),
            Arg::Ptr(weight.ptr),
            Arg::Ptr(dst),
            Arg::U((weight.bytes / 4) as u32),
            Arg::F(eps),
        ];
        // SAFETY: длина строки равна длине весов, в `src` и `dst` есть `rows` строк.
        unsafe {
            self.device
                .launch(self.kernels.rms_norm, [rows as u32, 1], 128, &args)
        }
    }

    /// `dst[i] += src[i % len]`.
    fn add(&self, dst: DevicePtr, src: DevicePtr, n: usize, len: usize) -> Result<(), EngineError> {
        let args = [
            Arg::Ptr(dst),
            Arg::Ptr(src),
            Arg::U(n as u32),
            Arg::U(len as u32),
        ];
        // SAFETY: `dst` вмещает `n` чисел, `src` — `len`.
        unsafe {
            self.device
                .launch(self.kernels.add_to, [n.div_ceil(256) as u32, 1], 256, &args)
        }
    }

    /// FFN от `src`; `mode` — записать в `out` или прибавить.
    fn ffn(
        &self,
        f: &GpuFfn,
        src: DevicePtr,
        out: DevicePtr,
        tokens: usize,
        mode: u32,
        swiglu_oai: bool,
    ) -> Result<(), EngineError> {
        let gate = self.scratch.gate.ptr;
        self.mul(&f.gate, src, gate, tokens, STORE)?;
        // смещения gate и up прибавляются до активации, поэтому слитый режим GATE им не подходит
        if swiglu_oai || f.gate_bias.is_some() || f.up_bias.is_some() {
            let kernel = if swiglu_oai {
                self.kernels.swiglu_oai
            } else {
                self.kernels.swiglu_silu
            };
            let up = self.scratch.up.ptr;
            self.mul(&f.up, src, up, tokens, STORE)?;
            let n = tokens * f.gate.rows;
            let pointer = |b: &Option<Slice>| Arg::Ptr(b.as_ref().map_or(0, |b| b.ptr));
            let args = [
                Arg::Ptr(gate),
                Arg::Ptr(up),
                pointer(&f.gate_bias),
                pointer(&f.up_bias),
                Arg::U(n as u32),
                Arg::U(f.gate.rows as u32),
            ];
            // SAFETY: в `gate` и `up` по `n` чисел, смещения длиной в строку.
            unsafe {
                self.device
                    .launch(kernel, [n.div_ceil(256) as u32, 1], 256, &args)?;
            }
        } else {
            self.mul(&f.up, src, gate, tokens, GATE)?;
        }
        self.mul(&f.down, gate, out, tokens, mode)
    }

    /// Закрывает фазу профиля: время с прошлой отметки идёт в `phase`.
    fn mark(&self, phase: usize) -> Result<(), EngineError> {
        if let Some(p) = &self.profile {
            self.device.synchronize()?;
            let mut p = p.borrow_mut();
            let now = std::time::Instant::now();
            p.seconds[phase] += now.duration_since(p.last).as_secs_f64();
            p.last = now;
        }
        Ok(())
    }

    /// Печатает и обнуляет профиль после прохода по `tokens` токенам.
    fn report(&self, tokens: usize) {
        let Some(p) = &self.profile else { return };
        let mut p = p.borrow_mut();
        p.tokens += tokens;
        let total: f64 = p.seconds.iter().sum();
        let parts: Vec<String> = PHASES
            .iter()
            .zip(p.seconds)
            .filter(|(_, t)| *t > 0.0)
            .map(|(name, t)| bflink_i18n::trs(format!("{name} {:.0} мс", t * 1e3)))
            .collect();
        eprintln!(
            "bfmoe профиль: {} токенов, {:.0} мс: {}",
            p.tokens,
            total * 1e3,
            parts.join(", ")
        );
        p.seconds = [0.0; PHASES.len()];
        p.tokens = 0;
    }

    /// Кладёт экспертов слоя `index` в гостевой буфер; `false` — этому слою он не подходит.
    fn guest_load(&self, index: usize) -> Result<bool, EngineError> {
        let Some(guest) = &self.guest else {
            return Ok(false);
        };
        let Some((bytes, table)) = guest.layers.get(&index) else {
            return Ok(false);
        };
        if guest.current.get() != Some(index) {
            guest.current.set(None); // если перенос оборвётся, буфер не считается заполненным
            self.device.upload(guest.weights.ptr, bytes)?;
            self.device.upload(guest.table.ptr, table)?;
            guest.current.set(Some(index));
        }
        Ok(true)
    }

    /// Все выбранные эксперты слоя тремя запусками (на промпте — пятью): `scratch.h` → `scratch.y`.
    fn expert_batch(
        &self,
        table: Slice,
        wanted: &[Vec<(usize, f32)>],
        tokens: usize,
        hidden: usize,
        width: usize,
    ) -> Result<(), EngineError> {
        // слоты идут подряд по экспертам; группы по одному токену считает узкое ядро
        let mut wide: Vec<(usize, &[(usize, f32)])> = Vec::new();
        let mut single: Vec<(usize, &[(usize, f32)])> = Vec::new();
        for (e, list) in wanted.iter().enumerate() {
            for chunk in list.chunks(Q8_WIDE) {
                if chunk.len() > 1 {
                    wide.push((e, chunk));
                } else {
                    single.push((e, chunk));
                }
            }
        }
        let items: usize = wanted.iter().map(Vec::len).sum();
        let used = items / tokens;
        let (mut groups, mut slot_token, mut weights) = (Vec::new(), Vec::new(), Vec::new());
        // физический слот каждого назначения (эксперт, токен)
        let mut slot_of = vec![Vec::new(); wanted.len()];
        for &(e, list) in wide.iter().chain(&single) {
            groups.extend([e as u32, slot_token.len() as u32, list.len() as u32]);
            for &(token, weight) in list {
                slot_of[e].push((token, slot_token.len() as u32));
                slot_token.push(token as u32);
                weights.push(weight.to_bits());
            }
        }
        // складываем по возрастанию номера эксперта, как процессор, независимо от групп
        let mut slots = vec![0u32; items];
        let mut filled = vec![0usize; tokens];
        for list in &slot_of {
            for &(token, slot) in list {
                slots[token * used + filled[token]] = slot;
                filled[token] += 1;
            }
        }
        // одна загрузка на все четыре списка
        let at = [
            0,
            groups.len(),
            groups.len() + items,
            groups.len() + 2 * items,
        ];
        let plan: Vec<u32> = [groups, slot_token, weights, slots].concat();
        self.device.upload(self.scratch.plan.ptr, &plan)?;
        self.expert_run(
            table,
            at,
            (single.len(), wide.len()),
            used,
            tokens,
            hidden,
            width,
        )
    }

    /// Запуски по плану в `scratch.plan`: `at` — начала четырёх списков, `groups` — сколько
    /// групп по одному токену и сколько широких (широкие идут первыми).
    #[allow(clippy::too_many_arguments)]
    fn expert_run(
        &self,
        table: Slice,
        at: [usize; 4],
        (single, wide): (usize, usize),
        used: usize,
        tokens: usize,
        hidden: usize,
        width: usize,
    ) -> Result<(), EngineError> {
        let s = &self.scratch;
        let list = |i: usize| s.plan.ptr + (at[i] * 4) as u64;
        let counts = [(single, wide), (wide, 0)];
        for up in [true, false] {
            for (width_index, &(count, first)) in counts.iter().enumerate() {
                let kernels = self.kernels.expert[width_index];
                let (per_block, threads) = block_shape(width_index == 1);
                let (kernel, x, y, rows, cols) = if up {
                    (kernels.0, s.h.ptr, s.hidden.ptr, hidden, width)
                } else {
                    (kernels.1, s.hidden.ptr, s.outputs.ptr, width, hidden)
                };
                let args = [
                    Arg::Ptr(list(0) + (first * 12) as u64),
                    Arg::Ptr(table.ptr),
                    Arg::Ptr(list(1)),
                    Arg::Ptr(x),
                    Arg::Ptr(y),
                    Arg::U(rows as u32),
                    Arg::U(cols as u32),
                ];
                // SAFETY: таблица содержит всех экспертов слоя, слоты меньше `items`,
                // а `hidden` и `outputs` вмещают все слоты.
                unsafe {
                    self.device.launch(
                        kernel,
                        [rows.div_ceil(per_block) as u32, count as u32],
                        threads,
                        &args,
                    )?;
                }
            }
        }
        let args = [
            Arg::Ptr(s.outputs.ptr),
            Arg::Ptr(s.y.ptr),
            Arg::Ptr(list(3)),
            Arg::Ptr(list(2)),
            Arg::U(used as u32),
            Arg::U(width as u32),
        ];
        // SAFETY: у каждого токена `used` слотов, `y` вмещает `tokens` строк.
        unsafe {
            self.device
                .launch(self.kernels.expert_sum, [tokens as u32, 1], 256, &args)
        }
    }

    /// Эксперты на карте по одному: `scratch.h` → `scratch.y`.
    fn experts(
        &self,
        experts: &[GpuFfn],
        wanted: &[Vec<(usize, f32)>],
        tokens: usize,
        width: usize,
        swiglu_oai: bool,
    ) -> Result<(), EngineError> {
        let s = &self.scratch;
        self.device.zero(s.y.ptr, tokens * width)?;
        for (expert, wanted) in experts.iter().zip(wanted) {
            if wanted.is_empty() {
                continue;
            }
            let (index, weight): (Vec<u32>, Vec<f32>) =
                wanted.iter().map(|&(t, w)| (t as u32, w)).unzip();
            self.device.upload(s.index.ptr, &index)?;
            self.device.upload(s.weight.ptr, &weight)?;
            let count = index.len() as u32;
            // эксперту достались все токены порции (при генерации — всегда): копировать нечего
            let input = if index.len() == tokens {
                s.h.ptr
            } else {
                let gather = [
                    Arg::Ptr(s.picked.ptr),
                    Arg::Ptr(s.h.ptr),
                    Arg::Ptr(s.index.ptr),
                    Arg::U(width as u32),
                ];
                // SAFETY: номера токенов меньше `tokens`, в `picked` есть место под `count` строк.
                unsafe {
                    self.device
                        .launch(self.kernels.gather, [count, 1], 128, &gather)?;
                }
                s.picked.ptr
            };
            self.ffn(
                expert,
                input,
                s.expert_out.ptr,
                index.len(),
                STORE,
                swiglu_oai,
            )?;
            let scatter = [
                Arg::Ptr(s.y.ptr),
                Arg::Ptr(s.expert_out.ptr),
                Arg::Ptr(s.index.ptr),
                Arg::Ptr(s.weight.ptr),
                Arg::U(width as u32),
                Arg::Ptr(expert.down_bias.as_ref().map_or(0, |b| b.ptr)),
            ];
            // SAFETY: номера разные и меньше `tokens`, ширина строк и смещения совпадает.
            unsafe {
                self.device
                    .launch(self.kernels.scatter_add, [count, 1], 128, &scatter)?;
            }
        }
        Ok(())
    }

    /// Один слой; вход и выход в `scratch.x`.
    #[allow(clippy::too_many_arguments)]
    fn layer(
        &self,
        model: &Model,
        index: usize,
        layer: &GpuLayer,
        source: &Layer,
        past: usize,
        tokens: usize,
        pool: &Pool,
    ) -> Result<(), EngineError> {
        let c = &model.config;
        let s = &self.scratch;
        let d = c.head_dim;
        self.mark(0)?;
        self.norm(s.x.ptr, &layer.attn_norm, s.h.ptr, tokens, c.rms_eps)?;

        // ключи и значения пишутся сразу в кэш, на свои позиции
        let kv_row = c.n_kv_head * d;
        let at = (past * kv_row * 4) as u64;
        let (keys, values) = (layer.key_cache.ptr + at, layer.value_cache.ptr + at);
        let projections = [
            (&layer.q, s.q.ptr, &layer.q_bias, &layer.q_norm, c.n_head),
            (&layer.k, keys, &layer.k_bias, &layer.k_norm, c.n_kv_head),
            (&layer.v, values, &layer.v_bias, &None, c.n_kv_head),
        ];
        for (w, out, bias, norm, heads) in projections {
            self.mul(w, s.h.ptr, out, tokens, STORE)?;
            if let Some(b) = bias {
                self.add(out, b.ptr, tokens * w.rows, w.rows)?;
            }
            if let Some(weight) = norm {
                self.norm(out, weight, out, tokens * heads, c.rms_eps)?;
            }
        }
        for (data, heads) in [(s.q.ptr, c.n_head), (keys, c.n_kv_head)] {
            let args = [
                Arg::Ptr(data),
                Arg::Ptr(s.angles.ptr),
                Arg::U((c.rope_dim / 2) as u32),
                Arg::U(d as u32),
                Arg::U(heads as u32),
                Arg::U(u32::from(c.rope_neox)),
            ];
            // SAFETY: в `data` `tokens * heads` строк по `d`, в таблице — углы всех токенов.
            unsafe {
                self.device
                    .launch(self.kernels.rope, [(tokens * heads) as u32, 1], 64, &args)?;
            }
        }
        let args = [
            Arg::Ptr(s.q.ptr),
            Arg::Ptr(layer.key_cache.ptr),
            Arg::Ptr(layer.value_cache.ptr),
            Arg::Ptr(s.joined.ptr),
            Arg::U(d as u32),
            Arg::U(c.n_head as u32),
            Arg::U(c.n_kv_head as u32),
            Arg::U(past as u32),
            Arg::F(1.0 / (d as f32).sqrt()),
            Arg::Ptr(layer.sinks.as_ref().map_or(0, |b| b.ptr)),
            Arg::U(source.window.unwrap_or(0) as u32),
        ];
        // SAFETY: `past + tokens <= positions <= MAX_POSITIONS`, кэш и общая память вмещают.
        unsafe {
            self.device.launch(
                self.kernels.attention,
                [c.n_head as u32, tokens as u32],
                256,
                &args,
            )?;
        }
        self.mul(&layer.o, s.joined.ptr, s.x.ptr, tokens, ADD)?;
        if let Some(b) = &layer.o_bias {
            self.add(s.x.ptr, b.ptr, tokens * c.n_embd, c.n_embd)?;
        }

        self.norm(s.x.ptr, &layer.ffn_norm, s.h.ptr, tokens, c.rms_eps)?;
        self.mark(1)?;
        match (&layer.ffn, &source.ffn) {
            (GpuBlock::Dense(f), _) => {
                self.ffn(f, s.h.ptr, s.x.ptr, tokens, ADD, false)?;
                self.mark(7)
            }
            (
                GpuBlock::Moe {
                    router,
                    experts,
                    table,
                    router_bias: bias_on_card,
                },
                Block::Moe {
                    router_bias,
                    experts: on_cpu,
                    ..
                },
            ) => {
                self.mul(router, s.h.ptr, s.scores.ptr, tokens, STORE)?;
                // один токен и все эксперты слоя на карте: выбор там же, без ожидания процессора
                if let (1, Some(experts), Some(table)) = (tokens, experts, *table) {
                    let used = c.n_expert_used;
                    let args = [
                        Arg::Ptr(s.scores.ptr),
                        Arg::Ptr(bias_on_card.map_or(0, |b| b.ptr)),
                        Arg::Ptr(s.plan.ptr),
                        Arg::U(on_cpu.len() as u32),
                        Arg::U(used as u32),
                    ];
                    // SAFETY: в `scores` оценки всех экспертов, `plan` вмещает план одного токена.
                    unsafe {
                        self.device
                            .launch(self.kernels.route_one, [1, 1], 32, &args)?;
                    }
                    let at = [0, 3 * used, 4 * used, 5 * used];
                    let hidden = experts[0].gate.rows;
                    self.expert_run(table, at, (used, 0), used, 1, hidden, c.n_embd)?;
                    return self.add(s.x.ptr, s.y.ptr, c.n_embd, c.n_embd);
                }
                let mut scores = vec![0.0; tokens * on_cpu.len()];
                self.device.download(&mut scores, s.scores.ptr)?;
                add_bias(&mut scores, router_bias);
                let wanted = route(&scores, on_cpu.len(), c.n_expert_used);
                let n = tokens * c.n_embd;
                self.mark(2)?;
                match experts {
                    Some(experts) if table.is_some() => {
                        let hidden = experts[0].gate.rows;
                        if let Some(table) = *table {
                            self.expert_batch(table, &wanted, tokens, hidden, c.n_embd)?;
                        }
                        self.mark(3)?;
                    }
                    Some(experts) => {
                        self.experts(experts, &wanted, tokens, c.n_embd, c.swiglu_oai)?;
                    }
                    None if tokens >= GUEST_MIN && self.guest_load(index)? => {
                        self.mark(4)?;
                        let guest = self.guest.as_ref().expect(bflink_i18n::tr("guest_load проверил"));
                        let table = Slice {
                            ptr: guest.table.ptr,
                            bytes: on_cpu.len() * EXPERT_ROW * 8,
                        };
                        let hidden = on_cpu[0].gate.rows;
                        self.expert_batch(table, &wanted, tokens, hidden, c.n_embd)?;
                        self.mark(5)?;
                    }
                    None => {
                        let mut h = vec![0.0; n];
                        self.device.download(&mut h, s.h.ptr)?;
                        let y = run_experts(on_cpu, &wanted, &h, c.n_embd, c.swiglu_oai, pool);
                        self.device.upload(s.y.ptr, &y)?;
                        self.mark(6)?;
                    }
                }
                self.add(s.x.ptr, s.y.ptr, n, n)
            }
            (GpuBlock::Moe { .. }, Block::Dense(_)) => Err(EngineError::Model(
                bflink_i18n::tr("слои на карте и в модели не совпадают").into(),
            )),
        }
    }

    /// Токены начиная с позиции `past`; логиты после последнего.
    pub fn feed(
        &self,
        model: &Model,
        past: usize,
        tokens: &[u32],
        pool: &Pool,
    ) -> Result<Vec<f32>, EngineError> {
        let c = &model.config;
        if past + tokens.len() > self.positions {
            return Err(EngineError::Request(bflink_i18n::trs(format!(
                "диалог длиннее {} позиций KV-кэша на видеокарте",
                self.positions
            ))));
        }
        self.device.current()?;
        let mut past = past;
        let mut logits = vec![0.0; c.n_vocab];
        for batch in tokens.chunks(BATCH) {
            let n = batch.len();
            let mut x = vec![0.0; n * c.n_embd];
            for (&t, row) in batch.iter().zip(x.chunks_mut(c.n_embd)) {
                model.token_embd.row_to(t as usize, row);
            }
            self.device.upload(self.scratch.x.ptr, &x)?;
            let angles: Vec<f32> = rope_angles(past, n, c)
                .into_iter()
                .flat_map(|(sin, cos)| [sin, cos])
                .collect();
            self.device.upload(self.scratch.angles.ptr, &angles)?;
            self.layers_in(model, 0..model.layers.len(), past, n, pool)?;
            past += n;
        }
        // нужна только последняя строка
        let n = tokens.len() % BATCH;
        let n = if n == 0 { BATCH } else { n };
        let s = &self.scratch;
        let last = s.x.ptr + ((n - 1) * c.n_embd * 4) as u64;
        self.head(model, last, &mut logits)?;
        self.mark(0)?;
        self.report(tokens.len());
        Ok(logits)
    }

    /// Свои слои из `range` над активациями в `scratch.x` (`n` строк).
    fn layers_in(
        &self,
        model: &Model,
        range: std::ops::Range<usize>,
        past: usize,
        n: usize,
        pool: &Pool,
    ) -> Result<(), EngineError> {
        for i in range {
            let layer = self.layers[i].as_ref().ok_or_else(|| {
                EngineError::Request(bflink_i18n::trs(format!("слой {i} не загружен на эту видеокарту")))
            })?;
            self.layer(model, i, layer, &model.layers[i], past, n, pool)?;
        }
        Ok(())
    }

    fn head(&self, model: &Model, last: DevicePtr, logits: &mut [f32]) -> Result<(), EngineError> {
        let c = &model.config;
        let output = self
            .output
            .as_ref()
            .ok_or_else(|| EngineError::Request(bflink_i18n::tr("у воркера нет выходной матрицы").into()))?;
        let s = &self.scratch;
        self.norm(last, &self.output_norm, s.last.ptr, 1, c.rms_eps)?;
        self.mul(output, s.last.ptr, s.logits.ptr, 1, STORE)?;
        self.device.download(logits, s.logits.ptr)?;
        Ok(())
    }

    /// Слои `range` над готовыми активациями `x` (строка на токен) — участок кластера.
    pub fn forward(
        &self,
        model: &Model,
        range: std::ops::Range<usize>,
        past: usize,
        x: &mut [f32],
        pool: &Pool,
    ) -> Result<(), EngineError> {
        let c = &model.config;
        let n = x.len() / c.n_embd;
        if past + n > self.positions {
            return Err(EngineError::Request(bflink_i18n::trs(format!(
                "диалог длиннее {} позиций KV-кэша на видеокарте",
                self.positions
            ))));
        }
        self.device.current()?;
        let mut past = past;
        for chunk in x.chunks_mut(BATCH * c.n_embd) {
            let n = chunk.len() / c.n_embd;
            self.device.upload(self.scratch.x.ptr, chunk)?;
            let angles: Vec<f32> = rope_angles(past, n, c)
                .into_iter()
                .flat_map(|(sin, cos)| [sin, cos])
                .collect();
            self.device.upload(self.scratch.angles.ptr, &angles)?;
            self.layers_in(model, range.clone(), past, n, pool)?;
            self.device.download(chunk, self.scratch.x.ptr)?;
            past += n;
        }
        Ok(())
    }

    /// Логиты по последней строке активаций.
    pub fn logits(&self, model: &Model, last: &[f32]) -> Result<Vec<f32>, EngineError> {
        self.device.current()?;
        let mut logits = vec![0.0; model.config.n_vocab];
        self.device.upload(self.scratch.h.ptr, last)?;
        self.head(model, self.scratch.h.ptr, &mut logits)?;
        Ok(logits)
    }
}

/// Есть ли вообще чем считать на видеокарте.
pub fn available() -> Result<String, EngineError> {
    let device = Device::open()?;
    // заодно проверяем, что драйвер принимает ядра
    device.compile(&ptx::source())?;
    Ok(device.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernels_compile_on_this_machine() {
        match available() {
            Ok(name) => println!("ядра собраны: {name}"),
            // без карты NVIDIA проверять нечего
            Err(e) if e.to_string().contains("nvcuda.dll") => println!("пропуск: {e}"),
            Err(e) => panic!("{e}"),
        }
    }

    /// Случайные байты блока, в которых все f16 — обычные числа порядка единицы.
    fn random_row(ggml_type: u32, bytes: usize, next: &mut impl FnMut() -> u8) -> Vec<u8> {
        if ggml_type == 0 {
            return (0..bytes / 4)
                .flat_map(|_| ((f32::from(next()) - 128.0) / 64.0).to_le_bytes())
                .collect();
        }
        let mut row: Vec<u8> = (0..bytes).map(|_| next()).collect();
        // где в блоке лежат f16
        let (block, halves): (usize, Vec<usize>) = match ggml_type {
            1 => (2, vec![0]),
            8 => (34, vec![0]),
            2 | 20 => (18, vec![0]),
            12 => (144, vec![0, 2]),
            39 => {
                // первый байт блока — двоичный порядок
                for b in row.chunks_mut(17) {
                    b[0] = 122 + (b[0] & 7);
                }
                return row;
            }
            13 => (176, vec![0, 2]),
            _ => (210, vec![208]),
        };
        for b in row.chunks_mut(block) {
            for &at in &halves {
                b[at + 1] = 0x3c | (b[at + 1] & 0x83);
            }
        }
        row
    }

    #[test]
    fn every_format_multiplies_like_the_unpacked_matrix() {
        let device = match Device::open() {
            Ok(d) => d,
            Err(e) if e.to_string().contains("nvcuda.dll") => return println!("пропуск: {e}"),
            Err(e) => panic!("{e}"),
        };
        let module = device.compile(&ptx::source()).unwrap();
        let mul = FORMATS
            .iter()
            .map(|&(ty, name)| (ty, module.kernel(name).unwrap()))
            .collect();
        let q8 = [0, 1].map(|i| module.kernel(Q8_KERNELS[i].1).unwrap());
        let mxfp4 = [0, 1].map(|i| module.kernel(MXFP4_KERNELS[i].1).unwrap());
        let up = Upload {
            device: &device,
            mul: &mul,
            q8,
            mxfp4,
            arena: RefCell::default(),
            swiglu_oai: false,
        };
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u8
        };
        // строк не кратно восьми; токенов — полная группа и остаток
        let (rows, cols, tokens) = (43, 768, 7);
        for (ggml_type, name) in FORMATS.into_iter().chain([(39, "mxfp4")]) {
            let row_bytes = crate::tensor::byte_size(ggml_type, cols as u64).unwrap() as usize;
            let raw: Vec<u8> = (0..rows)
                .flat_map(|_| random_row(ggml_type, row_bytes, &mut next))
                .collect();
            let exact = crate::tensor::dequantize(ggml_type, &raw);
            let m = Mat::from_raw(ggml_type, cols, rows, &raw).unwrap();
            let w = up.weights(&m).unwrap();
            let x: Vec<f32> = (0..tokens * cols)
                .map(|_| (f32::from(next()) - 128.0) / 128.0)
                .collect();
            let before: Vec<f32> = (0..tokens * rows)
                .map(|_| (f32::from(next()) - 128.0) / 32.0)
                .collect();
            let (xs, ys) = (up.vector(&x).unwrap(), up.vector(&before).unwrap());
            for mode in [STORE, ADD, GATE] {
                device.upload(ys.ptr, &before).unwrap();
                multiply(&device, &w, xs.ptr, ys.ptr, tokens, mode, None).unwrap();
                let mut got = vec![0.0; tokens * rows];
                device.download(&mut got, ys.ptr).unwrap();
                for (i, &got) in got.iter().enumerate() {
                    let (token, row) = (i / rows, i % rows);
                    let weights = &exact[row * cols..][..cols];
                    let pairs = weights.iter().zip(&x[token * cols..][..cols]);
                    let sum: f32 = pairs.clone().map(|(w, x)| w * x).sum();
                    // допуск — от величины слагаемых, а не суммы
                    let size: f32 = pairs.map(|(w, x)| (w * x).abs()).sum();
                    let old = before[i];
                    let silu = old / (1.0 + (-old).exp());
                    let (want, size) = match mode {
                        STORE => (sum, size),
                        ADD => (sum + old, size + old.abs()),
                        _ => (sum * silu, size * silu.abs()),
                    };
                    assert!(
                        (got - want).abs() <= 1e-4 * size.max(1e-3),
                        "{name}, режим {mode}, токен {token}, строка {row}: {got} вместо {want}"
                    );
                }
            }
        }
    }

    /// Плиточное `Q8_0`: эталон повторяет перевод активаций в int8 теми же действиями.
    #[test]
    fn q8_gemm_matches_quantized_reference() {
        let Ok(device) = Device::open() else {
            println!("пропуск: нет видеокарты");
            return;
        };
        let cols = 768;
        let Some(gemm) = Gemm::new(&device, cols) else {
            println!("пропуск: карта старше sm_61");
            return;
        };
        let module = device.compile(&ptx::source()).unwrap();
        let mul = FORMATS
            .iter()
            .map(|&(ty, name)| (ty, module.kernel(name).unwrap()))
            .collect();
        let up = Upload {
            device: &device,
            mul: &mul,
            q8: [0, 1].map(|i| module.kernel(Q8_KERNELS[i].1).unwrap()),
            mxfp4: [0, 1].map(|i| module.kernel(MXFP4_KERNELS[i].1).unwrap()),
            arena: RefCell::default(),
            swiglu_oai: false,
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u8
        };
        // строк не кратно плитке; токенов — меньше плитки, ровно плитка и больше
        let rows = 75;
        let row_bytes = crate::tensor::byte_size(8, cols as u64).unwrap() as usize;
        let raw: Vec<u8> = (0..rows)
            .flat_map(|_| random_row(8, row_bytes, &mut next))
            .collect();
        let exact = crate::tensor::dequantize(8, &raw);
        let w = up
            .weights(&Mat::from_raw(8, cols, rows, &raw).unwrap())
            .unwrap();
        for tokens in [9, 64, 100] {
            let mut x: Vec<f32> = (0..tokens * cols)
                .map(|_| (f32::from(next()) - 128.0) / 64.0)
                .collect();
            x[5] = 0.0; // блок не целиком нулевой, но с нулём
            x[cols..cols + 32].fill(0.0); // целиком нулевой блок
            let quantized: Vec<f32> = x
                .chunks(32)
                .flat_map(|b| {
                    let m = b.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                    let d = m / 127.0;
                    let inv = if m == 0.0 { 0.0 } else { 127.0 / m };
                    b.iter().map(move |v| (v * inv).round_ties_even() * d)
                })
                .collect();
            let before: Vec<f32> = (0..tokens * rows)
                .map(|_| (f32::from(next()) - 128.0) / 32.0)
                .collect();
            let (xs, ys) = (up.vector(&x).unwrap(), up.vector(&before).unwrap());
            for mode in [STORE, ADD, GATE] {
                device.upload(ys.ptr, &before).unwrap();
                multiply(&device, &w, xs.ptr, ys.ptr, tokens, mode, Some(&gemm)).unwrap();
                let mut got = vec![0.0; tokens * rows];
                device.download(&mut got, ys.ptr).unwrap();
                for (i, &got) in got.iter().enumerate() {
                    let (token, row) = (i / rows, i % rows);
                    let pairs = exact[row * cols..][..cols]
                        .iter()
                        .zip(&quantized[token * cols..][..cols]);
                    let sum: f32 = pairs.clone().map(|(w, x)| w * x).sum();
                    let size: f32 = pairs.map(|(w, x)| (w * x).abs()).sum();
                    let old = before[i];
                    let silu = old / (1.0 + (-old).exp());
                    let (want, size) = match mode {
                        STORE => (sum, size),
                        ADD => (sum + old, size + old.abs()),
                        _ => (sum * silu, size * silu.abs()),
                    };
                    assert!(
                        (got - want).abs() <= 1e-4 * size.max(1e-3),
                        "токенов {tokens}, режим {mode}, токен {token}, строка {row}: {got} вместо {want}"
                    );
                }
            }
        }
    }
}
