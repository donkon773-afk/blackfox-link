//! Плиточное умножение `Q8_0` на порцию токенов (промпт) — по образцу MMQ из llama.cpp.
//!
//! Активации сначала переводятся в int8 блоками по 32 с масштабом на блок (`quantize_q8`).
//! Потом блок из 128 потоков считает плитку 32 строки × 64 токена: на каждом шаге в общую
//! память ложатся 32 столбца весов и активаций, каждый поток считает 4 × 4 выхода
//! инструкцией `dp4a` (четыре произведения int8 за раз) и масштабирует сумму блока.
//!
//! `dp4a` есть с архитектуры sm_61 (Pascal), поэтому модуль отдельный: на старых картах он
//! не соберётся, и останутся обычные ядра.

use std::fmt::Write;

use super::ptx::store;

/// Строк весов и токенов в плитке; токенов — сколько в порции (`BATCH`).
pub const TILE_ROWS: usize = 32;
pub const TILE_TOKENS: usize = 64;
pub const THREADS: u32 = 128;
/// Слов (по 4 байта) в строке плитки: 8 на 32 числа и одно для сдвига банков памяти.
const STRIDE: usize = 9;

fn quantize(out: &mut String) {
    out.push_str(
        "
.visible .entry quantize_q8(.param .u64 px, .param .u64 pq, .param .u64 ps, .param .u32 pn)
{
    .reg .pred %c;
    .reg .b16 %h;
    .reg .b32 %t, %lane, %warp, %blk, %n, %a, %q;
    .reg .f32 %v, %m, %o, %d, %inv;
    .reg .b64 %x, %qp, %sp, %off;
    ld.param.u64 %x, [px];
    ld.param.u64 %qp, [pq];
    ld.param.u64 %sp, [ps];
    ld.param.u32 %n, [pn];
    mov.u32 %t, %tid.x;
    and.b32 %lane, %t, 31;
    shr.u32 %warp, %t, 5;
    mov.u32 %a, %ctaid.x;
    mad.lo.u32 %blk, %a, 8, %warp;
    setp.ge.u32 %c, %blk, %n;
    @%c bra DONE;
    mad.lo.u32 %a, %blk, 32, %lane;
    mul.wide.u32 %off, %a, 4;
    add.u64 %x, %x, %off;
    ld.global.f32 %v, [%x];
    abs.f32 %m, %v;
",
    );
    for step in [16, 8, 4, 2, 1] {
        let _ = write!(
            out,
            "    shfl.sync.bfly.b32 %o, %m, {step}, 31, 0xffffffff;
    max.f32 %m, %m, %o;
"
        );
    }
    out.push_str(
        "    div.rn.f32 %d, %m, 0f42FE0000;
    div.rn.f32 %inv, 0f42FE0000, %m;
    setp.eq.f32 %c, %m, 0f00000000;
    @%c mov.f32 %inv, 0f00000000;
    mul.f32 %v, %v, %inv;
    cvt.rni.s32.f32 %q, %v;
    cvt.u16.u32 %h, %q;
    cvt.u64.u32 %off, %a;
    add.u64 %qp, %qp, %off;
    st.global.u8 [%qp], %h;
    setp.ne.u32 %c, %lane, 0;
    @%c bra DONE;
    mul.wide.u32 %off, %blk, 4;
    add.u64 %sp, %sp, %off;
    st.global.f32 [%sp], %d;
DONE:
    ret;
}
",
    );
}

fn gemm(out: &mut String) {
    let w_words = TILE_ROWS * STRIDE;
    let x_words = TILE_TOKENS * STRIDE;
    let _ = write!(
        out,
        "
.visible .entry q8_gemm(.param .u64 pw, .param .u64 pxq, .param .u64 pxs, .param .u64 py,
    .param .u32 prows, .param .u32 pcols, .param .u32 ptokens, .param .u32 pmode)
{{
    .shared .align 16 .b32 sw[{w_words}];
    .shared .align 16 .b32 sx[{x_words}];
    .shared .align 16 .f32 swd[{TILE_ROWS}];
    .shared .align 16 .f32 sxd[{TILE_TOKENS}];
    .reg .pred %c, %in;
    .reg .b16 %h;
    .reg .b32 %t, %tr, %tt, %r0, %rows, %cols, %tokens, %nb, %kb, %a, %b, %v, %mode;
    .reg .b32 %wa<4>, %xb<4>, %is<16>;
    .reg .f32 %acc<16>, %wd<4>, %xd<4>, %f, %s, %old, %ex;
    .reg .b64 %w, %wsc, %xq, %xs, %y, %p, %off;
    ld.param.u64 %w, [pw];
    ld.param.u64 %xq, [pxq];
    ld.param.u64 %xs, [pxs];
    ld.param.u64 %y, [py];
    ld.param.u32 %rows, [prows];
    ld.param.u32 %cols, [pcols];
    ld.param.u32 %tokens, [ptokens];
    shr.u32 %nb, %cols, 5;
    mul.wide.u32 %off, %rows, %cols;
    add.u64 %wsc, %w, %off;
    mov.u32 %t, %tid.x;
    shr.u32 %tr, %t, 4;
    and.b32 %tt, %t, 15;
    mov.u32 %a, %ctaid.x;
    mul.lo.u32 %r0, %a, {TILE_ROWS};
"
    );
    for i in 0..16 {
        let _ = writeln!(out, "    mov.f32 %acc{i}, 0f00000000;");
    }
    out.push_str(
        "    mov.u32 %kb, 0;
STEP:
    setp.ge.u32 %c, %kb, %nb;
    @%c bra STORE;
",
    );
    // веса: 32 строки × 8 слов, по два слова на поток
    for j in 0..(TILE_ROWS * 8).div_ceil(THREADS as usize) {
        let _ = write!(
            out,
            "    add.u32 %a, %t, {first};
    shr.u32 %b, %a, 3;
    and.b32 %a, %a, 7;
    mov.u32 %v, 0;
    add.u32 %b, %b, %r0;
    setp.lt.u32 %in, %b, %rows;
    @!%in bra WSKIP{j};
    mul.lo.u32 %b, %b, %cols;
    mad.lo.u32 %b, %kb, 32, %b;
    mad.lo.u32 %b, %a, 4, %b;
    cvt.u64.u32 %off, %b;
    add.u64 %p, %w, %off;
    ld.global.b32 %v, [%p];
WSKIP{j}:
    add.u32 %a, %t, {first};
    shr.u32 %b, %a, 3;
    and.b32 %a, %a, 7;
    mad.lo.u32 %b, %b, {STRIDE}, %a;
    mov.u32 %a, sw;
    mad.lo.u32 %a, %b, 4, %a;
    st.shared.b32 [%a], %v;
",
            first = j * THREADS as usize
        );
    }
    // масштабы строк
    let _ = write!(
        out,
        "    setp.ge.u32 %c, %t, {TILE_ROWS};
    @%c bra WDONE;
    mov.f32 %f, 0f00000000;
    add.u32 %b, %t, %r0;
    setp.ge.u32 %c, %b, %rows;
    @%c bra WPUT;
    mad.lo.u32 %b, %b, %nb, %kb;
    mul.wide.u32 %off, %b, 2;
    add.u64 %p, %wsc, %off;
    ld.global.b16 %h, [%p];
    cvt.f32.f16 %f, %h;
WPUT:
    mov.u32 %a, swd;
    mad.lo.u32 %a, %t, 4, %a;
    st.shared.f32 [%a], %f;
WDONE:
"
    );
    // активации: 64 токена × 8 слов, по четыре на поток
    for j in 0..(TILE_TOKENS * 8).div_ceil(THREADS as usize) {
        let _ = write!(
            out,
            "    add.u32 %a, %t, {first};
    shr.u32 %b, %a, 3;
    and.b32 %a, %a, 7;
    mov.u32 %v, 0;
    setp.lt.u32 %in, %b, %tokens;
    @!%in bra XSKIP{j};
    mul.lo.u32 %b, %b, %cols;
    mad.lo.u32 %b, %kb, 32, %b;
    mad.lo.u32 %b, %a, 4, %b;
    cvt.u64.u32 %off, %b;
    add.u64 %p, %xq, %off;
    ld.global.b32 %v, [%p];
XSKIP{j}:
    add.u32 %a, %t, {first};
    shr.u32 %b, %a, 3;
    and.b32 %a, %a, 7;
    mad.lo.u32 %b, %b, {STRIDE}, %a;
    mov.u32 %a, sx;
    mad.lo.u32 %a, %b, 4, %a;
    st.shared.b32 [%a], %v;
",
            first = j * THREADS as usize
        );
    }
    let _ = write!(
        out,
        "    setp.ge.u32 %c, %t, {TILE_TOKENS};
    @%c bra XDONE;
    mov.f32 %f, 0f00000000;
    setp.ge.u32 %c, %t, %tokens;
    @%c bra XPUT;
    mad.lo.u32 %b, %t, %nb, %kb;
    mul.wide.u32 %off, %b, 4;
    add.u64 %p, %xs, %off;
    ld.global.f32 %f, [%p];
XPUT:
    mov.u32 %a, sxd;
    mad.lo.u32 %a, %t, 4, %a;
    st.shared.f32 [%a], %f;
XDONE:
    bar.sync 0;
"
    );
    for i in 0..16 {
        let _ = writeln!(out, "    mov.u32 %is{i}, 0;");
    }
    // строки потока: tr + 8i, токены: tt + 16j — соседние потоки читают разные банки
    for k in 0..8 {
        for i in 0..4 {
            let _ = write!(
                out,
                "    add.u32 %a, %tr, {row};
    mad.lo.u32 %a, %a, {STRIDE}, {k};
    mov.u32 %b, sw;
    mad.lo.u32 %a, %a, 4, %b;
    ld.shared.b32 %wa{i}, [%a];
",
                row = 8 * i
            );
        }
        for j in 0..4 {
            let _ = write!(
                out,
                "    add.u32 %a, %tt, {tok};
    mad.lo.u32 %a, %a, {STRIDE}, {k};
    mov.u32 %b, sx;
    mad.lo.u32 %a, %a, 4, %b;
    ld.shared.b32 %xb{j}, [%a];
",
                tok = 16 * j
            );
        }
        for i in 0..4 {
            for j in 0..4 {
                let n = 4 * i + j;
                let _ = writeln!(out, "    dp4a.s32.s32 %is{n}, %wa{i}, %xb{j}, %is{n};");
            }
        }
    }
    for i in 0..4 {
        let _ = write!(
            out,
            "    add.u32 %a, %tr, {row};
    mov.u32 %b, swd;
    mad.lo.u32 %a, %a, 4, %b;
    ld.shared.f32 %wd{i}, [%a];
",
            row = 8 * i
        );
    }
    for j in 0..4 {
        let _ = write!(
            out,
            "    add.u32 %a, %tt, {tok};
    mov.u32 %b, sxd;
    mad.lo.u32 %a, %a, 4, %b;
    ld.shared.f32 %xd{j}, [%a];
",
            tok = 16 * j
        );
    }
    for i in 0..4 {
        for j in 0..4 {
            let n = 4 * i + j;
            let _ = write!(
                out,
                "    cvt.rn.f32.s32 %f, %is{n};
    mul.f32 %s, %wd{i}, %xd{j};
    fma.rn.f32 %acc{n}, %f, %s, %acc{n};
"
            );
        }
    }
    out.push_str(
        "    bar.sync 0;
    add.u32 %kb, %kb, 1;
    bra STEP;
STORE:
",
    );
    for i in 0..4 {
        for j in 0..4 {
            let n = 4 * i + j;
            let store = store(&format!("%acc{n}"), n);
            let _ = write!(
                out,
                "    add.u32 %a, %tr, {row};
    add.u32 %a, %a, %r0;
    add.u32 %b, %tt, {tok};
    setp.ge.u32 %c, %a, %rows;
    @%c bra SKIP{n};
    setp.ge.u32 %c, %b, %tokens;
    @%c bra SKIP{n};
    mad.lo.u32 %a, %b, %rows, %a;
    mul.wide.u32 %off, %a, 4;
    add.u64 %p, %y, %off;
{store}SKIP{n}:
",
                row = 8 * i,
                tok = 16 * j
            );
        }
    }
    out.push_str(
        "    ret;
}
",
    );
}

/// Модуль для sm_61 и новее.
pub fn source() -> String {
    let mut out = String::from(
        ".version 6.4
.target sm_61
.address_size 64
",
    );
    quantize(&mut out);
    gemm(&mut out);
    // ассемблер драйвера не принимает не-ASCII даже в комментариях
    out.lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}
