//! Ярлыки Windows (`.lnk`, MS-SHLLINK): куда ведут и с какой рабочей папкой. Файл разбирается
//! сам, без COM: нужны два поля, а чтение не должно ничего запускать или искать.

use std::path::Path;

use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

#[derive(Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub target: String,
    pub work_dir: String,
}

pub fn read(path: &Path) -> Option<Shortcut> {
    // ярлык с большой картинкой бывает в сотни килобайт, но не больше
    if std::fs::metadata(path).ok()?.len() > 1 << 20 {
        return None;
    }
    parse(&std::fs::read(path).ok()?)
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Строка в кодировке системы (старые поля ярлыка).
fn ansi(b: &[u8]) -> String {
    if b.is_empty() {
        return String::new();
    }
    let mut out = vec![0u16; b.len()];
    let n = unsafe {
        MultiByteToWideChar(CP_ACP, 0, b.as_ptr(), b.len() as i32, out.as_mut_ptr(), out.len() as i32)
    };
    String::from_utf16_lossy(&out[..n.max(0) as usize])
}

fn utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
}

/// Строки LinkInfo заканчиваются нулём.
fn ansi_z(b: &[u8], at: usize) -> Option<String> {
    let s = b.get(at..)?;
    Some(ansi(&s[..s.iter().position(|&c| c == 0)?]))
}

fn utf16_z(b: &[u8], at: usize) -> Option<String> {
    let s = b.get(at..)?;
    let end = s.chunks_exact(2).position(|c| c == [0, 0])?;
    Some(utf16(&s[..end * 2]))
}

fn parse(b: &[u8]) -> Option<Shortcut> {
    const HEADER: usize = 0x4c;
    if u32_at(b, 0)? != HEADER {
        return None;
    }
    let flags = u32_at(b, 0x14)?;
    let has = |bit: usize| flags & bit != 0;
    let mut at = HEADER;
    if has(0x01) {
        at += 2 + u16_at(b, at)?; // список элементов оболочки
    }
    let mut target = String::new();
    if has(0x02) {
        let info = b.get(at..at + u32_at(b, at)?)?;
        let field = |i: usize| u32_at(info, i).filter(|&v| v != 0);
        // бит 1 — цель на диске этого ПК; сетевые ярлыки не нужны
        if u32_at(info, 8)? & 1 != 0 {
            // с размером заголовка 0x24 рядом лежат те же строки в UTF-16
            let wide = u32_at(info, 4)? >= 0x24;
            let base = match wide.then(|| field(28)).flatten() {
                Some(i) => utf16_z(info, i)?,
                None => ansi_z(info, field(16)?)?,
            };
            let tail = match wide.then(|| field(32)).flatten() {
                Some(i) => utf16_z(info, i)?,
                None => ansi_z(info, field(24)?)?,
            };
            target = base + &tail;
        }
        at += info.len();
    }
    // дальше по порядку: описание, относительный путь, рабочая папка
    let unicode = has(0x80);
    let mut work_dir = String::new();
    for bit in [0x04, 0x08, 0x10] {
        if !has(bit) {
            continue;
        }
        let len = u16_at(b, at)? * if unicode { 2 } else { 1 };
        let raw = b.get(at + 2..at + 2 + len)?;
        if bit == 0x10 {
            work_dir = if unicode { utf16(raw) } else { ansi(raw) };
        }
        at += 2 + len;
    }
    (!target.is_empty()).then_some(Shortcut { target, work_dir })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Собирает ярлык по описанию формата.
    fn link(target: &str, dir: &str, wide: bool) -> Vec<u8> {
        let z16 = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
        let mut b = vec![0u8; 0x4c];
        b[0] = 0x4c;
        b[0x14] = 0x01 | 0x02 | 0x04 | 0x10 | 0x80;
        b.extend([4, 0, 9, 9, 9, 9]); // список элементов, содержимое не важно
        let head = if wide { 0x24u32 } else { 0x1c };
        let name = b"C:\\Apps\\demo.exe\0";
        let mut info: Vec<u8> = Vec::new();
        let (base, tail) = (head, head + name.len() as u32);
        for v in [0, head, 1, 0, base, 0, tail] {
            info.extend(v.to_le_bytes());
        }
        if wide {
            let at = tail + 1;
            info.extend(at.to_le_bytes());
            info.extend((at + 2 * (target.encode_utf16().count() as u32 + 1)).to_le_bytes());
        }
        info.extend(name);
        info.push(0);
        if wide {
            info.extend(z16(target));
            info.extend(z16(""));
        }
        let size = info.len() as u32;
        info[..4].copy_from_slice(&size.to_le_bytes());
        b.extend(info);
        for s in ["описание", dir] {
            b.extend((s.encode_utf16().count() as u16).to_le_bytes());
            b.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        }
        b
    }

    #[test]
    fn target_and_folder_are_read_from_both_kinds_of_shortcut() {
        let s = parse(&link("", r"C:\Apps", false)).unwrap();
        assert_eq!((s.target.as_str(), s.work_dir.as_str()), (r"C:\Apps\demo.exe", r"C:\Apps"));
        let s = parse(&link(r"D:\Программы\demo.exe", r"D:\Программы", true)).unwrap();
        assert_eq!((s.target.as_str(), s.work_dir.as_str()), (r"D:\Программы\demo.exe", r"D:\Программы"));
    }

    #[test]
    fn a_cut_or_foreign_file_is_not_a_shortcut() {
        let whole = link(r"D:\x\demo.exe", r"D:\x", true);
        for n in 0..whole.len() {
            assert_eq!(parse(&whole[..n]), None, "{n}");
        }
        assert_eq!(parse(b"MZ"), None);
    }
}
