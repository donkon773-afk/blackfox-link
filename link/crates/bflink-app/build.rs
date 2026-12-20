//! Вшивает иконку `assets/bflink.ico` в bflink.exe: её показывают Проводник, ярлыки и панель задач.
//!
//! Без сторонних крейтов и без `rc.exe`: ICO перекладывается в двоичный файл ресурсов (`.res`) —
//! по ресурсу RT_ICON на размер плюс каталог RT_GROUP_ICON, — а `link.exe` MSVC принимает `.res`
//! прямо как входной файл.

use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// MOVEABLE | PURE | DISCARDABLE — как у `rc.exe` для иконок.
const ICON_FLAGS: u16 = 0x1030;

/// Ресурс с числовыми типом и именем: заголовок 32 байта, данные выровнены по 4.
fn resource(out: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
    let put16 = |o: &mut Vec<u8>, v: u16| o.extend_from_slice(&v.to_le_bytes());
    let put32 = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
    put32(out, data.len() as u32); // DataSize
    put32(out, 32); // HeaderSize
    put16(out, 0xFFFF);
    put16(out, kind); // TYPE
    put16(out, 0xFFFF);
    put16(out, id); // NAME
    put32(out, 0); // DataVersion
    put16(out, flags); // MemoryFlags
    put16(out, 0x0409); // LanguageId: английский (США), как по умолчанию у rc.exe
    put32(out, 0); // Version
    put32(out, 0); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// `.res` из ICO: картинки — как есть, каталог — с номерами ресурсов вместо смещений.
fn res_from_ico(ico: &[u8]) -> Result<Vec<u8>, String> {
    let u16_at = |i: usize| -> Result<u16, String> {
        ico.get(i..i + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or_else(|| "ICO обрезан".to_string())
    };
    let u32_at = |i: usize| -> Result<u32, String> {
        ico.get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| "ICO обрезан".to_string())
    };
    if u16_at(0)? != 0 || u16_at(2)? != 1 {
        return Err("это не ICO".into());
    }
    let count = u16_at(4)?;
    // пустой ресурс в начале (тип 0, имя 0, всё прочее нули) — признак 32-битного .res
    let mut out = vec![
        0, 0, 0, 0, 0x20, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0,
    ];
    out.extend_from_slice(&[0; 16]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&count.to_le_bytes());
    for i in 0..count as usize {
        let e = 6 + 16 * i;
        let (size, offset) = (u32_at(e + 8)? as usize, u32_at(e + 12)? as usize);
        let image = ico
            .get(offset..offset + size)
            .ok_or("картинка за концом ICO")?;
        let id = i as u16 + 1;
        resource(&mut out, RT_ICON, id, ICON_FLAGS, image);
        // GRPICONDIRENTRY: первые 12 байт записи ICO, затем номер ресурса
        group.extend_from_slice(&ico[e..e + 12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    resource(&mut out, RT_GROUP_ICON, 1, ICON_FLAGS, &group);
    Ok(out)
}

fn main() {
    println!("cargo:rerun-if-changed=assets/bflink.ico");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico = std::fs::read(manifest.join("assets/bflink.ico")).expect("assets/bflink.ico");
    let res = res_from_ico(&ico).unwrap_or_else(|e| panic!("assets/bflink.ico: {e}"));
    let path = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("bflink-icon.res");
    std::fs::write(&path, res).expect("bflink-icon.res");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
