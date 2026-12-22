//! Архивы TAR для тестов: записи задаются по одной, в том числе такие, каких обычная программа
//! не создаст.

/// Запись: имя, тип (`b'0'` файл, `b'1'` жёсткая ссылка, `b'2'` символьная…), цель ссылки, данные.
pub type Entry<'a> = (&'a str, u8, &'a str, &'a [u8]);

pub fn tar(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, kind, link, data) in entries {
        // без размера в заголовке PAX данные жёсткой ссылки программа не читает
        if kind == b'1' && !data.is_empty() {
            let size = format!("size={}\n", data.len());
            let len = (1..).find(|n: &usize| n.to_string().len() + 1 + size.len() == *n).unwrap();
            block(&mut out, "pax", b'x', "", format!("{len} {size}").as_bytes());
        }
        block(&mut out, name, kind, link, data);
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn block(out: &mut Vec<u8>, name: &str, kind: u8, link: &str, data: &[u8]) {
    let mut h = [0u8; 512];
    let mut put = |at: usize, text: &[u8]| h[at..at + text.len()].copy_from_slice(text);
    put(0, name.as_bytes());
    put(100, b"0000644\0");
    put(108, b"0000000\0");
    put(116, b"0000000\0");
    put(124, format!("{:011o}\0", data.len()).as_bytes());
    put(136, b"00000000000\0");
    put(148, b"        ");
    put(156, &[kind]);
    put(157, link.as_bytes());
    put(257, b"ustar\x0000");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(512), 0);
}
