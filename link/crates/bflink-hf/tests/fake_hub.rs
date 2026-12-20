//! Поддельный Hugging Face на 127.0.0.1: поиск, дерево, докачка, перенаправление на «CDN».

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use bflink_hf::{split_parts, target_path, HfClient, HfError, HfFile};
use sha2::{Digest, Sha256};

const DATA: &[u8] = b"GGUF-0123456789-abcdefghijklmnopqrstuvwxyz";

/// Запросы, увиденные сервером: (первая строка, заголовки).
type Seen = Arc<Mutex<Vec<(String, String)>>>;

fn serve(handler: impl Fn(&str, &str) -> (String, Vec<u8>) + Send + 'static) -> (String, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut first, mut headers) = (String::new(), String::new());
            r.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap() <= 2 {
                    break;
                }
                headers.push_str(&line.to_ascii_lowercase());
            }
            log.lock().unwrap().push((first.clone(), headers.clone()));
            let (head, body) = handler(&first, &headers);
            let _ = write!(
                s,
                "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(&body);
        }
    });
    (url, seen)
}

fn ranged(headers: &str) -> (String, Vec<u8>) {
    match headers
        .lines()
        .find_map(|l| l.strip_prefix("range: bytes="))
    {
        Some(r) => {
            let from: usize = r.trim().trim_end_matches('-').parse().unwrap();
            ("206 Partial Content".into(), DATA[from..].to_vec())
        }
        None => ("200 OK".into(), DATA.to_vec()),
    }
}

fn file() -> HfFile {
    let sha = Sha256::digest(DATA)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    HfFile {
        path: "m-Q4.gguf".into(),
        size: DATA.len() as u64,
        sha256: Some(sha),
    }
}

#[test]
fn search_and_tree_are_parsed() {
    let (url, seen) = serve(|first, _| {
        let body = if first.contains("/tree/main") {
            r#"[{"type":"directory","path":"sub","size":0},
                {"type":"file","path":"README.md","size":10},
                {"type":"file","path":"m-Q4.gguf","size":134,"lfs":{"oid":"abc","size":5000}}]"#
        } else {
            r#"[{"id":"a/b","downloads":7,"likes":1,"gated":false}]"#
        };
        ("200 OK".into(), body.as_bytes().to_vec())
    });
    let hf = HfClient::with_base(&url, None);
    assert_eq!(hf.search("qwen 3 &x", 5).unwrap()[0].id, "a/b");
    let files = hf.files("a/b").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        (files[0].size, files[0].sha256.as_deref()),
        (5000, Some("abc"))
    );
    assert!(seen.lock().unwrap()[0]
        .0
        .contains("search=qwen%203%20%26x&filter=gguf"));
    assert!(matches!(hf.files("../etc"), Err(HfError::BadName(_))));
}

#[test]
fn downloads_resumes_and_verifies() {
    let (url, seen) = serve(|_, h| ranged(h));
    let dir = tempfile::tempdir().unwrap();
    let hf = HfClient::with_base(&url, None);
    let target = target_path(dir.path(), "a/b", "m-Q4.gguf").unwrap();
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(target.with_extension("gguf.part"), &DATA[..10]).unwrap();

    let mut last = 0;
    let got = hf
        .download("a/b", &file(), dir.path(), &AtomicBool::new(false), |p| {
            last = p.done;
        })
        .unwrap();
    assert_eq!(std::fs::read(&got).unwrap(), DATA);
    assert_eq!(last, DATA.len() as u64);
    assert!(seen.lock().unwrap()[0].1.contains("range: bytes=10-"));

    // повторный вызов не обращается к сети
    hf.download("a/b", &file(), dir.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn bad_checksum_and_cancel_leave_no_ready_file() {
    let (url, _) = serve(|_, h| ranged(h));
    let dir = tempfile::tempdir().unwrap();
    let hf = HfClient::with_base(&url, None);
    let wrong = HfFile {
        sha256: Some("00".repeat(32)),
        ..file()
    };
    let no = AtomicBool::new(false);
    assert!(matches!(
        hf.download("a/b", &wrong, dir.path(), &no, |_| {}),
        Err(HfError::Checksum)
    ));
    let target = target_path(dir.path(), "a/b", "m-Q4.gguf").unwrap();
    assert!(!target.exists() && !target.with_extension("gguf.part").exists());

    let yes = AtomicBool::new(true);
    assert!(matches!(
        hf.download("a/b", &file(), dir.path(), &yes, |_| {}),
        Err(HfError::Cancelled)
    ));
    assert!(!target.exists());
}

#[test]
fn token_is_not_forwarded_to_the_cdn() {
    let (cdn, cdn_seen) = serve(|_, h| ranged(h));
    // другое имя хоста, чтобы перенаправление было на «чужой» адрес
    let cdn = cdn.replace("127.0.0.1", "localhost");
    let (hub, hub_seen) =
        serve(move |_, _| (format!("302 Found\r\nLocation: {cdn}/blob"), Vec::new()));
    let dir = tempfile::tempdir().unwrap();
    HfClient::with_base(&hub, Some("hf_secret".into()))
        .download("a/b", &file(), dir.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(hub_seen.lock().unwrap()[0]
        .1
        .contains("authorization: bearer hf_secret"));
    assert!(!cdn_seen.lock().unwrap()[0].1.contains("authorization"));
}

#[test]
fn unsafe_names_are_rejected_and_parts_are_grouped() {
    let dir = std::path::Path::new("m");
    for bad in [
        "../x.gguf",
        "a\\b.gguf",
        "c:x.gguf",
        "nul.gguf",
        "x/../y.gguf",
    ] {
        assert!(target_path(dir, "a/b", bad).is_err(), "{bad}");
    }
    let f = |p: &str| HfFile {
        path: p.into(),
        size: 1,
        sha256: None,
    };
    let files = [
        f("q/m-00002-of-00002.gguf"),
        f("q/m-00001-of-00002.gguf"),
        f("other.gguf"),
    ];
    let parts = split_parts(&files, "q/m-00002-of-00002.gguf");
    assert_eq!(parts.len(), 2);
    assert!(parts[0].path.ends_with("00001-of-00002.gguf"));
    assert_eq!(split_parts(&files, "other.gguf").len(), 1);
}

/// Настоящий Hugging Face, только чтение. Запуск: `cargo test -p bflink-hf -- --ignored`.
#[test]
#[ignore = "нужен интернет"]
fn live_search_and_tree() {
    let hf = HfClient::new(None);
    let models = hf.search("qwen3 0.6b", 3).unwrap();
    assert!(!models.is_empty());
    let files = hf.files(&models[0].id).unwrap();
    println!("{}: {} gguf", models[0].id, files.len());
    assert!(files.iter().any(|f| f.size > 1 << 20 && f.sha256.is_some()));
}
