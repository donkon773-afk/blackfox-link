//! Ядра на PTX.
//!
//! Умножение матрицы на вектор: на пару (строка, токен) работает одна варпа (32 потока),
//! в блоке `ROWS_PER_BLOCK` варп; поток берёт веса с номерами `lane + 32 * i`. Поэтому все форматы различаются лишь
//! тем, как достать из строки число номер `%e`.

use std::fmt::Write;

/// Наибольшая длина диалога: под оценки внимания отведена общая память блока.
pub const MAX_POSITIONS: usize = 8192;

/// Строк матрицы на блок из `32 * ROWS_PER_BLOCK` потоков: так SM занят целиком.
pub const ROWS_PER_BLOCK: usize = 8;

/// Форматы весов: номер типа ggml и имя ядра.
pub const FORMATS: [(u32, &str); 8] = [
    (0, "mul_f32"),
    (1, "mul_f16"),
    (2, "mul_q4_0"),
    (8, "mul_q8_0"),
    (12, "mul_q4_k"),
    (13, "mul_q5_k"),
    (14, "mul_q6_k"),
    (20, "mul_iq4_nl"),
];

/// Достаёт вес номер `%e` строки `%row` в `%fw`. `%l` — `%e % 32`, он же номер в варпе.
fn decode(ggml_type: u32) -> &'static str {
    match ggml_type {
        0 => {
            "
    shl.b32 %a, %e, 2;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %row, %off;
    ld.global.f32 %fw, [%p];"
        }
        1 => {
            "
    shl.b32 %a, %e, 1;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %row, %off;
    ld.global.b16 %h, [%p];
    cvt.f32.f16 %fw, %h;"
        }
        // Q8_0: блок 34 байта — масштаб f16 и 32 числа
        8 => {
            "
    shr.u32 %a, %e, 5;
    mul.lo.u32 %a, %a, 34;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %row, %off;
    ld.global.b16 %h, [%p];
    cvt.f32.f16 %fd, %h;
    cvt.u64.u32 %off, %l;
    add.u64 %p, %p, %off;
    ld.global.s8 %q, [%p+2];
    cvt.rn.f32.s32 %fw, %q;
    mul.f32 %fw, %fw, %fd;"
        }
        // Q4_0: блок 18 байт; младшие полубайты — первая половина блока
        2 => {
            "
    shr.u32 %a, %e, 5;
    mul.lo.u32 %a, %a, 18;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %row, %off;
    ld.global.b16 %h, [%p];
    cvt.f32.f16 %fd, %h;
    and.b32 %a, %l, 15;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %p, %off;
    ld.global.u8 %q, [%p+2];
    shr.u32 %a, %l, 4;
    shl.b32 %a, %a, 2;
    shr.u32 %q, %q, %a;
    and.b32 %q, %q, 15;
    sub.s32 %q, %q, 8;
    cvt.rn.f32.s32 %fw, %q;
    mul.f32 %fw, %fw, %fd;"
        }
        20 => {
            "
    shr.u32 %a, %e, 5;
    mul.lo.u32 %a, %a, 18;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %row, %off;
    ld.global.b16 %h, [%p];
    cvt.f32.f16 %fd, %h;
    and.b32 %a, %l, 15;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %p, %off;
    ld.global.u8 %q, [%p+2];
    shr.u32 %a, %l, 4;
    shl.b32 %a, %a, 2;
    shr.u32 %q, %q, %a;
    and.b32 %q, %q, 15;
    mov.u64 %p, iq4_nl;
    cvt.u64.u32 %off, %q;
    add.u64 %p, %p, %off;
    ld.const.s8 %q, [%p];
    cvt.rn.f32.s32 %fw, %q;
    mul.f32 %fw, %fw, %fd;"
        }
        // Q4_K: 256 чисел = d, dmin, 12 байт масштабов, 128 байт значений
        12 => {
            "
    shr.u32 %a, %e, 8;
    mul.lo.u32 %a, %a, 144;
    cvt.u64.u32 %off, %a;
    add.u64 %base, %row, %off;
    shr.u32 %u, %e, 5;
    and.b32 %u, %u, 7;
    shr.u32 %a, %u, 1;
    shl.b32 %a, %a, 5;
    add.u32 %a, %a, %l;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %base, %off;
    ld.global.u8 %q, [%p+16];
    and.b32 %a, %u, 1;
    shl.b32 %a, %a, 2;
    shr.u32 %q, %q, %a;
    and.b32 %q, %q, 15;"
        }
        // Q5_K: d, dmin, масштабы, 32 байта старших бит, 128 байт младших
        13 => {
            "
    shr.u32 %a, %e, 8;
    mul.lo.u32 %a, %a, 176;
    cvt.u64.u32 %off, %a;
    add.u64 %base, %row, %off;
    shr.u32 %u, %e, 5;
    and.b32 %u, %u, 7;
    shr.u32 %a, %u, 1;
    shl.b32 %a, %a, 5;
    add.u32 %a, %a, %l;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %base, %off;
    ld.global.u8 %q, [%p+48];
    and.b32 %a, %u, 1;
    shl.b32 %a, %a, 2;
    shr.u32 %q, %q, %a;
    and.b32 %q, %q, 15;
    cvt.u64.u32 %off, %l;
    add.u64 %p, %base, %off;
    ld.global.u8 %a, [%p+16];
    shr.u32 %a, %a, %u;
    and.b32 %a, %a, 1;
    shl.b32 %a, %a, 4;
    or.b32 %q, %q, %a;"
        }
        // Q6_K: 128 байт младших, 64 байта старших, 16 масштабов int8, d
        14 => {
            "
    shr.u32 %a, %e, 8;
    mul.lo.u32 %a, %a, 210;
    cvt.u64.u32 %off, %a;
    add.u64 %base, %row, %off;
    shr.u32 %u, %e, 5;
    and.b32 %u, %u, 7;
    shr.u32 %n, %u, 2;
    and.b32 %k, %u, 3;
    shl.b32 %a, %n, 6;
    and.b32 %b, %k, 1;
    shl.b32 %b, %b, 5;
    add.u32 %a, %a, %b;
    add.u32 %a, %a, %l;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %base, %off;
    ld.global.u8 %q, [%p];
    shr.u32 %b, %k, 1;
    shl.b32 %b, %b, 2;
    shr.u32 %q, %q, %b;
    and.b32 %q, %q, 15;
    shl.b32 %a, %n, 5;
    add.u32 %a, %a, %l;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %base, %off;
    ld.global.u8 %a, [%p+128];
    shl.b32 %b, %k, 1;
    shr.u32 %a, %a, %b;
    and.b32 %a, %a, 3;
    shl.b32 %a, %a, 4;
    or.b32 %q, %q, %a;
    sub.s32 %q, %q, 32;
    shl.b32 %a, %n, 3;
    shl.b32 %b, %k, 1;
    add.u32 %a, %a, %b;
    shr.u32 %b, %l, 4;
    add.u32 %a, %a, %b;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %base, %off;
    ld.global.s8 %a, [%p+192];
    ld.global.b16 %h, [%base+208];
    cvt.f32.f16 %fd, %h;
    mul.lo.s32 %q, %q, %a;
    cvt.rn.f32.s32 %fw, %q;
    mul.f32 %fw, %fw, %fd;"
        }
        _ => "",
    }
}

/// Хвост `Q4_K` и `Q5_K`: шестибитные масштаб и минимум порции `%u` из 12 байт заголовка.
const SCALE_MIN: &str = "
    and.b32 %a, %u, 3;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %base, %off;
    ld.global.u8 %n, [%p+4];
    ld.global.u8 %k, [%p+8];
    ld.global.u8 %b, [%p+12];
    setp.lt.u32 %c, %u, 4;
    // порции 0..3: младшие шесть бит
    and.b32 %s, %n, 63;
    and.b32 %m, %k, 63;
    @%c bra SCALES_READY;
    // порции 4..7: четыре бита из третьей четвёрки байт и два из первых двух
    and.b32 %s, %b, 15;
    shr.u32 %a, %n, 6;
    shl.b32 %a, %a, 4;
    or.b32 %s, %s, %a;
    shr.u32 %m, %b, 4;
    shr.u32 %a, %k, 6;
    shl.b32 %a, %a, 4;
    or.b32 %m, %m, %a;
SCALES_READY:
    ld.global.b16 %h, [%base];
    cvt.f32.f16 %fd, %h;
    cvt.rn.f32.u32 %ft, %s;
    mul.f32 %fd, %fd, %ft;
    cvt.rn.f32.u32 %ft, %q;
    mul.f32 %fw, %fd, %ft;
    ld.global.b16 %h, [%base+2];
    cvt.f32.f16 %fd, %h;
    cvt.rn.f32.u32 %ft, %m;
    mul.f32 %fd, %fd, %ft;
    sub.f32 %fw, %fw, %fd;";

const REGISTERS: &str = "
    .reg .pred %c;
    .reg .b16 %h;
    .reg .b32 %a, %b, %e, %l, %u, %n, %k, %s, %m, %q, %rows, %cols, %rowb, %tok, %r, %t;
    .reg .b32 %mode;
    .reg .f32 %old, %ex;
    .reg .f32 %fw, %fx, %fd, %ft, %sum;
    .reg .b64 %w, %x, %y, %row, %base, %p, %off, %xp;";

/// Что ядро умножения делает со строкой результата `y[p]`.
pub const STORE: u32 = 0;
/// `y += сумма` (остаточная связь).
pub const ADD: u32 = 1;
/// `y = silu(y) * сумма`: в `y` уже лежит выход гейта, в матрице — веса `up`.
pub const GATE: u32 = 2;

/// Запись суммы из регистра `sum` по адресу `%p` согласно `%mode`.
pub(super) fn store(sum: &str, label: usize) -> String {
    format!(
        "    ld.param.u32 %mode, [pmode];
    setp.eq.u32 %c, %mode, {STORE};
    @%c bra PUT{label};
    ld.global.f32 %old, [%p];
    setp.eq.u32 %c, %mode, {ADD};
    @%c bra SUM{label};
    // silu(x) = x / (1 + 2^(-x * log2 e))
    mul.f32 %ex, %old, 0fBFB8AA3B;
    ex2.approx.f32 %ex, %ex;
    add.f32 %ex, %ex, 0f3F800000;
    div.rn.f32 %old, %old, %ex;
    mul.f32 {sum}, {sum}, %old;
    bra PUT{label};
SUM{label}:
    add.f32 {sum}, {sum}, %old;
PUT{label}:
    st.global.f32 [%p], {sum};
"
    )
}

fn multiply(out: &mut String, ggml_type: u32, name: &str) {
    let scales = if matches!(ggml_type, 12 | 13) {
        SCALE_MIN
    } else {
        ""
    };
    let decode = decode(ggml_type);
    let store = store("%sum", 0);
    let _ = write!(
        out,
        "
.visible .entry {name}(.param .u64 pw, .param .u64 px, .param .u64 py,
    .param .u32 prows, .param .u32 pcols, .param .u32 prowb, .param .u32 pmode)
{{{REGISTERS}
    ld.param.u64 %w, [pw];
    ld.param.u64 %x, [px];
    ld.param.u64 %y, [py];
    ld.param.u32 %rows, [prows];
    ld.param.u32 %cols, [pcols];
    ld.param.u32 %rowb, [prowb];
    mov.u32 %a, %tid.x;
    and.b32 %l, %a, 31;
    shr.u32 %r, %a, 5;
    mov.u32 %b, %ctaid.x;
    mad.lo.u32 %r, %b, {ROWS_PER_BLOCK}, %r;
    setp.ge.u32 %c, %r, %rows;
    @%c bra DONE;
    mov.u32 %tok, %ctaid.y;
    mul.wide.u32 %off, %r, %rowb;
    add.u64 %row, %w, %off;
    mul.lo.u32 %a, %tok, %cols;
    cvt.u64.u32 %off, %a;
    shl.b64 %off, %off, 2;
    add.u64 %xp, %x, %off;
    mov.f32 %sum, 0f00000000;
    mov.u32 %e, %l;
LOOP:
    setp.ge.u32 %c, %e, %cols;
    @%c bra REDUCE;{decode}{scales}
    shl.b32 %a, %e, 2;
    cvt.u64.u32 %off, %a;
    add.u64 %p, %xp, %off;
    ld.global.f32 %fx, [%p];
    fma.rn.f32 %sum, %fw, %fx, %sum;
    add.u32 %e, %e, 32;
    bra LOOP;
REDUCE:
"
    );
    // сумма по варпе: соседи на расстоянии 16, 8, 4, 2, 1
    for step in [16, 8, 4, 2, 1] {
        let _ = write!(
            out,
            "    shfl.sync.down.b32 %ft|%c, %sum, {step}, 31, 0xffffffff;
    @%c add.f32 %sum, %sum, %ft;
"
        );
    }
    let _ = write!(
        out,
        "    setp.ne.u32 %c, %l, 0;
    @%c bra DONE;
    mul.lo.u32 %a, %tok, %rows;
    add.u32 %a, %a, %r;
    cvt.u64.u32 %off, %a;
    shl.b64 %off, %off, 2;
    add.u64 %p, %y, %off;
{store}DONE:
    ret;
}}
",
    );
}

/// Ядра `Q8_0` в раскладке `pack_q8`: имя и сколько токенов считается за проход по весам.
pub const Q8_WIDE: usize = 16;
/// Широкие ядра отдают потоку целую строку: вся варпа читает вход по одному адресу. В ядрах на
/// один токен варпа делит столбцы строки — там важнее подряд читать веса.
pub const WIDE_ROWS: usize = 128;

/// Номер строки `%r` и начальный столбец `%e` потока.
fn place(out: &mut String, by_rows: bool, shift: usize) {
    if by_rows {
        let _ = write!(
            out,
            "    mov.u32 %a, %tid.x;
    mov.u32 %b, %ctaid.x;
    mad.lo.u32 %r, %b, {WIDE_ROWS}, %a;
    mov.u32 %l, 0;
    mov.u32 %e, 0;
"
        );
    } else {
        let _ = write!(
            out,
            "    mov.u32 %a, %tid.x;
    and.b32 %l, %a, 31;
    shr.u32 %r, %a, 5;
    mov.u32 %b, %ctaid.x;
    mad.lo.u32 %r, %b, {ROWS_PER_BLOCK}, %r;
    shl.b32 %e, %l, {shift};
"
        );
    }
    out.push_str(
        "    setp.ge.u32 %c, %r, %rows;
    @%c bra DONE;
",
    );
}
pub const Q8_KERNELS: [(usize, &str); 2] = [(1, "q8_x1"), (Q8_WIDE, "q8_wide")];

/// `Q8_0` при загрузке перекладывается: сначала все числа подряд (`rows * cols` байт),
/// потом все масштабы. Тогда поток читает 16 весов одной выровненной командой.
pub fn pack_q8(bytes: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(bytes.len());
    let mut scales = Vec::with_capacity(bytes.len() / 17);
    for block in bytes.as_chunks::<34>().0 {
        scales.extend_from_slice(&block[..2]);
        data.extend_from_slice(&block[2..]);
    }
    data.extend_from_slice(&scales);
    data
}

/// Как `multiply`, но поток берёт по 16 весов и `tokens` токенов сразу.
fn multiply_q8(out: &mut String, name: &str, tokens: usize) {
    let _ = write!(
        out,
        "
.visible .entry {name}(.param .u64 pw, .param .u64 px, .param .u64 py,
    .param .u32 prows, .param .u32 pcols, .param .u32 prowb, .param .u32 pmode, .param .u32 ptokens)
{{
    .reg .pred %c;
    .reg .b16 %h;
    .reg .b32 %a, %b, %l, %r, %rows, %cols, %tok, %count, %e, %mode, %qw<4>;
    .reg .f32 %old, %ex;
    .reg .f32 %fd, %ft, %fq<16>, %fx<4>, %part, %sum<{tokens}>;
    .reg .b64 %w, %x, %y, %row, %sc, %p, %off, %xp<{tokens}>;
    ld.param.u64 %w, [pw];
    ld.param.u64 %x, [px];
    ld.param.u64 %y, [py];
    ld.param.u32 %rows, [prows];
    ld.param.u32 %cols, [pcols];
"
    );
    let by_rows = tokens > 1;
    place(out, by_rows, 4);
    let _ = write!(
        out,
        "    mov.u32 %tok, %ctaid.y;
    mul.lo.u32 %tok, %tok, {tokens};
    // сколько токенов досталось группе: лишние повторяют последний и не записываются
    ld.param.u32 %count, [ptokens];
    sub.u32 %count, %count, %tok;
    sub.u32 %count, %count, 1;
    mul.wide.u32 %off, %r, %cols;
    add.u64 %row, %w, %off;
    mul.wide.u32 %off, %rows, %cols;
    add.u64 %sc, %w, %off;
    shr.u32 %a, %cols, 5;
    mul.lo.u32 %a, %a, %r;
    mul.wide.u32 %off, %a, 2;
    add.u64 %sc, %sc, %off;
"
    );
    for t in 0..tokens {
        let _ = write!(
            out,
            "    min.u32 %a, %count, {t};
    add.u32 %a, %a, %tok;
    mul.lo.u32 %a, %a, %cols;
    mul.wide.u32 %off, %a, 4;
    add.u64 %xp{t}, %x, %off;
    mov.f32 %sum{t}, 0f00000000;
"
        );
    }
    out.push_str(
        "LOOP:
    setp.ge.u32 %c, %e, %cols;
    @%c bra REDUCE;
    cvt.u64.u32 %off, %e;
    add.u64 %p, %row, %off;
    ld.global.v4.u32 {%qw0, %qw1, %qw2, %qw3}, [%p];
    shr.u32 %a, %e, 5;
    mul.wide.u32 %off, %a, 2;
    add.u64 %p, %sc, %off;
    ld.global.b16 %h, [%p];
    cvt.f32.f16 %fd, %h;
",
    );
    for i in 0..16 {
        let _ = write!(
            out,
            "    bfe.s32 %a, %qw{}, {}, 8;
    cvt.rn.f32.s32 %fq{i}, %a;
",
            i / 4,
            8 * (i % 4)
        );
    }
    out.push_str(
        "    mul.wide.u32 %off, %e, 4;
",
    );
    for t in 0..tokens {
        let _ = write!(
            out,
            "    add.u64 %p, %xp{t}, %off;
    mov.f32 %part, 0f00000000;
"
        );
        for word in 0..4 {
            let _ = writeln!(
                out,
                "    ld.global.v4.f32 {{%fx0, %fx1, %fx2, %fx3}}, [%p+{}];",
                16 * word
            );
            for k in 0..4 {
                let _ = writeln!(
                    out,
                    "    fma.rn.f32 %part, %fq{}, %fx{k}, %part;",
                    4 * word + k
                );
            }
        }
        let _ = writeln!(out, "    fma.rn.f32 %sum{t}, %part, %fd, %sum{t};");
    }
    let _ = writeln!(
        out,
        "    add.u32 %e, %e, {};",
        if by_rows { 16 } else { 512 }
    );
    out.push_str(
        "
    bra LOOP;
REDUCE:
",
    );
    reduce_and_store(out, tokens, by_rows);
}

/// Конец упакованного ядра: суммы по варпе, запись результатов по токенам.
fn reduce_and_store(out: &mut String, tokens: usize, by_rows: bool) {
    for t in 0..if by_rows { 0 } else { tokens } {
        for step in [16, 8, 4, 2, 1] {
            let _ = write!(
                out,
                "    shfl.sync.down.b32 %ft|%c, %sum{t}, {step}, 31, 0xffffffff;
    @%c add.f32 %sum{t}, %sum{t}, %ft;
"
            );
        }
    }
    out.push_str(
        "    setp.ne.u32 %c, %l, 0;
    @%c bra DONE;
",
    );
    for t in 0..tokens {
        let store = store(&format!("%sum{t}"), t);
        // токен сверх порции группы не записывается
        let _ = write!(
            out,
            "    setp.gt.u32 %c, {t}, %count;
    @%c bra SKIP{t};
    add.u32 %a, %tok, {t};
    mad.lo.u32 %a, %a, %rows, %r;
    mul.wide.u32 %off, %a, 4;
    add.u64 %p, %y, %off;
{store}SKIP{t}:
"
        );
    }
    out.push_str(
        "DONE:
    ret;
}
",
    );
}

/// Ядра `MXFP4` в раскладке `pack_mxfp4`: имя и сколько токенов за проход.
pub const MXFP4_KERNELS: [(usize, &str); 2] = [(1, "mxfp4_x1"), (Q8_WIDE, "mxfp4_wide")];

/// `MXFP4` при загрузке перекладывается: сначала все полубайты (`rows * cols / 2` байт), потом
/// порядки блоков. Блок из 32 весов тогда читается одной выровненной командой.
pub fn pack_mxfp4(bytes: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(bytes.len());
    let mut exponents = Vec::with_capacity(bytes.len() / 17);
    for block in bytes.as_chunks::<17>().0 {
        exponents.push(block[0]);
        data.extend_from_slice(&block[1..]);
    }
    data.extend_from_slice(&exponents);
    data
}

/// Как `multiply_q8`, но поток берёт блок из 32 весов: байт `j` — это веса `j` и `j + 16`.
fn multiply_mxfp4(out: &mut String, name: &str, tokens: usize) {
    let _ = write!(
        out,
        "
.visible .entry {name}(.param .u64 pw, .param .u64 px, .param .u64 py,
    .param .u32 prows, .param .u32 pcols, .param .u32 prowb, .param .u32 pmode, .param .u32 ptokens)
{{
    .reg .pred %c;
    .reg .b32 %a, %b, %l, %r, %rows, %cols, %tok, %count, %e, %mode, %qw<4>;
    .reg .f32 %old, %ex;
    .reg .f32 %fd, %ft, %fq<32>, %fx<4>, %part, %sum<{tokens}>;
    .reg .b64 %w, %x, %y, %row, %sc, %p, %off, %xp<{tokens}>;
    ld.param.u64 %w, [pw];
    ld.param.u64 %x, [px];
    ld.param.u64 %y, [py];
    ld.param.u32 %rows, [prows];
    ld.param.u32 %cols, [pcols];
"
    );
    let by_rows = tokens > 1;
    place(out, by_rows, 5);
    let _ = write!(
        out,
        "    mov.u32 %tok, %ctaid.y;
    mul.lo.u32 %tok, %tok, {tokens};
    // сколько токенов досталось группе: лишние повторяют последний и не записываются
    ld.param.u32 %count, [ptokens];
    sub.u32 %count, %count, %tok;
    sub.u32 %count, %count, 1;
    shr.u32 %a, %cols, 1;
    mul.wide.u32 %off, %r, %a;
    add.u64 %row, %w, %off;
    mul.wide.u32 %off, %rows, %a;
    add.u64 %sc, %w, %off;
    shr.u32 %a, %cols, 5;
    mul.wide.u32 %off, %r, %a;
    add.u64 %sc, %sc, %off;
"
    );
    for t in 0..tokens {
        let _ = write!(
            out,
            "    min.u32 %a, %count, {t};
    add.u32 %a, %a, %tok;
    mul.lo.u32 %a, %a, %cols;
    mul.wide.u32 %off, %a, 4;
    add.u64 %xp{t}, %x, %off;
    mov.f32 %sum{t}, 0f00000000;
"
        );
    }
    out.push_str(
        "LOOP:
    setp.ge.u32 %c, %e, %cols;
    @%c bra REDUCE;
",
    );
    mxfp4_block(out, "%row", "%sc");
    out.push_str("    mul.wide.u32 %off, %e, 4;\n");
    for t in 0..tokens {
        mxfp4_dot(out, &format!("%xp{t}"), &format!("%sum{t}"));
    }
    let _ = writeln!(
        out,
        "    add.u32 %e, %e, {};",
        if by_rows { 32 } else { 1024 }
    );
    out.push_str(
        "    bra LOOP;
REDUCE:
",
    );
    reduce_and_store(out, tokens, by_rows);
}

/// Блок из 32 весов строки начиная с веса `%e`: значения в `%fq0..31`, масштаб в `%fd`.
/// `row` — полубайты строки, `scales` — порядки её блоков.
fn mxfp4_block(out: &mut String, row: &str, scales: &str) {
    let _ = write!(
        out,
        "    shr.u32 %a, %e, 1;
    cvt.u64.u32 %off, %a;
    add.u64 %p, {row}, %off;
    ld.global.v4.u32 {{%qw0, %qw1, %qw2, %qw3}}, [%p];
    shr.u32 %a, %e, 5;
    cvt.u64.u32 %off, %a;
    add.u64 %p, {scales}, %off;
    ld.global.u8 %a, [%p];
    // масштаб блока 2^(порядок - 128); порядки 0 и 1 — денормализованные числа
    setp.lt.u32 %c, %a, 2;
    mov.u32 %b, 0x00200000;
    shl.b32 %b, %b, %a;
    sub.s32 %a, %a, 1;
    shl.b32 %a, %a, 23;
    selp.b32 %a, %b, %a, %c;
    mov.b32 %fd, %a;
"
    );
    // Значения E2M1 без таблицы в памяти: обращения по разным адресам из одной варпы GPU выполняет
    // по очереди. Модули 0,1,2,3,4,6,8,12 лежат по 4 бита в одной константе, знак — бит 3.
    for byte in 0..16 {
        for (shift, at) in [(0, byte), (4, byte + 16)] {
            let _ = write!(
                out,
                "    bfe.u32 %a, %qw{}, {}, 4;
    shl.b32 %b, %a, 2;
    and.b32 %b, %b, 28;
    shr.u32 %b, 0xC8643210, %b;
    and.b32 %b, %b, 15;
    cvt.rn.f32.u32 %ft, %b;
    mov.b32 %b, %ft;
    shl.b32 %a, %a, 28;
    and.b32 %a, %a, 0x80000000;
    or.b32 %b, %b, %a;
    mov.b32 %fq{at}, %b;
",
                byte / 4,
                8 * (byte % 4) + shift
            );
        }
    }
}

/// `sum += fd * (fq · x[e..e+32])`; `x` — адрес начала вектора, `%off` — `4 * %e`.
fn mxfp4_dot(out: &mut String, x: &str, sum: &str) {
    let _ = write!(
        out,
        "    add.u64 %p, {x}, %off;
    mov.f32 %part, 0f00000000;
"
    );
    for word in 0..8 {
        let _ = writeln!(
            out,
            "    ld.global.v4.f32 {{%fx0, %fx1, %fx2, %fx3}}, [%p+{}];",
            16 * word
        );
        for k in 0..4 {
            let _ = writeln!(
                out,
                "    fma.rn.f32 %part, %fq{}, %fx{k}, %part;",
                4 * word + k
            );
        }
    }
    let _ = writeln!(out, "    fma.rn.f32 {sum}, %part, %fd, {sum};");
}

/// Эксперты слоя одним запуском: блок `(строки, группа)`, группа — эксперт, первый слот и число
/// слотов (не больше ширины ядра: лишние повторяют последний и не записываются).
/// `up = true`: гейт, `up` и swiglu вместе, вход — `x[токен]`, выход — `hidden[слот]`.
/// `up = false`: `down`, вход — `hidden[слот]`, выход — `out[слот]`.
pub const EXPERT_KERNELS: [(usize, &str, &str); 2] = [
    (1, "expert_up_x1", "expert_down_x1"),
    (Q8_WIDE, "expert_up_wide", "expert_down_wide"),
];
/// Адресов на эксперта в таблице: гейт, `up`, `down` и три смещения.
pub const EXPERT_ROW: usize = 6;

fn expert(out: &mut String, name: &str, tokens: usize, up: bool) {
    let sides: &[&str] = if up { &["g", "u"] } else { &["d"] };
    let _ = write!(
        out,
        "
.visible .entry {name}(.param .u64 pgroups, .param .u64 ptable, .param .u64 pitems,
    .param .u64 px, .param .u64 py, .param .u32 prows, .param .u32 pcols)
{{
    .reg .pred %c;
    .reg .b32 %a, %b, %l, %r, %rows, %cols, %group, %expert, %first, %count, %slot, %e, %qw<4>;
    .reg .f32 %fd, %ft, %fq<32>, %fx<4>, %part, %sg<{tokens}>, %su<{tokens}>, %sd<{tokens}>;
    .reg .b64 %groups, %table, %items, %x, %y, %entry, %off, %p, %xp<{tokens}>;
    .reg .b64 %wg, %rg, %cg, %bg, %wu, %ru, %cu, %bu, %wd, %rd, %cd, %bd;
    ld.param.u64 %groups, [pgroups];
    ld.param.u64 %table, [ptable];
    ld.param.u64 %items, [pitems];
    ld.param.u64 %x, [px];
    ld.param.u64 %y, [py];
    ld.param.u32 %rows, [prows];
    ld.param.u32 %cols, [pcols];
"
    );
    let by_rows = tokens > 1;
    place(out, by_rows, 5);
    let _ = write!(
        out,
        "    // группа: номер эксперта и первый слот
    mov.u32 %group, %ctaid.y;
    mul.wide.u32 %off, %group, 12;
    add.u64 %p, %groups, %off;
    ld.global.u32 %expert, [%p];
    ld.global.u32 %first, [%p+4];
    ld.global.u32 %count, [%p+8];
    sub.u32 %count, %count, 1;
    mul.wide.u32 %off, %expert, {bytes};
    add.u64 %entry, %table, %off;
",
        bytes = EXPERT_ROW * 8
    );
    for side in sides {
        let (weight, bias) = match *side {
            "g" => (0, 3),
            "u" => (1, 4),
            _ => (2, 5),
        };
        let _ = write!(
            out,
            "    ld.global.u64 %w{side}, [%entry+{}];
    ld.global.u64 %b{side}, [%entry+{}];
    shr.u32 %a, %cols, 1;
    mul.wide.u32 %off, %r, %a;
    add.u64 %r{side}, %w{side}, %off;
    mul.wide.u32 %off, %rows, %a;
    add.u64 %c{side}, %w{side}, %off;
    shr.u32 %a, %cols, 5;
    mul.wide.u32 %off, %r, %a;
    add.u64 %c{side}, %c{side}, %off;
",
            8 * weight,
            8 * bias
        );
    }
    for t in 0..tokens {
        // вход `up` — вектор токена из списка слотов, вход `down` — ответ гейта этого слота
        let _ = write!(
            out,
            "    min.u32 %slot, %count, {t};
    add.u32 %slot, %first, %slot;
"
        );
        if up {
            out.push_str(
                "    mul.wide.u32 %off, %slot, 4;
    add.u64 %p, %items, %off;
    ld.global.u32 %slot, [%p];
",
            );
        }
        let _ = write!(
            out,
            "    mul.lo.u32 %a, %slot, %cols;
    mul.wide.u32 %off, %a, 4;
    add.u64 %xp{t}, %x, %off;
"
        );
        for side in sides {
            let _ = writeln!(out, "    mov.f32 %s{side}{t}, 0f00000000;");
        }
    }
    out.push_str(
        "LOOP:
    setp.ge.u32 %c, %e, %cols;
    @%c bra REDUCE;
",
    );
    for side in sides {
        mxfp4_block(out, &format!("%r{side}"), &format!("%c{side}"));
        out.push_str(
            "    mul.wide.u32 %off, %e, 4;
",
        );
        for t in 0..tokens {
            mxfp4_dot(out, &format!("%xp{t}"), &format!("%s{side}{t}"));
        }
    }
    let _ = writeln!(
        out,
        "    add.u32 %e, %e, {};",
        if by_rows { 32 } else { 1024 }
    );
    out.push_str(
        "    bra LOOP;
REDUCE:
",
    );
    for side in sides {
        for t in 0..if by_rows { 0 } else { tokens } {
            for step in [16, 8, 4, 2, 1] {
                let _ = write!(
                    out,
                    "    shfl.sync.down.b32 %ft|%c, %s{side}{t}, {step}, 31, 0xffffffff;
    @%c add.f32 %s{side}{t}, %s{side}{t}, %ft;
"
                );
            }
        }
    }
    out.push_str(
        "    setp.ne.u32 %c, %l, 0;
    @%c bra DONE;
    mul.wide.u32 %off, %r, 4;
",
    );
    for side in sides {
        let _ = write!(
            out,
            "    add.u64 %p, %b{side}, %off;
    ld.global.f32 %ft, [%p];
"
        );
        for t in 0..tokens {
            let _ = writeln!(out, "    add.f32 %s{side}{t}, %s{side}{t}, %ft;");
        }
    }
    for t in 0..tokens {
        let result = if up {
            // swiglu gpt-oss: g / (1 + exp(-1.702 g)) * (u + 1), g ≤ 7, |u| ≤ 7
            let _ = write!(
                out,
                "    min.f32 %sg{t}, %sg{t}, 0f40E00000;
    min.f32 %su{t}, %su{t}, 0f40E00000;
    max.f32 %su{t}, %su{t}, 0fC0E00000;
    mul.f32 %ft, %sg{t}, 0fC01D265F;
    ex2.approx.f32 %ft, %ft;
    add.f32 %ft, %ft, 0f3F800000;
    div.rn.f32 %sg{t}, %sg{t}, %ft;
    add.f32 %su{t}, %su{t}, 0f3F800000;
    mul.f32 %sg{t}, %sg{t}, %su{t};
"
            );
            format!("%sg{t}")
        } else {
            format!("%sd{t}")
        };
        let _ = write!(
            out,
            "    setp.ge.u32 %c, %count, {t};
    add.u32 %a, %first, {t};
    mad.lo.u32 %a, %a, %rows, %r;
    mul.wide.u32 %off, %a, 4;
    add.u64 %p, %y, %off;
    @%c st.global.f32 [%p], {result};
"
        );
    }
    out.push_str(
        "DONE:
    ret;
}
",
    );
}

/// Ядра кроме умножений.
const OTHER: &str = include_str!("other.ptx");

pub fn source() -> String {
    let mut out = String::from(
        ".version 6.4
.target sm_50
.address_size 64
.const .align 1 .s8 iq4_nl[16] = {-127, -104, -83, -65, -49, -35, -22, -10, 1, 13, 25, 38, 53, 69, 89, 113};
",
    );
    for (ggml_type, name) in FORMATS {
        multiply(&mut out, ggml_type, name);
    }
    for (tokens, name) in Q8_KERNELS {
        multiply_q8(&mut out, name, tokens);
    }
    for (tokens, name) in MXFP4_KERNELS {
        multiply_mxfp4(&mut out, name, tokens);
    }
    for (tokens, up, down) in EXPERT_KERNELS {
        expert(&mut out, up, tokens, true);
        expert(&mut out, down, tokens, false);
    }
    out.push_str(&OTHER.replace("POSITION_BYTES", &(MAX_POSITIONS * 4).to_string()));
    // ассемблер драйвера не принимает не-ASCII даже в комментариях
    out.lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}
