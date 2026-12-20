//! Матрица весов в формате файла, деквантование и несколько функций над векторами.

use crate::kernel::{
    dot_f16, dot_f32, dot_mx, dot_mx_x4, dot_q4, dot_q4_x4, dot_q8, dot_q8_x4, mx_scale, QVec,
    IQ4_NL_VALUES, MXFP4_VALUES, Q4_0_VALUES,
};
use crate::kquant::{self, KType};
use crate::mapped::Bytes;
use crate::pool::Pool;

/// Матрица весов: `rows` строк по `cols` чисел (в GGUF `cols` — это `dims[0]`).
/// Данные не распаковываются: ядра читают их такими, какими они лежат в файле.
#[derive(Debug, Clone)]
pub struct Mat {
    pub rows: usize,
    pub cols: usize,
    data: Data,
}

#[derive(Debug, Clone)]
enum Data {
    F32(Vec<f32>),
    /// F16 и квантованные форматы: байты файла и номер типа ggml.
    Raw {
        ggml_type: u32,
        row_bytes: usize,
        bytes: Bytes,
    },
}

/// Меньше этого числа умножений будить потоки не стоит.
const PARALLEL_FROM: usize = 1 << 16;

impl Mat {
    /// `None` — тип не поддерживается или размер данных не совпадает с формой.
    pub fn from_raw(ggml_type: u32, cols: usize, rows: usize, raw: &[u8]) -> Option<Self> {
        Self::from_bytes(ggml_type, cols, rows, Bytes::Owned(raw.into()))
    }

    /// То же без копирования квантованных данных.
    pub fn from_bytes(ggml_type: u32, cols: usize, rows: usize, raw: Bytes) -> Option<Self> {
        let row_bytes = usize::try_from(byte_size(ggml_type, cols as u64)?).ok()?;
        if raw.len() != row_bytes.checked_mul(rows)? {
            return None;
        }
        let data = if ggml_type == 0 {
            Data::F32(dequantize(0, &raw))
        } else if LEGACY.contains(&ggml_type) {
            // редкие старые форматы: держим в F16, для него есть ядра и на CPU, и на карте
            let bytes: Vec<u8> = dequantize(ggml_type, &raw)
                .into_iter()
                .flat_map(|v| f32_to_f16(v).to_le_bytes())
                .collect();
            Data::Raw {
                ggml_type: 1,
                row_bytes: cols * 2,
                bytes: Bytes::Owned(bytes.into()),
            }
        } else {
            Data::Raw {
                ggml_type,
                row_bytes,
                bytes: raw,
            }
        };
        Some(Self { rows, cols, data })
    }

    /// Номер типа ggml, байт на строку и сами байты: так матрица уходит на видеокарту.
    pub(crate) fn stored(&self) -> (u32, usize, std::borrow::Cow<'_, [u8]>) {
        match &self.data {
            Data::F32(v) => (
                0,
                self.cols * 4,
                v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            ),
            Data::Raw {
                ggml_type,
                row_bytes,
                bytes,
            } => (*ggml_type, *row_bytes, bytes.to_vec().into()),
        }
    }

    /// Строка `i` в f32 (таблица эмбеддингов).
    pub fn row_to(&self, i: usize, out: &mut [f32]) {
        match &self.data {
            Data::F32(v) => out.copy_from_slice(&v[i * self.cols..][..self.cols]),
            Data::Raw {
                ggml_type,
                row_bytes,
                bytes,
            } => out.copy_from_slice(&dequantize(
                *ggml_type,
                &bytes[i * row_bytes..][..*row_bytes],
            )),
        }
    }

    /// Строка `row`, умноженная на каждый из векторов.
    fn row_products(&self, row: usize, x: &[f32], quantized: &[QVec], out: &mut [f32]) {
        let dense = |t: usize| &x[t * self.cols..][..self.cols];
        match &self.data {
            Data::F32(v) => {
                let w = &v[row * self.cols..][..self.cols];
                for (t, o) in out.iter_mut().enumerate() {
                    *o = dot_f32(w, dense(t));
                }
            }
            Data::Raw {
                ggml_type,
                row_bytes,
                bytes,
            } => {
                // веса читаются по четыре вектора за проход, остаток по одному
                let w = &bytes[row * row_bytes..][..*row_bytes];
                if *ggml_type == 1 {
                    for (t, o) in out.iter_mut().enumerate() {
                        *o = dot_f16(w, dense(t));
                    }
                    return;
                }
                let (fours, rest) = quantized.as_chunks::<4>();
                let (out4, out_rest) = out.split_at_mut(fours.len() * 4);
                let out4 = out4.as_chunks_mut::<4>().0;
                if let Some(kind) = KType::from_ggml(*ggml_type) {
                    for (o, x) in out4.iter_mut().zip(fours) {
                        *o = kquant::dot(kind, w, x);
                    }
                    for (o, x) in out_rest.iter_mut().zip(rest) {
                        *o = kquant::dot(kind, w, std::array::from_ref(x))[0];
                    }
                    return;
                }
                if *ggml_type == 39 {
                    for (o, x) in out4.iter_mut().zip(fours) {
                        *o = dot_mx_x4(w, x);
                    }
                    for (o, x) in out_rest.iter_mut().zip(rest) {
                        *o = dot_mx(w, x);
                    }
                    return;
                }
                let values = if *ggml_type == 2 {
                    &Q4_0_VALUES
                } else {
                    &IQ4_NL_VALUES
                };
                for (o, x) in out4.iter_mut().zip(fours) {
                    *o = match ggml_type {
                        8 => dot_q8_x4(w, x),
                        _ => dot_q4_x4(w, values, x),
                    };
                }
                for (o, x) in out_rest.iter_mut().zip(rest) {
                    *o = match ggml_type {
                        8 => dot_q8(w, x),
                        _ => dot_q4(w, values, x),
                    };
                }
            }
        }
    }

    /// `x` — `n` векторов по `cols`; результат — `n` векторов по `rows`.
    pub fn mul(&self, x: &[f32], pool: &Pool) -> Vec<f32> {
        let n = x.len() / self.cols;
        let mut out = vec![0.0; n * self.rows];
        if out.is_empty() {
            return out;
        }
        // квантованным весам нужен квантованный вектор: делаем один раз на токен
        let quantized: Vec<QVec> = match &self.data {
            Data::Raw { ggml_type, .. } if *ggml_type != 1 => {
                x.chunks_exact(self.cols).map(QVec::new).collect()
            }
            _ => Vec::new(),
        };
        // Обход по строкам весов: строка читается один раз и умножается на все токены.
        // Поэтому считаем в порядке «строка, токен», а в конце переставляем.
        let fill = |first: usize, part: &mut [f32]| {
            for (i, results) in part.chunks_mut(n).enumerate() {
                self.row_products(first + i, x, &quantized, results);
            }
        };
        let mut by_row = vec![0.0; out.len()];
        if out.len() * self.cols < PARALLEL_FROM {
            fill(0, &mut by_row);
        } else {
            // кусков больше, чем потоков: медленный поток не задерживает остальных
            let rows = self.rows.div_ceil(pool.threads() * 4).max(1);
            pool.chunks(&mut by_row, rows * n, |i, part| fill(i * rows, part));
        }
        if n == 1 {
            return by_row;
        }
        for (row, results) in by_row.chunks(n).enumerate() {
            for (token, &v) in results.iter().enumerate() {
                out[token * self.rows + row] = v;
            }
        }
        out
    }
}

pub fn rms_norm(x: &mut [f32], weight: &[f32], eps: f32) {
    for v in x.chunks_mut(weight.len()) {
        let mean = v.iter().map(|a| a * a).sum::<f32>() / v.len() as f32;
        let scale = 1.0 / (mean + eps).sqrt();
        for (a, w) in v.iter_mut().zip(weight) {
            *a *= scale * w;
        }
    }
}

pub fn softmax(x: &mut [f32]) {
    let max = x.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.0;
    for v in x.iter_mut() {
        *v = (*v - max).exp();
        sum += *v;
    }
    for v in x.iter_mut() {
        *v /= sum;
    }
}

pub fn silu(x: f32) -> f32 {
    x / (1.0 + (-x).exp())
}

pub fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from(h >> 10) & 0x1f;
    let man = u32::from(h) & 0x3ff;
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, _) => {
            // денормализованное: man * 2^-24
            let v = man as f32 / 16_777_216.0;
            return if sign == 0 { v } else { -v };
        }
        (31, _) => sign | 0x7f80_0000 | (man << 13),
        _ => sign | ((exp + 112) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

/// Таблица значений квантования IQ4_NL из ggml.
const IQ4_NL: [f32; 16] = [
    -127.0, -104.0, -83.0, -65.0, -49.0, -35.0, -22.0, -10.0, 1.0, 13.0, 25.0, 38.0, 53.0, 69.0,
    89.0, 113.0,
];

/// Размер в байтах `n` элементов типа ggml; `None` — тип не поддерживается.
pub fn byte_size(ggml_type: u32, n: u64) -> Option<u64> {
    let blocks = |bytes: u64| n.is_multiple_of(32).then(|| n / 32 * bytes);
    match ggml_type {
        0 => n.checked_mul(4),
        1 => n.checked_mul(2),
        2 | 20 => blocks(18), // Q4_0, IQ4_NL
        8 => blocks(34),      // Q8_0
        3 => blocks(20),      // Q4_1
        6 => blocks(22),      // Q5_0
        7 => blocks(24),      // Q5_1
        39 => blocks(17),     // MXFP4
        _ => {
            let block = KType::from_ggml(ggml_type)?.block_bytes() as u64;
            n.is_multiple_of(256).then(|| n / 256 * block)
        }
    }
}

/// Q4_1, Q5_0, Q5_1: при загрузке переводятся в F16.
const LEGACY: [u32; 3] = [3, 6, 7];

/// f32 → f16 с округлением к ближайшему чётному.
pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let man = bits & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    // мантисса с неявной единицей; сдвиг до 10 бит (у денормализованных — больше)
    let (full, shift) = if e <= 0 {
        if e < -10 {
            return sign;
        }
        (man | 0x80_0000, (14 - e) as u32)
    } else {
        (man, 13)
    };
    let half = 1u32 << (shift - 1);
    let rest = full & ((1 << shift) - 1);
    let mut out = full >> shift;
    if rest > half || (rest == half && out & 1 == 1) {
        out += 1;
    }
    // перенос при округлении сам увеличит порядок
    let base = if e <= 0 { 0 } else { (e as u32) << 10 };
    sign | (base + out) as u16
}

/// Распаковывает данные тензора в f32. Длина `raw` должна быть равна `byte_size`.
pub fn dequantize(ggml_type: u32, raw: &[u8]) -> Vec<f32> {
    let half = |b: &[u8]| f16_to_f32(u16::from_le_bytes([b[0], b[1]]));
    match ggml_type {
        0 => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| f32::from_le_bytes(b))
            .collect(),
        1 => raw.as_chunks::<2>().0.iter().map(|b| half(b)).collect(),
        8 => {
            let mut out = Vec::with_capacity(raw.len() / 34 * 32);
            for block in raw.as_chunks::<34>().0 {
                let d = half(block);
                out.extend(block[2..].iter().map(|&q| f32::from(q as i8) * d));
            }
            out
        }
        39 => {
            let mut out = Vec::with_capacity(raw.len() / 17 * 32);
            for block in raw.as_chunks::<17>().0 {
                let d = mx_scale(block[0]);
                let value = |q: u8| f32::from(MXFP4_VALUES[usize::from(q)]) * d;
                out.extend(block[1..].iter().map(|&q| value(q & 0x0f)));
                out.extend(block[1..].iter().map(|&q| value(q >> 4)));
            }
            out
        }
        // Q4_1, Q5_0, Q5_1: масштаб f16, у *_1 ещё сдвиг m, у Q5 — 32 старших бита в qh
        3 | 6 | 7 => {
            let size = [20, 22, 24][[3, 6, 7].iter().position(|&t| t == ggml_type).unwrap_or(0)];
            let mut out = Vec::with_capacity(raw.len() / size * 32);
            for block in raw.chunks_exact(size) {
                let d = half(block);
                let (m, rest) = match ggml_type {
                    6 => (-16.0 * d, &block[2..]),
                    _ => (half(&block[2..]), &block[4..]),
                };
                let (qh, qs) = if ggml_type == 3 {
                    (0, rest)
                } else {
                    (
                        u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]),
                        &rest[4..],
                    )
                };
                let value = |q: u32| q as f32 * d + m;
                out.extend(
                    qs.iter()
                        .enumerate()
                        .map(|(j, &q)| value(u32::from(q & 15) | ((qh >> j) & 1) << 4)),
                );
                out.extend(
                    qs.iter()
                        .enumerate()
                        .map(|(j, &q)| value(u32::from(q >> 4) | ((qh >> (j + 16)) & 1) << 4)),
                );
            }
            out
        }
        // Q4_0 и IQ4_NL: младшие полубайты — первая половина блока, старшие — вторая.
        2 | 20 => {
            let value = |q: u8| {
                if ggml_type == 2 {
                    f32::from(q) - 8.0
                } else {
                    IQ4_NL[usize::from(q)]
                }
            };
            let mut out = Vec::with_capacity(raw.len() / 18 * 32);
            for block in raw.as_chunks::<18>().0 {
                let d = half(block);
                out.extend(block[2..].iter().map(|&q| value(q & 0x0f) * d));
                out.extend(block[2..].iter().map(|&q| value(q >> 4) * d));
            }
            out
        }
        _ => KType::from_ggml(ggml_type)
            .map(|kind| kquant::dequantize(kind, raw))
            .unwrap_or_default(),
    }
}

/// Softmax со «стоком» (`gpt-oss`): он участвует в знаменателе, но не получает веса наружу.
pub fn softmax_with_sink(x: &mut [f32], sink: f32) {
    let max = x.iter().copied().fold(sink, f32::max);
    let mut sum = (sink - max).exp();
    for v in x.iter_mut() {
        *v = (*v - max).exp();
        sum += *v;
    }
    x.iter_mut().for_each(|v| *v /= sum);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trip() {
        for h in 0..=0xffffu16 {
            let v = f16_to_f32(h);
            if v.is_nan() {
                continue;
            }
            assert_eq!(f32_to_f16(v), h, "{h:#06x}");
        }
        // посередине между 1 и следующим f16 — к чётному
        assert_eq!(f32_to_f16(1.0 + 2f32.powi(-11)), 0x3c00);
        assert_eq!(f32_to_f16(1.0 + 3.0 * 2f32.powi(-11)), 0x3c02);
    }

    #[test]
    fn legacy_blocks_unpack_like_ggml() {
        let d = 0x3800u16.to_le_bytes(); // 0.5
        let m = 0xbc00u16.to_le_bytes(); // -1
        let qs: Vec<u8> = (0..16u8).map(|j| j | (15 - j) << 4).collect();
        let qh = 0xa5c3_0f81u32.to_le_bytes();
        let expect = |j: usize, low: bool, hi: bool, d: f32, m: f32| {
            let nib = if low { j as u32 } else { 15 - j as u32 };
            (nib | u32::from(hi) << 4) as f32 * d + m
        };
        let bit = |k: usize| (0xa5c3_0f81u32 >> k) & 1 == 1;
        let q41 = dequantize(3, &[&d[..], &m, &qs].concat());
        let q50 = dequantize(6, &[&d[..], &qh, &qs].concat());
        let q51 = dequantize(7, &[&d[..], &m, &qh, &qs].concat());
        for j in 0..16 {
            assert_eq!(q41[j], expect(j, true, false, 0.5, -1.0));
            assert_eq!(q41[j + 16], expect(j, false, false, 0.5, -1.0));
            assert_eq!(q50[j], expect(j, true, bit(j), 0.5, -8.0));
            assert_eq!(q50[j + 16], expect(j, false, bit(j + 16), 0.5, -8.0));
            assert_eq!(q51[j], expect(j, true, bit(j), 0.5, -1.0));
            assert_eq!(q51[j + 16], expect(j, false, bit(j + 16), 0.5, -1.0));
        }
    }

    #[test]
    fn f16_values() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x0001), 2.0f32.powi(-24));
    }

    #[test]
    fn parallel_product_matches_single_thread() {
        let raw: Vec<u8> = (0..2048 * 512)
            .flat_map(|i| ((i % 17) as f32 * 0.1 - 0.8).to_le_bytes())
            .collect();
        let m = Mat::from_raw(0, 512, 2048, &raw).unwrap();
        let x: Vec<f32> = (0..512 * 3).map(|i| (i % 5) as f32).collect();
        assert_eq!(m.mul(&x, &Pool::new(1)), m.mul(&x, &Pool::new(8)));
    }

    #[test]
    fn raw_data_of_wrong_size_is_rejected() {
        assert!(Mat::from_raw(8, 64, 2, &[0; 135]).is_none());
        assert!(Mat::from_raw(8, 33, 1, &[0; 34]).is_none());
    }
}
