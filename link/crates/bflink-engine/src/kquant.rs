//! K-кванты llama.cpp: `Q4_K`, `Q5_K`, `Q6_K`.
//!
//! Блок — 256 чисел, это восемь «порций» по 32. У каждой половины порции (16 чисел) есть
//! множитель `a` и сдвиг `b`: значение равно `a * q - b`, где `q` — малое целое.
//! Порция ложится на тот же блок из 32 чисел, что и в [`QVec`], поэтому счёт целочисленный.

use crate::kernel::{simd, QVec};
use crate::tensor::f16_to_f32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KType {
    Q4,
    Q5,
    Q6,
}

impl KType {
    /// По номеру типа ggml.
    pub fn from_ggml(ggml_type: u32) -> Option<Self> {
        match ggml_type {
            12 => Some(Self::Q4),
            13 => Some(Self::Q5),
            14 => Some(Self::Q6),
            _ => None,
        }
    }

    /// Байт на блок из 256 чисел.
    pub fn block_bytes(self) -> usize {
        match self {
            Self::Q4 => 144,
            Self::Q5 => 176,
            Self::Q6 => 210,
        }
    }
}

fn half(bytes: &[u8]) -> f32 {
    f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Шестибитные масштаб и минимум порции `j` в `Q4_K` и `Q5_K`.
fn scale_min(j: usize, s: &[u8]) -> (u8, u8) {
    if j < 4 {
        (s[j] & 63, s[j + 4] & 63)
    } else {
        (
            (s[j + 4] & 0x0f) | ((s[j - 4] >> 6) << 4),
            (s[j + 4] >> 4) | ((s[j] >> 6) << 4),
        )
    }
}

/// Заголовок блока: множители и сдвиги половин всех восьми порций.
struct Header {
    a: [[f32; 2]; 8],
    b: [[f32; 2]; 8],
}

fn header(kind: KType, block: &[u8]) -> Header {
    let mut h = Header {
        a: [[0.0; 2]; 8],
        b: [[0.0; 2]; 8],
    };
    match kind {
        KType::Q4 | KType::Q5 => {
            let (d, dmin) = (half(block), half(&block[2..]));
            for u in 0..8 {
                let (scale, min) = scale_min(u, &block[4..16]);
                h.a[u] = [d * f32::from(scale); 2];
                h.b[u] = [dmin * f32::from(min); 2];
            }
        }
        KType::Q6 => {
            let d = half(&block[208..]);
            for u in 0..8 {
                let first = 192 + 8 * (u / 4) + 2 * (u % 4);
                h.a[u] = [first, first + 1].map(|i| d * f32::from(block[i] as i8));
                // числа хранятся со смещением 32
                h.b[u] = h.a[u].map(|a| a * 32.0);
            }
        }
    }
    h
}

/// Целые числа порции `u` по порядку, все неотрицательные.
fn values(kind: KType, block: &[u8], u: usize) -> [i8; 32] {
    std::array::from_fn(|l| {
        let v = match kind {
            // 32 байта на 64 числа: младшие полубайты, потом старшие
            KType::Q4 => (block[16 + 32 * (u / 2) + l] >> (4 * (u % 2))) & 0x0f,
            KType::Q5 => {
                let low = (block[48 + 32 * (u / 2) + l] >> (4 * (u % 2))) & 0x0f;
                let high = (block[16 + l] >> u) & 1;
                low | (high << 4)
            }
            KType::Q6 => {
                let (n, k) = (u / 4, u % 4);
                let low = (block[64 * n + 32 * (k % 2) + l] >> (4 * (k / 2))) & 0x0f;
                let high = (block[128 + 32 * n + l] >> (2 * k)) & 3;
                low | (high << 4)
            }
        };
        v as i8
    })
}

pub fn dequantize(kind: KType, raw: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(raw.len() / kind.block_bytes() * 256);
    for block in raw.chunks_exact(kind.block_bytes()) {
        let h = header(kind, block);
        for u in 0..8 {
            let q = values(kind, block, u);
            out.extend((0..32).map(|l| h.a[u][l / 16] * f32::from(q[l]) - h.b[u][l / 16]));
        }
    }
    out
}

/// Строка весов `w` на `N` векторов.
pub fn dot<const N: usize>(kind: KType, w: &[u8], x: &[QVec; N]) -> [f32; N] {
    let elements = w.len() / kind.block_bytes() * 256;
    assert!(x.iter().all(|v| v.q.len() >= elements));
    #[cfg(target_arch = "x86_64")]
    if simd() {
        // SAFETY: возможности процессора проверены, длины векторов тоже.
        return unsafe { avx2::dot(kind, w, x) };
    }
    dot_portable(kind, w, x)
}

fn dot_portable<const N: usize>(kind: KType, w: &[u8], x: &[QVec; N]) -> [f32; N] {
    let mut sums = [0.0f32; N];
    for (b, block) in w.chunks_exact(kind.block_bytes()).enumerate() {
        let h = header(kind, block);
        for u in 0..8 {
            let q = values(kind, block, u);
            let at = b * 8 + u;
            for (sum, v) in sums.iter_mut().zip(x) {
                for half in 0..2 {
                    let qx: i32 = (half * 16..half * 16 + 16)
                        .map(|l| i32::from(q[l]) * i32::from(v.q[at * 32 + l]))
                        .sum();
                    *sum += v.d[at] * (h.a[u][half] * qx as f32 - h.b[u][half] * v.s[at][half]);
                }
            }
        }
    }
    sums
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    use super::{header, KType};
    use crate::kernel::{avx2::total, QVec};

    /// 32 целых числа порции `u` в регистре, по порядку.
    ///
    /// # Safety
    /// `block` — целый блок формата `K`, `u < 8`; есть avx2.
    #[inline]
    #[target_feature(enable = "avx2,fma,f16c")]
    unsafe fn values<const K: u8>(block: &[u8], u: usize) -> __m256i {
        // SAFETY: все смещения ниже вместе с 32 байтами лежат внутри блока.
        let load = |at: usize| unsafe { _mm256_loadu_si256(block.as_ptr().add(at).cast()) };
        let nibble = |v: __m256i, high: bool| {
            let v = if high { _mm256_srli_epi16(v, 4) } else { v };
            _mm256_and_si256(v, _mm256_set1_epi8(0x0f))
        };
        match K {
            4 => nibble(load(16 + 32 * (u / 2)), u % 2 == 1),
            5 => {
                let low = nibble(load(48 + 32 * (u / 2)), u % 2 == 1);
                let bit = _mm256_set1_epi8((1u8 << u) as i8);
                let set = _mm256_cmpeq_epi8(_mm256_and_si256(load(16), bit), bit);
                _mm256_or_si256(low, _mm256_and_si256(set, _mm256_set1_epi8(16)))
            }
            _ => {
                let (n, k) = (u / 4, u % 4);
                let low = nibble(load(64 * n + 32 * (k % 2)), k / 2 == 1);
                let shift = _mm_cvtsi32_si128(2 * k as i32);
                let high = _mm256_and_si256(
                    _mm256_srl_epi16(load(128 + 32 * n), shift),
                    _mm256_set1_epi8(3),
                );
                _mm256_or_si256(low, _mm256_slli_epi16(high, 4))
            }
        }
    }

    /// # Safety
    /// Векторы не короче строки `w`; есть avx2, fma и f16c.
    #[target_feature(enable = "avx2,fma,f16c")]
    unsafe fn row<const K: u8, const N: usize>(kind: KType, w: &[u8], x: &[QVec; N]) -> [f32; N] {
        let ones = _mm256_set1_epi16(1);
        let mut sums = [_mm256_setzero_ps(); N];
        let mut shifts = [0.0f32; N];
        for (b, block) in w.chunks_exact(kind.block_bytes()).enumerate() {
            let h = header(kind, block);
            for u in 0..8 {
                // SAFETY: блок целый, `u < 8`.
                let q = unsafe { values::<K>(block, u) };
                let at = b * 8 + u;
                // у Q6 половины порции имеют разные множители, у остальных одинаковые
                let a = if K == 6 {
                    _mm256_set_m128(_mm_set1_ps(h.a[u][1]), _mm_set1_ps(h.a[u][0]))
                } else {
                    _mm256_set1_ps(h.a[u][0])
                };
                for ((sum, shift), v) in sums.iter_mut().zip(&mut shifts).zip(x) {
                    // SAFETY: по условию в `v.q` есть 32 числа порции `at`.
                    let other = unsafe { _mm256_loadu_si256(v.q.as_ptr().add(at * 32).cast()) };
                    // веса неотрицательны и не больше 63: переполнения в maddubs нет
                    let pairs = _mm256_maddubs_epi16(q, other);
                    let qx = _mm256_cvtepi32_ps(_mm256_madd_epi16(pairs, ones));
                    let scale = _mm256_mul_ps(a, _mm256_set1_ps(v.d[at]));
                    *sum = _mm256_fmadd_ps(qx, scale, *sum);
                    *shift += v.d[at] * (h.b[u][0] * v.s[at][0] + h.b[u][1] * v.s[at][1]);
                }
            }
        }
        std::array::from_fn(|i| total(sums[i]) - shifts[i])
    }

    /// # Safety
    /// Векторы не короче строки `w`; есть avx2, fma и f16c.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot<const N: usize>(kind: KType, w: &[u8], x: &[QVec; N]) -> [f32; N] {
        // SAFETY: условия те же, что у этой функции.
        unsafe {
            match kind {
                KType::Q4 => row::<4, N>(kind, w, x),
                KType::Q5 => row::<5, N>(kind, w, x),
                KType::Q6 => row::<6, N>(kind, w, x),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_matches_portable_and_dequantized_values() {
        let floats: Vec<f32> = (0..512)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 17.0)
            .collect();
        for kind in [KType::Q4, KType::Q5, KType::Q6] {
            let mut state = 12345u32;
            let mut w: Vec<u8> = (0..2 * kind.block_bytes())
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 17) as u8
                })
                .collect();
            // случайные байты масштаба блока дали бы бесконечности
            for block in w.chunks_mut(kind.block_bytes()) {
                let at: &[usize] = if kind == KType::Q6 { &[208] } else { &[0, 2] };
                for &i in at {
                    block[i..i + 2].copy_from_slice(&0x2000u16.to_le_bytes());
                }
            }
            let x: [QVec; 4] = std::array::from_fn(|i| {
                let shifted: Vec<f32> = floats.iter().map(|v| v + i as f32 * 0.3).collect();
                QVec::new(&shifted)
            });
            let (fast, slow) = (dot(kind, &w, &x), dot_portable(kind, &w, &x));
            let weights = dequantize(kind, &w);
            assert_eq!(weights.len(), 512);
            for (i, v) in x.iter().enumerate() {
                let tolerance = 1e-3 * slow[i].abs().max(1.0);
                assert!(
                    (fast[i] - slow[i]).abs() <= tolerance,
                    "{kind:?}: {fast:?} {slow:?}"
                );
                let plain: f32 = weights
                    .iter()
                    .enumerate()
                    .map(|(j, w)| w * f32::from(v.q[j]) * v.d[j / 32])
                    .sum();
                assert!(
                    (plain - slow[i]).abs() <= tolerance,
                    "{kind:?}: {plain} {}",
                    slow[i]
                );
            }
        }
    }
}
