//! Компактный QR-код (Byte mode, ECC Level L, версии 1–6) на чистом Rust,
//! чтобы сканировать ссылку Remote Control прямо с экрана BlackFox Link.

/// Возвращает квадратную матрицу `size × size` (`true` = тёмный модуль) или `None`,
/// если строка слишком длинная для версии 6 (> 134 байт).
pub fn encode_matrix(text: &str) -> Option<Vec<Vec<bool>>> {
    let data = text.as_bytes();
    // (version, size, total_codewords, ec_codewords, max_bytes, align_pos)
    const SPECS: [(usize, usize, usize, usize, usize, Option<usize>); 6] = [
        (1, 21, 26, 7, 17, None),
        (2, 25, 44, 10, 32, Some(18)),
        (3, 29, 70, 15, 53, Some(22)),
        (4, 33, 100, 20, 78, Some(26)),
        (5, 37, 134, 26, 106, Some(30)),
        (6, 41, 172, 36, 134, Some(34)),
    ];
    let (ver, size, total_cw, ec_cw, _, align) = *SPECS.iter().find(|s| data.len() <= s.4)?;
    let data_cw = total_cw - ec_cw;
    let mut bits = Vec::new();
    push_bits(&mut bits, 0b0100, 4); // Byte mode
    push_bits(&mut bits, data.len() as u32, if ver <= 9 { 8 } else { 16 });
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }
    let term = (data_cw * 8).saturating_sub(bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut codewords = Vec::with_capacity(total_cw);
    for chunk in bits.chunks(8) {
        let mut v = 0u8;
        for (i, &bit) in chunk.iter().enumerate() {
            if bit {
                v |= 1 << (7 - i);
            }
        }
        codewords.push(v);
    }
    let mut pad = [0xECu8, 0x11u8];
    let mut pi = 0;
    while codewords.len() < data_cw {
        codewords.push(pad[pi % 2]);
        pi += 1;
        let _ = &mut pad;
    }
    // Для версий 5-6 несколько EC-блоков: используем упрощённую 1-блочную таблицу для v1..v4,
    // а для v5/v6 — чередование 2 блоков (QR spec Table 9).
    let final_stream = match ver {
        1..=4 => {
            let mut out = codewords.clone();
            out.extend(rs_ec(&codewords, ec_cw));
            out
        }
        5 => {
            // 1 блок 108/26 -> не поддерживается в 1-блочном? В v5 ECC-L 1 блок (134, 108, 26)!
            let mut out = codewords.clone();
            out.extend(rs_ec(&codewords, ec_cw));
            out
        }
        6 => {
            // v6 ECC-L: 2 блока по (86, 68, 18)
            let (d1, d2) = codewords.split_at(68);
            let e1 = rs_ec(d1, 18);
            let e2 = rs_ec(d2, 18);
            let mut out = Vec::with_capacity(total_cw);
            for i in 0..68 {
                out.push(d1[i]);
                out.push(d2[i]);
            }
            for i in 0..18 {
                out.push(e1[i]);
                out.push(e2[i]);
            }
            out
        }
        _ => return None,
    };

    let mut mat = vec![vec![false; size]; size];
    let mut reserved = vec![vec![false; size]; size];

    place_finder(&mut mat, &mut reserved, 0, 0);
    place_finder(&mut mat, &mut reserved, size - 7, 0);
    place_finder(&mut mat, &mut reserved, 0, size - 7);
    if let Some(a) = align {
        for r in (a - 2)..=(a + 2) {
            for c in (a - 2)..=(a + 2) {
                let d = (r as i32 - a as i32).abs().max((c as i32 - a as i32).abs());
                mat[r][c] = d != 1;
                reserved[r][c] = true;
            }
        }
    }
    for i in 8..(size - 8) {
        mat[6][i] = i % 2 == 0;
        reserved[6][i] = true;
        mat[i][6] = i % 2 == 0;
        reserved[i][6] = true;
    }
    // Dark module + format placeholders.
    mat[size - 8][8] = true;
    reserved[size - 8][8] = true;
    for i in 0..9 {
        reserved[8][i] = true;
        reserved[i][8] = true;
    }
    for i in (size - 8)..size {
        reserved[8][i] = true;
    }
    for i in (size - 7)..size {
        reserved[i][8] = true;
    }

    // Зигзагообразное размещение битов.
    let mut stream_bits = Vec::with_capacity(final_stream.len() * 8);
    for b in final_stream {
        push_bits(&mut stream_bits, b as u32, 8);
    }
    let mut bi = 0;
    let mut col = size as i32 - 1;
    let mut upward = true;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        let rows: Vec<usize> = if upward {
            (0..size).rev().collect()
        } else {
            (0..size).collect()
        };
        for r in rows {
            for dc in 0..2 {
                let c = (col - dc) as usize;
                if !reserved[r][c] {
                    let bit = stream_bits.get(bi).copied().unwrap_or(false);
                    // Маска 0: (r + c) % 2 == 0
                    mat[r][c] = bit ^ ((r + c) % 2 == 0);
                    bi += 1;
                }
            }
        }
        col -= 2;
        upward = !upward;
    }
    // Format string для ECC-L (01) и маски 0 (000) => 0x77C4.
    let fmt: u16 = 0x77C4;
    for i in 0..15 {
        let bit = ((fmt >> (14 - i)) & 1) == 1;
        // Горизонтальная копия
        let (r, c) = match i {
            0..=5 => (8, i),
            6 => (8, 7),
            7 => (8, 8),
            8 => (7, 8),
            _ => (14 - i, 8),
        };
        mat[r][c] = bit;
        // Вертикальная / правая копия
        let (r2, c2) = if i < 7 {
            (size - 1 - i, 8)
        } else {
            (8, size - 15 + i)
        };
        mat[r2][c2] = bit;
    }
    Some(mat)
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) == 1);
    }
}

fn place_finder(mat: &mut [Vec<bool>], res: &mut [Vec<bool>], r0: usize, c0: usize) {
    let size = mat.len() as i32;
    for dr in -1..=7 {
        for dc in -1..=7 {
            let r = r0 as i32 + dr;
            let c = c0 as i32 + dc;
            if r < 0 || c < 0 || r >= size || c >= size {
                continue;
            }
            let dark = dr >= 0
                && dr <= 6
                && dc >= 0
                && dc <= 6
                && (dr == 0 || dr == 6 || dc == 0 || dc == 6 || (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4));
            mat[r as usize][c as usize] = dark;
            res[r as usize][c as usize] = true;
        }
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    p
}

fn rs_ec(data: &[u8], ec_len: usize) -> Vec<u8> {
    let mut gen = vec![1u8];
    let mut alpha = 1u8;
    for _ in 0..ec_len {
        let mut next = vec![0u8; gen.len() + 1];
        for (i, &g) in gen.iter().enumerate() {
            next[i] ^= g;
            next[i + 1] ^= gf_mul(g, alpha);
        }
        gen = next;
        alpha = gf_mul(alpha, 2);
    }
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.remove(0);
        rem.push(0);
        for i in 0..ec_len {
            rem[i] ^= gf_mul(gen[i + 1], factor);
        }
    }
    rem
}
