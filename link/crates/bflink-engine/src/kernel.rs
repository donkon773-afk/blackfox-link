//! Вычислительные ядра: скалярное произведение строки весов на вектор.
//!
//! Веса читаются прямо в формате файла. Для квантованных форматов вектор тоже переводится
//! в int8 блоками по 32 числа (как в llama.cpp), и считается целочисленно. На x86-64 с AVX2
//! используются SIMD-ядра, иначе — переносимые; для int8 они дают в точности один результат.

use std::sync::OnceLock;

use crate::tensor::f16_to_f32;

/// Таблицы значений 4-битных форматов.
pub const Q4_0_VALUES: [i8; 16] = [-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7];
pub const IQ4_NL_VALUES: [i8; 16] = [
    -127, -104, -83, -65, -49, -35, -22, -10, 1, 13, 25, 38, 53, 69, 89, 113,
];

/// Удвоенные значения E2M1; масштаб за это вдвое меньше.
pub const MXFP4_VALUES: [i8; 16] = [0, 1, 2, 3, 4, 6, 8, 12, 0, -1, -2, -3, -4, -6, -8, -12];

/// Байт масштаба `MXFP4`: `2^(e - 128)` (как `ggml_e8m0_to_fp32_half`); порядки 0 и 1 дают
/// денормализованные числа.
pub(crate) fn mx_scale(e: u8) -> f32 {
    if e < 2 {
        f32::from_bits(0x0020_0000 << e)
    } else {
        f32::from_bits(u32::from(e - 1) << 23)
    }
}

/// Размер 4-битного блока: заголовок (`f16` или байт `MXFP4`) и 16 байт значений.
const fn block4(mx: bool) -> usize {
    if mx {
        17
    } else {
        18
    }
}

/// Вектор, квантованный в int8 блоками по 32: `x[i] ≈ q[i] * d[i / 32]`.
pub struct QVec {
    pub q: Vec<i8>,
    pub d: Vec<f32>,
    /// Суммы `q` по половинам блока (по 16 чисел): нужны форматам со сдвигом.
    pub s: Vec<[f32; 2]>,
}

impl QVec {
    pub fn new(x: &[f32]) -> Self {
        let mut q = Vec::with_capacity(x.len());
        let mut d = Vec::with_capacity(x.len() / 32);
        for block in x.chunks(32) {
            let max = block.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            let scale = max / 127.0;
            let inverse = if max > 0.0 { 127.0 / max } else { 0.0 };
            q.extend(block.iter().map(|v| (v * inverse).round() as i8));
            d.push(scale);
        }
        let sum = |half: &[i8]| half.iter().map(|&v| i32::from(v)).sum::<i32>() as f32;
        let s = q
            .as_chunks::<32>()
            .0
            .iter()
            .map(|block| [sum(&block[..16]), sum(&block[16..])])
            .collect();
        Self { q, d, s }
    }
}

pub(crate) fn simd() -> bool {
    static SIMD: OnceLock<bool> = OnceLock::new();
    *SIMD.get_or_init(|| {
        #[cfg(target_arch = "x86_64")]
        {
            std::env::var_os("BFMOE_NO_SIMD").is_none()
                && is_x86_feature_detected!("avx2")
                && is_x86_feature_detected!("fma")
                && is_x86_feature_detected!("f16c")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    })
}

/// Вызывает SIMD-ядро, если процессор умеет, иначе переносимое.
macro_rules! dispatch {
    ($fast:ident, $portable:ident, ($($arg:expr),*)) => {{
        #[cfg(target_arch = "x86_64")]
        if simd() {
            // SAFETY: наличие avx2, fma и f16c проверено в `simd`.
            return unsafe { avx2::$fast($($arg),*) };
        }
        portable::$portable($($arg),*)
    }};
}

pub fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    dispatch!(dot_f32, dot_f32, (&a[..n], &b[..n]))
}

/// `w` — веса f16 (по 2 байта), `x` — вектор той же длины.
pub fn dot_f16(w: &[u8], x: &[f32]) -> f32 {
    let n = (w.len() / 2).min(x.len());
    dispatch!(dot_f16, dot_f16, (&w[..n * 2], &x[..n]))
}

/// `w` — блоки Q8_0 (масштаб f16 и 32 числа int8).
pub fn dot_q8(w: &[u8], x: &QVec) -> f32 {
    let blocks = (w.len() / 34).min(x.q.len() / 32);
    dispatch!(
        dot_q8,
        dot_q8,
        (&w[..blocks * 34], &x.q[..blocks * 32], &x.d[..blocks])
    )
}

/// `w` — блоки Q4_0 или IQ4_NL (масштаб f16 и 16 байт по два значения).
pub fn dot_q4(w: &[u8], values: &[i8; 16], x: &QVec) -> f32 {
    four_bit::<false>(w, values, x)
}

/// `w` — блоки MXFP4 (байт масштаба и 16 байт по два значения).
pub fn dot_mx(w: &[u8], x: &QVec) -> f32 {
    four_bit::<true>(w, &MXFP4_VALUES, x)
}

fn four_bit<const MX: bool>(w: &[u8], values: &[i8; 16], x: &QVec) -> f32 {
    let blocks = (w.len() / block4(MX)).min(x.q.len() / 32);
    let w = &w[..blocks * block4(MX)];
    let (q, d) = (&x.q[..blocks * 32], &x.d[..blocks]);
    #[cfg(target_arch = "x86_64")]
    if simd() {
        // SAFETY: возможности процессора проверены, срезы согласованы по числу блоков.
        return unsafe { avx2::dot_q4::<MX>(w, values, q, d) };
    }
    portable::dot_q4::<MX>(w, values, q, d)
}

/// Одна строка Q8_0 сразу на четыре вектора: веса читаются из памяти один раз.
pub fn dot_q8_x4(w: &[u8], x: &[QVec; 4]) -> [f32; 4] {
    #[cfg(target_arch = "x86_64")]
    if simd() && x.iter().all(|v| v.q.len() >= w.len() / 34 * 32) {
        // SAFETY: возможности процессора проверены, векторы не короче строки.
        return unsafe { avx2::dot_q8_x4(w, x) };
    }
    std::array::from_fn(|i| dot_q8(w, &x[i]))
}

/// То же для Q4_0 и IQ4_NL.
pub fn dot_q4_x4(w: &[u8], values: &[i8; 16], x: &[QVec; 4]) -> [f32; 4] {
    four_bit_x4::<false>(w, values, x)
}

/// То же для MXFP4.
pub fn dot_mx_x4(w: &[u8], x: &[QVec; 4]) -> [f32; 4] {
    four_bit_x4::<true>(w, &MXFP4_VALUES, x)
}

fn four_bit_x4<const MX: bool>(w: &[u8], values: &[i8; 16], x: &[QVec; 4]) -> [f32; 4] {
    #[cfg(target_arch = "x86_64")]
    if simd() && x.iter().all(|v| v.q.len() >= w.len() / block4(MX) * 32) {
        // SAFETY: возможности процессора проверены, векторы не короче строки.
        return unsafe { avx2::dot_q4_x4::<MX>(w, values, x) };
    }
    std::array::from_fn(|i| four_bit::<MX>(w, values, &x[i]))
}

/// `y += a * x`.
pub fn axpy(a: f32, x: &[f32], y: &mut [f32]) {
    let n = x.len().min(y.len());
    dispatch!(axpy, axpy, (a, &x[..n], &mut y[..n]))
}

fn half(bytes: &[u8]) -> f32 {
    f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Переносимые ядра: эталон для SIMD и запасной путь.
pub mod portable {
    use super::{block4, half, mx_scale};

    pub fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
        let ((a8, a_rest), (b8, b_rest)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
        let mut sums = [0.0f32; 8];
        for (x, y) in a8.iter().zip(b8) {
            for i in 0..8 {
                sums[i] += x[i] * y[i];
            }
        }
        let tail: f32 = a_rest.iter().zip(b_rest).map(|(x, y)| x * y).sum();
        sums.iter().sum::<f32>() + tail
    }

    pub fn dot_f16(w: &[u8], x: &[f32]) -> f32 {
        w.as_chunks::<2>()
            .0
            .iter()
            .zip(x)
            .map(|(w, x)| half(w) * x)
            .sum()
    }

    pub fn dot_q8(w: &[u8], q: &[i8], d: &[f32]) -> f32 {
        w.as_chunks::<34>()
            .0
            .iter()
            .zip(q.as_chunks::<32>().0)
            .zip(d)
            .map(|((block, q), d)| {
                let sum: i32 = block[2..]
                    .iter()
                    .zip(q)
                    .map(|(&w, &q)| i32::from(w as i8) * i32::from(q))
                    .sum();
                sum as f32 * half(block) * d
            })
            .sum()
    }

    pub fn dot_q4<const MX: bool>(w: &[u8], values: &[i8; 16], q: &[i8], d: &[f32]) -> f32 {
        w.chunks_exact(block4(MX))
            .zip(q.as_chunks::<32>().0)
            .zip(d)
            .map(|((block, q), d)| {
                let (scale, packed) = if MX {
                    (mx_scale(block[0]), &block[1..])
                } else {
                    (half(block), &block[2..])
                };
                let mut sum = 0i32;
                for (i, &byte) in packed.iter().enumerate() {
                    sum += i32::from(values[usize::from(byte & 15)]) * i32::from(q[i]);
                    sum += i32::from(values[usize::from(byte >> 4)]) * i32::from(q[i + 16]);
                }
                sum as f32 * scale * d
            })
            .sum()
    }

    pub fn axpy(a: f32, x: &[f32], y: &mut [f32]) {
        for (y, x) in y.iter_mut().zip(x) {
            *y += a * x;
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) mod avx2 {
    use std::arch::x86_64::*;

    use super::{block4, half, mx_scale, QVec};

    #[target_feature(enable = "avx2,fma,f16c")]
    pub(crate) fn total(v: __m256) -> f32 {
        let low = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
        let pair = _mm_add_ps(low, _mm_movehl_ps(low, low));
        _mm_cvtss_f32(_mm_add_ss(pair, _mm_shuffle_ps(pair, pair, 1)))
    }

    /// Сумма произведений 32 пар int8 в восьми f32.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub(crate) fn mul_i8(a: __m256i, b: __m256i) -> __m256 {
        // maddubs берёт первый аргумент без знака: знак переносим на второй
        let pairs = _mm256_maddubs_epi16(_mm256_sign_epi8(a, a), _mm256_sign_epi8(b, a));
        _mm256_cvtepi32_ps(_mm256_madd_epi16(pairs, _mm256_set1_epi16(1)))
    }

    /// # Safety
    /// `a` и `b` равной длины; процессор поддерживает avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len();
        let (pa, pb) = (a.as_ptr(), b.as_ptr());
        let mut sums = [_mm256_setzero_ps(); 4];
        let mut i = 0;
        while i + 32 <= n {
            for (k, sum) in sums.iter_mut().enumerate() {
                // SAFETY: i + 32 <= n, поэтому все восьмёрки внутри срезов.
                let (x, y) = unsafe {
                    (
                        _mm256_loadu_ps(pa.add(i + k * 8)),
                        _mm256_loadu_ps(pb.add(i + k * 8)),
                    )
                };
                *sum = _mm256_fmadd_ps(x, y, *sum);
            }
            i += 32;
        }
        while i + 8 <= n {
            // SAFETY: i + 8 <= n.
            let (x, y) = unsafe { (_mm256_loadu_ps(pa.add(i)), _mm256_loadu_ps(pb.add(i))) };
            sums[0] = _mm256_fmadd_ps(x, y, sums[0]);
            i += 8;
        }
        let both = _mm256_add_ps(
            _mm256_add_ps(sums[0], sums[1]),
            _mm256_add_ps(sums[2], sums[3]),
        );
        total(both) + a[i..].iter().zip(&b[i..]).map(|(x, y)| x * y).sum::<f32>()
    }

    /// # Safety
    /// `w.len() == 2 * x.len()`; процессор поддерживает avx2, fma и f16c.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot_f16(w: &[u8], x: &[f32]) -> f32 {
        let n = x.len();
        let mut sums = [_mm256_setzero_ps(); 4];
        let mut i = 0;
        while i + 32 <= n {
            for (k, sum) in sums.iter_mut().enumerate() {
                let at = i + k * 8;
                // SAFETY: at + 8 <= n: в `w` есть 16 байт с позиции 2 * at.
                let (a, b) = unsafe {
                    (
                        _mm256_cvtph_ps(_mm_loadu_si128(w.as_ptr().add(2 * at).cast())),
                        _mm256_loadu_ps(x.as_ptr().add(at)),
                    )
                };
                *sum = _mm256_fmadd_ps(a, b, *sum);
            }
            i += 32;
        }
        let both = _mm256_add_ps(
            _mm256_add_ps(sums[0], sums[1]),
            _mm256_add_ps(sums[2], sums[3]),
        );
        let tail: f32 = (i..n).map(|j| half(&w[2 * j..]) * x[j]).sum();
        total(both) + tail
    }

    /// # Safety
    /// `w` — целое число блоков по 34 байта, `q` и `d` соответствуют им; есть avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot_q8(w: &[u8], q: &[i8], d: &[f32]) -> f32 {
        let mut sum = _mm256_setzero_ps();
        for ((block, q), d) in w
            .as_chunks::<34>()
            .0
            .iter()
            .zip(q.as_chunks::<32>().0)
            .zip(d)
        {
            // SAFETY: в блоке 32 байта после масштаба, в `q` ровно 32 числа.
            let (a, b) = unsafe {
                (
                    _mm256_loadu_si256(block.as_ptr().add(2).cast()),
                    _mm256_loadu_si256(q.as_ptr().cast()),
                )
            };
            let scale = _mm256_set1_ps(half(block) * d);
            sum = _mm256_fmadd_ps(mul_i8(a, b), scale, sum);
        }
        total(sum)
    }

    /// # Safety
    /// `w` — целое число 4-битных блоков, `q` и `d` соответствуют им; есть avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot_q4<const MX: bool>(w: &[u8], values: &[i8; 16], q: &[i8], d: &[f32]) -> f32 {
        // SAFETY: таблица ровно 16 байт.
        let table = unsafe { _mm_loadu_si128(values.as_ptr().cast()) };
        let table = _mm256_broadcastsi128_si256(table);
        let nibble = _mm_set1_epi8(0x0f);
        let mut sum = _mm256_setzero_ps();
        for ((block, q), d) in w.chunks_exact(block4(MX)).zip(q.as_chunks::<32>().0).zip(d) {
            // SAFETY: после заголовка в блоке 16 байт, в `q` ровно 32 числа.
            let (packed, b) = unsafe {
                (
                    _mm_loadu_si128(block.as_ptr().add(block4(MX) - 16).cast()),
                    _mm256_loadu_si256(q.as_ptr().cast()),
                )
            };
            // младшие полубайты — первая половина блока, старшие — вторая
            let low = _mm_and_si128(packed, nibble);
            let high = _mm_and_si128(_mm_srli_epi16(packed, 4), nibble);
            let indexes = _mm256_set_m128i(high, low);
            let a = _mm256_shuffle_epi8(table, indexes);
            let header = if MX { mx_scale(block[0]) } else { half(block) };
            let scale = _mm256_set1_ps(header * d);
            sum = _mm256_fmadd_ps(mul_i8(a, b), scale, sum);
        }
        total(sum)
    }

    /// Накапливает вклад одного блока весов `a` в четыре суммы.
    ///
    /// # Safety
    /// Каждый вектор `x` содержит блок `block`; есть avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    unsafe fn block_x4(
        a: __m256i,
        scale: f32,
        block: usize,
        x: &[QVec; 4],
        sums: &mut [__m256; 4],
    ) {
        let magnitude = _mm256_sign_epi8(a, a);
        let ones = _mm256_set1_epi16(1);
        for (sum, v) in sums.iter_mut().zip(x) {
            // SAFETY: по условию в `v.q` есть 32 числа блока `block`.
            let b = unsafe { _mm256_loadu_si256(v.q.as_ptr().add(block * 32).cast()) };
            let pairs = _mm256_maddubs_epi16(magnitude, _mm256_sign_epi8(b, a));
            let dots = _mm256_cvtepi32_ps(_mm256_madd_epi16(pairs, ones));
            *sum = _mm256_fmadd_ps(dots, _mm256_set1_ps(scale * v.d[block]), *sum);
        }
    }

    /// # Safety
    /// Векторы не короче строки `w`; есть avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot_q8_x4(w: &[u8], x: &[QVec; 4]) -> [f32; 4] {
        let mut sums = [_mm256_setzero_ps(); 4];
        for (i, block) in w.as_chunks::<34>().0.iter().enumerate() {
            // SAFETY: в блоке 32 байта после масштаба; векторы не короче строки.
            unsafe {
                let a = _mm256_loadu_si256(block.as_ptr().add(2).cast());
                block_x4(a, half(block), i, x, &mut sums);
            }
        }
        sums.map(|s| total(s))
    }

    /// # Safety
    /// Векторы не короче строки `w`; есть avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn dot_q4_x4<const MX: bool>(
        w: &[u8],
        values: &[i8; 16],
        x: &[QVec; 4],
    ) -> [f32; 4] {
        // SAFETY: таблица ровно 16 байт.
        let table = unsafe { _mm_loadu_si128(values.as_ptr().cast()) };
        let table = _mm256_broadcastsi128_si256(table);
        let nibble = _mm_set1_epi8(0x0f);
        let mut sums = [_mm256_setzero_ps(); 4];
        for (i, block) in w.chunks_exact(block4(MX)).enumerate() {
            // SAFETY: после заголовка в блоке 16 байт; векторы не короче строки.
            unsafe {
                let packed = _mm_loadu_si128(block.as_ptr().add(block4(MX) - 16).cast());
                let low = _mm_and_si128(packed, nibble);
                let high = _mm_and_si128(_mm_srli_epi16(packed, 4), nibble);
                let a = _mm256_shuffle_epi8(table, _mm256_set_m128i(high, low));
                let header = if MX { mx_scale(block[0]) } else { half(block) };
                block_x4(a, header, i, x, &mut sums);
            }
        }
        sums.map(|s| total(s))
    }

    /// # Safety
    /// `x` и `y` равной длины; процессор поддерживает avx2 и fma.
    #[target_feature(enable = "avx2,fma,f16c")]
    pub unsafe fn axpy(a: f32, x: &[f32], y: &mut [f32]) {
        let n = y.len();
        let factor = _mm256_set1_ps(a);
        let mut i = 0;
        while i + 8 <= n {
            // SAFETY: i + 8 <= n для обоих срезов.
            unsafe {
                let v = _mm256_fmadd_ps(
                    factor,
                    _mm256_loadu_ps(x.as_ptr().add(i)),
                    _mm256_loadu_ps(y.as_ptr().add(i)),
                );
                _mm256_storeu_ps(y.as_mut_ptr().add(i), v);
            }
            i += 8;
        }
        for j in i..n {
            y[j] += a * x[j];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mxfp4_scale_matches_two_to_the_exponent() {
        for e in 0..=254u8 {
            assert_eq!(
                mx_scale(e),
                2f64.powi(i32::from(e) - 128) as f32,
                "порядок {e}"
            );
        }
    }

    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 17) as u8
            })
            .collect()
    }

    fn floats(n: usize, seed: u32) -> Vec<f32> {
        noise(n, seed)
            .iter()
            .map(|&b| (f32::from(b) - 128.0) / 37.0)
            .collect()
    }

    /// Блоки с масштабом около единицы: случайные байты масштаба дали бы бесконечности.
    fn blocks(count: usize, size: usize, seed: u32) -> Vec<u8> {
        let mut out = noise(count * size, seed);
        for block in out.chunks_mut(size) {
            block[0..2].copy_from_slice(&0x3400u16.to_le_bytes());
            for b in &mut block[2..] {
                // Q8 из файлов не содержит -128
                if size == 34 && *b == 0x80 {
                    *b = 0x81;
                }
            }
        }
        out
    }

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() <= 1e-4 * b.abs().max(1.0), "{a} != {b}");
    }

    #[test]
    fn simd_kernels_match_portable_ones() {
        // разные длины, чтобы проверить и хвосты
        for n in [32usize, 64, 96, 1024, 2880] {
            let (a, b) = (floats(n + 3, 1), floats(n + 3, 2));
            close(dot_f32(&a, &b), portable::dot_f32(&a, &b));
            let halves: Vec<u8> = (0..n + 3)
                .flat_map(|i| (0x3000u16 + i as u16 % 2048).to_le_bytes())
                .collect();
            close(dot_f16(&halves, &a), portable::dot_f16(&halves, &a));

            let x = QVec::new(&floats(n / 32 * 32, 3));
            let q8 = blocks(n / 32, 34, 4);
            close(dot_q8(&q8, &x), portable::dot_q8(&q8, &x.q, &x.d));
            let q4 = blocks(n / 32, 18, 5);
            for values in [&Q4_0_VALUES, &IQ4_NL_VALUES] {
                close(
                    dot_q4(&q4, values, &x),
                    portable::dot_q4::<false>(&q4, values, &x.q, &x.d),
                );
            }

            let four: [QVec; 4] =
                std::array::from_fn(|i| QVec::new(&floats(n / 32 * 32, 10 + i as u32)));
            for (i, got) in dot_q8_x4(&q8, &four).into_iter().enumerate() {
                close(got, portable::dot_q8(&q8, &four[i].q, &four[i].d));
            }
            for (i, got) in dot_q4_x4(&q4, &IQ4_NL_VALUES, &four)
                .into_iter()
                .enumerate()
            {
                close(
                    got,
                    portable::dot_q4::<false>(&q4, &IQ4_NL_VALUES, &four[i].q, &four[i].d),
                );
            }

            let mut mx = noise(n / 32 * 17, 8);
            for block in mx.chunks_mut(17) {
                block[0] = 126;
            }
            let exact = |x: &QVec| portable::dot_q4::<true>(&mx, &MXFP4_VALUES, &x.q, &x.d);
            close(dot_mx(&mx, &x), exact(&x));
            for (i, got) in dot_mx_x4(&mx, &four).into_iter().enumerate() {
                close(got, exact(&four[i]));
            }

            let mut fast = floats(n + 3, 6);
            let mut slow = fast.clone();
            axpy(0.37, &a, &mut fast);
            portable::axpy(0.37, &a, &mut slow);
            fast.iter().zip(&slow).for_each(|(&f, &s)| close(f, s));
        }
    }

    #[test]
    fn quantized_vector_is_close_to_the_original() {
        let x = floats(256, 7);
        let q = QVec::new(&x);
        for (i, v) in x.iter().enumerate() {
            assert!((f32::from(q.q[i]) * q.d[i / 32] - v).abs() <= q.d[i / 32]);
        }
    }
}
