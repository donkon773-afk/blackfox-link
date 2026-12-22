//! Страница из папки проекта для невидимого браузера.
//!
//! Открытая как `file://`, страница подгружала бы любые файлы этого ПК и `\\узел\папка`. Здесь
//! папка проекта раздаётся с временного порта 127.0.0.1, пока браузер работает, и каждый путь
//! проходит через [`Project::path`]: странице видно ровно то, что доступно и самой модели.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::connectors::url_encode;
use crate::util::new_token;
use crate::Project;

/// Сервер одной страницы: закрывается вместе со значением.
pub struct Page {
    pub url: String,
    port: u16,
    stop: Arc<AtomicBool>,
}

struct Site {
    project: Project,
    /// Начало адреса: без него другие программы и сайты в обычном браузере папку не прочитают.
    base: String,
    /// Сама страница, путь от корня проекта.
    page: String,
    online: bool,
}

impl Page {
    /// `online` — странице открыт интернет. Тогда остальные файлы проекта она может только
    /// показать, но не прочитать: иначе чужая страница унесла бы их с собой.
    pub fn open(root: &Path, page: &Path, online: bool) -> Result<Self, String> {
        let project = Project::new(root).map_err(|e| e.to_string())?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let site = Arc::new(Site { page: project.relative(page), base: format!("/{}/", new_token()), project, online });
        let url = format!("http://127.0.0.1:{port}{}{}", site.base, url_encode(&site.page));
        let stop = Arc::new(AtomicBool::new(false));
        let ended = stop.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if ended.load(Ordering::Relaxed) {
                    break;
                }
                // браузер открывает соединения про запас и молчит в них: каждому свой поток
                if let Ok(s) = stream {
                    let site = site.clone();
                    std::thread::spawn(move || site.answer(s));
                }
            }
        });
        Ok(Self { url, port, stop })
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // будит поток, который ждёт соединения
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

impl Site {
    fn answer(&self, mut stream: TcpStream) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut head = BufReader::new(stream.try_clone()?.take(64 * 1024));
        let (mut first, mut dest) = (String::new(), String::new());
        head.read_line(&mut first)?;
        loop {
            let mut line = String::new();
            if head.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((_, v)) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-dest")) {
                dest = v.trim().to_lowercase();
            }
        }
        let mut words = first.split_whitespace();
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let found = if matches!(method, "GET" | "HEAD") { self.file(target, &dest) } else { None };
        if let Some((file, len, kind)) = found {
            // без типа браузер определяет его по содержимому сам, как у файла
            let kind = if kind.is_empty() { String::new() } else { format!("Content-Type: {kind}\r\n") };
            write!(stream, "HTTP/1.1 200 OK\r\n{kind}Content-Length: {len}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")?;
            if method == "GET" {
                std::io::copy(&mut file.take(len), &mut stream)?;
            }
        } else {
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        }
        // Первой соединение закрывает другая сторона: сокет, закрытый сразу после ответа, на
        // занятом ПК изредка обрывает его вместе с непрочитанным концом
        stream.shutdown(Shutdown::Write)?;
        std::io::copy(&mut head, &mut std::io::sink())?;
        Ok(())
    }

    fn file(&self, target: &str, dest: &str) -> Option<(File, u64, &'static str)> {
        let rel = target.strip_prefix(&self.base)?.split(['?', '#']).next()?;
        let path = self.project.path(&percent_decode(rel)?).ok()?;
        let kind = content_type(&path);
        if self.online && self.project.relative(&path) != self.page && !shown_only(dest, kind) {
            return None;
        }
        let file = File::open(&path).ok()?;
        let meta = file.metadata().ok().filter(|m| m.is_file())?;
        Some((file, meta.len(), kind))
    }
}

/// Берёт ли браузер файл для показа или выполнения (`Sec-Fetch-Dest`), а не чтобы отдать
/// содержимое странице, как `fetch` и вложенный кадр.
fn shown_only(dest: &str, kind: &str) -> bool {
    match dest {
        "script" => kind == JS,
        "style" => kind == "text/css",
        "image" => kind.starts_with("image/"),
        "font" => kind.starts_with("font/"),
        "audio" | "video" => kind.starts_with("audio/") || kind.starts_with("video/"),
        _ => false,
    }
}

const JS: &str = "text/javascript";

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => JS,
        "css" => "text/css",
        "json" | "map" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "",
    }
}

pub fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            b
        });
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// Ответ на запрос: код и тело.
    fn get(page: &Page, target: &str, dest: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", page.port)).unwrap();
        write!(s, "GET {target} HTTP/1.1\r\nHost: x\r\nSec-Fetch-Dest: {dest}\r\n\r\n").unwrap();
        let mut raw = String::new();
        s.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.to_string())
    }

    fn site() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel, text) in [
            ("сайт/a b.html", "СТРАНИЦА"), ("сайт/app.js", "СКРИПТ"), ("сайт/style.css", "СТИЛЬ"), ("data.json", "ДАННЫЕ"), (".env", "SECRET"),
            (".git/config", "SECRET"), ("keys/a.pem", "SECRET"),
        ] {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn page_gets_only_what_the_model_may_read() {
        let dir = site();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("x.txt"), "SECRET").unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&dir.path().join("link"), &outside.path().to_path_buf()])
            .output()
            .unwrap()
            .status
            .success());
        let root = Project::new(dir.path()).unwrap();
        let page = Page::open(root.root(), &root.path("сайт/a b.html").unwrap(), false).unwrap();
        let target = page.url.strip_prefix(&format!("http://127.0.0.1:{}", page.port)).unwrap().to_string();
        assert_eq!(get(&page, &target, "document"), (200, "СТРАНИЦА".into()));
        let base = target[..target[1..].find('/').unwrap() + 2].to_string();
        assert_eq!(get(&page, &format!("{base}data.json?v=1"), "empty"), (200, "ДАННЫЕ".into()));
        let full = outside.path().join("x.txt").to_string_lossy().replace('\\', "/");
        for rel in [
            ".env", "%2eenv", ".git/config", "keys/a.pem", "link/x.txt", "../x.txt", "%2e%2e/x.txt", "..%5cx.txt", "сайт", "", "нет.txt",
            &full, "%5c%5c127.0.0.1%5cc$%5cx", ".env::$DATA", "%zz",
        ] {
            let (code, body) = get(&page, &format!("{base}{rel}"), "empty");
            assert!(code == 404 && body.is_empty(), "{rel}: {code} {body}");
        }
        // без начала адреса папку не прочитает никто
        assert_eq!(get(&page, "/data.json", "empty").0, 404);
        let port = page.port;
        drop(page);
        std::thread::sleep(Duration::from_millis(300));
        assert!(TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300)).is_err(), "порт закрыт вместе со страницей");
    }

    #[test]
    fn page_with_internet_cannot_read_other_files() {
        let dir = site();
        let root = Project::new(dir.path()).unwrap();
        let page = Page::open(root.root(), &root.path("сайт/a b.html").unwrap(), true).unwrap();
        let target = page.url.strip_prefix(&format!("http://127.0.0.1:{}", page.port)).unwrap().to_string();
        let near = target.strip_suffix("a%20b.html").unwrap();
        assert_eq!(get(&page, &target, "document").0, 200);
        for (rel, dest, code) in [
            ("app.js", "script", 200), ("style.css", "style", 200), ("app.js", "empty", 404), ("app.js", "iframe", 404), ("style.css", "", 404),
            ("../data.json", "script", 404), ("app.js", "document", 404),
        ] {
            assert_eq!(get(&page, &format!("{near}{rel}"), dest).0, code, "{rel} {dest}");
        }
    }
}
