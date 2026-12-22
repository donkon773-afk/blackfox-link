//! BF-Code и Strata на поддельном сервере: ключ, рассуждения, занятость, ошибки посреди ответа.
//! Отдельный файл: `BFLINK_HOME` — общее состояние процесса.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bflink_code::connectors;
use bflink_code::endpoints::{check_port, find_local_endpoints, EndpointState};
use bflink_code::providers::{context_window, local_key, stream_completion, EnvRegistry, RichMessage, SecretsStore, StreamResult};
use bflink_code::session::Effort;
use bflink_core::strata::Run;
use serde_json::{json, Value};

struct Request {
    path: String,
    auth: Option<String>,
    body: Value,
}

/// Сервер, который отдаёт заготовленные ответы по порядку и запоминает запросы. На `/health`
/// отвечает как Strata, если `strata`.
struct Fake {
    port: u16,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl Fake {
    fn new(strata: bool, replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut auth, mut length) = (String::new(), None, 0);
                let _ = reader.read_line(&mut first);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    let (name, value) = line.trim().split_once(':').unwrap_or_default();
                    match name.to_lowercase().as_str() {
                        "authorization" => auth = Some(value.trim().to_string()),
                        "content-length" => length = value.trim().parse().unwrap(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                let reply = if path == "/health" {
                    let v = json!({"service": if strata { "strata" } else { "other" }, "model": "m",
                                   "api_key": true, "loaded": true});
                    http(200, "application/json", "", &v.to_string())
                } else if path == "/v1/models" {
                    let code = if auth.is_some() { 200 } else { 401 };
                    http(code, "application/json", "", r#"{"data":[{"id":"m","context_length":8192}]}"#)
                } else {
                    let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    log.lock().unwrap().push(Request { path, auth, body });
                    replies.next().unwrap_or_else(|| http(500, "text/plain", "", "лишний запрос"))
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Self { port, seen }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn requests(&self) -> std::sync::MutexGuard<'_, Vec<Request>> {
        self.seen.lock().unwrap()
    }
}

fn http(code: u16, kind: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.0 {code} X\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn sse(events: &[Value]) -> String {
    let mut body = String::from(": keep-alive\n\n");
    for e in events {
        body.push_str(&format!("data: {e}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    http(200, "text/event-stream", "", &body)
}

fn delta(key: &str, text: &str) -> Value {
    json!({"choices": [{"delta": {key: text}}]})
}

fn ask(base: &str, tokens: u32, effort: Effort, stop: &AtomicBool) -> Result<StreamResult, String> {
    let messages = [RichMessage::text("user", "привет")];
    stream_completion(base, None, false, "", &messages, 0.2, tokens, effort, stop, |_, _| {})
}

/// Своя папка настроек; тесты этого файла идут по очереди.
fn home() -> (std::sync::MutexGuard<'static, ()>, PathBuf) {
    static ONE: Mutex<()> = Mutex::new(());
    let guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("bfcode-strata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("BFLINK_HOME", &dir);
    (guard, dir)
}

fn run(home: &std::path::Path, port: u16) {
    let run = Run {
        pid: 1,
        port,
        key: "run-key".into(),
    };
    run.save(home).unwrap();
}

#[test]
fn strata_gets_its_key_and_a_reasoning_budget_on_top_of_the_answer() {
    let (_one, home) = home();
    let answer = || sse(&[delta("reasoning_content", "думаю"), delta("content", "ответ")]);
    let ours = Fake::new(true, vec![answer(), answer()]);
    let other = Fake::new(false, vec![answer()]);
    run(&home, ours.port);
    let stop = AtomicBool::new(false);

    let r = ask(&ours.base(), 2560, Effort::High, &stop).unwrap();
    assert_eq!((r.reasoning.as_str(), r.content.as_str()), ("думаю", "ответ"));
    // короткому ответу — короткие рассуждения
    ask(&ours.base(), 1024, Effort::Max, &stop).unwrap();
    let seen = ours.requests();
    assert_eq!(seen[0].auth.as_deref(), Some("Bearer run-key"));
    let b = &seen[0].body;
    assert_eq!(b["reasoning_effort"], "high");
    assert_eq!((b["reasoning_budget_tokens"].as_u64(), b["max_tokens"].as_u64()), (Some(2560), Some(5120)));
    let b = &seen[1].body;
    assert_eq!(b["reasoning_effort"], "max");
    assert_eq!((b["reasoning_budget_tokens"].as_u64(), b["max_tokens"].as_u64()), (Some(1024), Some(2048)));

    ask(&other.base(), 2560, Effort::High, &stop).unwrap();
    let seen = other.requests();
    assert_eq!(seen[0].auth, None, "чужой сервер получил ключ Strata");
    assert_eq!(seen[0].body["max_tokens"], 2560);
    assert!(seen[0].body.get("reasoning_effort").is_none());
    assert!(seen[0].body.get("reasoning_budget_tokens").is_none());
}

#[test]
fn busy_server_is_asked_again_and_stop_ends_the_wait() {
    let (_one, _home) = home();
    let busy = |code| http(code, "application/json", "Retry-After: 1\r\n", r#"{"error":{"message":"queue is full"}}"#);
    let server = Fake::new(true, vec![busy(429), busy(503), sse(&[delta("content", "ок")])]);
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    assert_eq!(ask(&server.base(), 64, Effort::Low, &stop).unwrap().content, "ок");
    assert!(started.elapsed() >= Duration::from_secs(2));

    // «Стоп» во время ожидания: запрос больше не повторяется
    let server = Fake::new(true, vec![http(503, "application/json", "Retry-After: 30\r\n", "{}")]);
    let stop = Arc::new(AtomicBool::new(false));
    let later = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        later.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    assert!(ask(&server.base(), 64, Effort::Low, &stop).unwrap().cancelled);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(server.requests().len(), 1);

    // без Retry-After ждать нечего
    let server = Fake::new(true, vec![http(503, "text/plain", "", "нет памяти")]);
    let e = ask(&server.base(), 64, Effort::Low, &AtomicBool::new(false)).unwrap_err();
    assert!(e.contains("503") && e.contains("нет памяти"), "{e}");
}

/// Модель молчит: «Стоп» слышен и до первого байта ответа, и между его частями.
#[test]
fn stop_is_heard_while_the_model_is_silent() {
    let (_one, _home) = home();
    for head in ["", "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"нача\"}}]}\n\n"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for mut s in listener.incoming().flatten() {
                let _ = s.write_all(head.as_bytes());
                held.push(s);
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let later = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            later.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let r = ask(&base, 64, Effort::Low, &stop).unwrap();
        assert!(r.cancelled && started.elapsed() < Duration::from_millis(1600), "{:?}", started.elapsed());
        assert_eq!(r.content, if head.is_empty() { "" } else { "нача" });
    }
}

#[test]
fn window_of_a_closed_server_is_read_with_the_saved_key() {
    let (_one, home) = home();
    let server = Fake::new(true, Vec::new());
    run(&home, server.port);
    assert_eq!(context_window(&server.base(), None, false, "m"), Some(8192));
    // чужой адрес ключа не получает
    let other = Fake::new(true, Vec::new());
    assert_eq!(context_window(&other.base(), None, false, "m"), None);
}

/// На порту из настроек часто висит сервер разработки: это не сервер моделей.
#[test]
fn a_web_page_is_not_a_model_server() {
    let (_one, _home) = home();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.read(&mut [0u8; 2048]);
            let _ = s.write_all(http(200, "text/html", "", "<title>dev</title>").as_bytes());
        }
    });
    assert!(check_port(port).is_none());
    assert!(check_port(Fake::new(true, Vec::new()).port).is_some());
}

#[test]
fn error_in_the_middle_of_an_answer_is_not_an_answer() {
    let (_one, _home) = home();
    let broken = sse(&[
        delta("content", "нача"),
        json!({"error": {"type": "server_error", "message": "engine stopped"}}),
    ]);
    let server = Fake::new(true, vec![broken]);
    let e = ask(&server.base(), 64, Effort::Low, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(e, "engine stopped");
}

#[test]
fn saved_key_belongs_to_one_address_and_endpoints_report_states() {
    let (_one, home) = home();
    let foreign = Fake::new(true, Vec::new());
    let cfg = json!({"pc": {"server_port": foreign.port}});
    std::fs::write(home.join("terminal.json"), cfg.to_string()).unwrap();
    let find = |port: u16| {
        let base = format!("http://127.0.0.1:{port}");
        find_local_endpoints().into_iter().find(|e| e.base_url == base)
    };
    let found = find(foreign.port).unwrap();
    assert_eq!((found.engine, found.state), ("strata", EndpointState::KeyRequired));

    let mut env = EnvRegistry::default();
    let id = env.set_strata(&foreign.base());
    env.save().unwrap();
    let mut secrets = SecretsStore::default();
    secrets.provider_keys.insert(id.into(), "typed-key".into());
    secrets.save().unwrap();
    assert_eq!(local_key(&foreign.base()).as_deref(), Some("typed-key"));
    assert_eq!(local_key("http://127.0.0.1:9"), None);
    assert_eq!(local_key("https://example.com"), None);
    assert_eq!(find(foreign.port).unwrap().state, EndpointState::Ready);

    // своя Strata ещё загружается: порт закрыт
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    run(&home, closed);
    let found = find_local_endpoints();
    assert_eq!(found[0].base_url, format!("http://127.0.0.1:{closed}"));
    assert_eq!(found[0].state, EndpointState::Silent);
}

#[test]
fn connector_appears_with_our_strata_and_carries_its_key() {
    let (_one, home) = home();
    assert!(!connectors::load_connectors(None).iter().any(|c| c.name == "strata"));
    let server = Fake::new(true, vec![http(200, "application/json", "", r#"{"status":"unloaded"}"#)]);
    run(&home, server.port);
    let list = connectors::load_connectors(None);
    let (c, e) = connectors::find(&list, "strata", "unload").unwrap();
    assert!(!connectors::call_is_safe(c, e, &Value::Null), "выгрузка — только с подтверждением");
    let reply = connectors::call(c, e, &Value::Null, Duration::from_secs(5)).unwrap();
    assert!(reply.contains("unloaded") && !reply.contains("run-key"), "{reply}");
    let seen = server.requests();
    assert_eq!(seen[0].path, "/unload?wait=1");
    assert_eq!(seen[0].auth.as_deref(), Some("Bearer run-key"));
}
