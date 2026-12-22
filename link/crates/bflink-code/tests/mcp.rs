//! MCP-клиент против настоящих собеседников: процесс (stdio) и HTTP-сервер.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bflink_code::mcp::{call_tool, disconnect, list_tools, McpServerConfig};
use serde_json::{json, Value};

const TOOLS: &str = r#"[
 {"name":"echo","description":"Повторить","inputSchema":{"type":"object","properties":{"text":{"type":"string"},"n":{"type":"integer"}},"required":["text"]},"annotations":{"readOnlyHint":true}},
 {"name":"pid","description":"Номер процесса","inputSchema":{"type":"object","properties":{}}},
 {"name":"hang","description":"Молчит","inputSchema":{"type":"object","properties":{}}},
 {"name":"die","description":"Падает","inputSchema":{"type":"object","properties":{}}},
 {"name":"fail","description":"Ошибка","inputSchema":{"type":"object","properties":{}}}]"#;

fn answer(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let text = |t: String, err: bool| json!({"content": [{"type": "text", "text": t}], "isError": err});
    let result = match msg["method"].as_str()? {
        "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": {"name": "fake"}, "instructions": "привет"}),
        "tools/list" => json!({"tools": serde_json::from_str::<Value>(TOOLS).unwrap()}),
        "tools/call" => match msg["params"]["name"].as_str()? {
            "echo" => text(format!("{} {}", msg["params"]["arguments"]["text"].as_str()?, msg["params"]["arguments"]["n"]), false),
            "pid" => text(std::process::id().to_string(), false),
            "fail" => text("не вышло".into(), true),
            "die" => {
                eprintln!("причина падения");
                std::process::exit(3)
            }
            _ => return None,
        },
        _ => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "нет метода"}})),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Не тест, а роль: этот же exe, запущенный как MCP-сервер.
#[test]
#[ignore]
fn fake_stdio_server() {
    if std::env::var_os("BFCODE_FAKE_MCP").is_none() {
        return;
    }
    println!("\nпосторонний баннер");
    for line in std::io::stdin().lock().lines() {
        let Ok(msg) = serde_json::from_str::<Value>(&line.unwrap()) else { continue };
        if let Some(a) = answer(&msg) {
            println!("{a}");
        }
    }
}

fn stdio(name: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        command: std::env::current_exe().unwrap().to_string_lossy().into_owned(),
        args: ["--exact", "fake_stdio_server", "--ignored", "--nocapture"].map(String::from).to_vec(),
        env: BTreeMap::from([("BFCODE_FAKE_MCP".to_string(), "1".to_string())]),
        timeout_secs: 1,
        ..Default::default()
    }
}

#[test]
fn one_process_serves_many_calls() {
    let cfg = stdio("many");
    let tools = list_tools(&cfg, None).unwrap();
    assert_eq!(tools.len(), 5);
    assert!(tools[0].read_only && !tools[1].read_only);
    let pid = call_tool(&cfg, "pid", Value::Null, None).unwrap();
    assert_eq!(pid, call_tool(&cfg, "pid", json!({}), None).unwrap(), "процесс должен быть один");
    assert_ne!(pid, std::process::id().to_string());
    assert_eq!(call_tool(&cfg, "echo", json!({"text": "Ливония", "n": "2"}), None).unwrap(), "Ливония 2");
    assert_eq!(call_tool(&cfg, "fail", Value::Null, None).unwrap_err(), "не вышло");
    disconnect(&cfg);
    let other = call_tool(&cfg, "pid", Value::Null, None).unwrap();
    assert_ne!(pid, other, "после отключения — новый процесс");
    disconnect(&cfg);
}

#[test]
fn silence_ends_by_timeout_and_by_stop() {
    let cfg = stdio("hang");
    list_tools(&cfg, None).unwrap();
    let t = Instant::now();
    let e = call_tool(&cfg, "hang", Value::Null, None).unwrap_err();
    assert!(e.contains("нет ответа") && t.elapsed() < Duration::from_secs(4), "{e}");

    let slow = McpServerConfig { timeout_secs: 600, ..stdio("hang-stop") };
    list_tools(&slow, None).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        s.store(true, Ordering::Relaxed);
    });
    let t = Instant::now();
    let e = call_tool(&slow, "hang", Value::Null, Some(&stop)).unwrap_err();
    assert!(e.contains("остановлено") && t.elapsed() < Duration::from_secs(3), "{e}");
    // соединение после отмены живо
    assert!(call_tool(&slow, "pid", Value::Null, None).is_ok());
    disconnect(&cfg);
    disconnect(&slow);
}

#[test]
fn crash_is_reported_and_next_call_reconnects() {
    let cfg = McpServerConfig { timeout_secs: 20, ..stdio("crash") };
    let e = call_tool(&cfg, "die", Value::Null, None).unwrap_err();
    assert!(e.contains("закрыл") && e.contains("причина падения"), "{e}");
    assert!(call_tool(&cfg, "pid", Value::Null, None).is_ok());
    disconnect(&cfg);
}

/// Мини-сервер HTTP: `sse` — ответ потоком событий; счётчик `calls` — сколько пришло `initialize`.
fn http(sse: bool, forget_after: usize) -> (String, Arc<AtomicUsize>) {
    http_silent_on(sse, forget_after, "")
}

/// То же, но на метод `mute` сервер не отвечает.
fn http_silent_on(sse: bool, forget_after: usize, mute: &'static str) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp/test/SECRET-TOKEN", l.local_addr().unwrap());
    let inits = Arc::new(AtomicUsize::new(0));
    let (n, mut seen) = (inits.clone(), 0usize);
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in l.incoming() {
            let mut s = s.unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut len, mut sid, mut line) = (0usize, false, String::new());
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                let low = line.to_lowercase();
                if let Some(v) = low.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                sid |= low.starts_with("mcp-session-id: s-1");
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let msg: Value = serde_json::from_slice(&body).unwrap();
            if msg["params"]["name"] == "hang" || msg["method"] == mute {
                held.push(s);
                continue;
            }
            let init = msg["method"] == "initialize";
            if init {
                n.fetch_add(1, Ordering::Relaxed);
                seen = 0;
            }
            seen += 1;
            let (status, ctype, out) = if !init && (!sid || seen > forget_after) {
                ("404 Not Found", "text/plain", String::new())
            } else {
                match answer(&msg) {
                    None => ("202 Accepted", "text/plain", String::new()),
                    Some(a) if sse => (
                        "200 OK",
                        "text/event-stream",
                        format!(": ping\n\nevent: message\ndata: {{\"method\":\"notifications/progress\"}}\n\ndata: {a}\n\n"),
                    ),
                    Some(a) => ("200 OK", "application/json", a.to_string()),
                }
            };
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nMcp-Session-Id: s-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
        }
    });
    (url, inits)
}

#[test]
fn http_json_and_event_stream() {
    for sse in [false, true] {
        let (url, inits) = http(sse, usize::MAX);
        let cfg = McpServerConfig { name: format!("http-{sse}"), url, timeout_secs: 5, ..Default::default() };
        assert_eq!(call_tool(&cfg, "echo", json!({"text": "да", "n": 1}), None).unwrap(), "да 1");
        assert!(call_tool(&cfg, "fail", Value::Null, None).is_err());
        assert_eq!(inits.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn silent_http_server_does_not_hold_stop() {
    let (url, _) = http(false, usize::MAX);
    let cfg = McpServerConfig { name: "http-hang".into(), url, timeout_secs: 600, ..Default::default() };
    list_tools(&cfg, None).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        s.store(true, Ordering::Relaxed);
    });
    let t = Instant::now();
    let e = call_tool(&cfg, "hang", Value::Null, Some(&stop)).unwrap_err();
    assert!(e.contains("остановлено") && t.elapsed() < Duration::from_millis(1200), "{e} {:?}", t.elapsed());
    // соединение после отмены живо
    assert_eq!(call_tool(&cfg, "echo", json!({"text": "да", "n": 1}), None).unwrap(), "да 1");
}

/// Сервер может замолчать и посреди подключения, когда ответа по протоколу никто не ждёт.
#[test]
fn silent_http_handshake_does_not_hold_stop() {
    let (url, inits) = http_silent_on(false, usize::MAX, "notifications/initialized");
    let cfg = McpServerConfig { name: "http-handshake".into(), url, timeout_secs: 600, ..Default::default() };
    let stop = Arc::new(AtomicBool::new(false));
    let (s, seen) = (stop.clone(), inits.clone());
    std::thread::spawn(move || {
        while seen.load(Ordering::Relaxed) == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(300));
        s.store(true, Ordering::Relaxed);
    });
    let t = Instant::now();
    let e = list_tools(&cfg, Some(&stop)).unwrap_err();
    assert!(e.contains("остановлено") && t.elapsed() < Duration::from_secs(5), "{e} {:?}", t.elapsed());
}

#[test]
fn lost_http_session_reconnects_on_next_call() {
    // initialize, initialized, tools/list, один вызов — дальше сервер «забывает» сессию
    let (url, inits) = http(false, 4);
    let cfg = McpServerConfig { name: "lost".into(), url, timeout_secs: 5, ..Default::default() };
    assert!(call_tool(&cfg, "echo", json!({"text": "1"}), None).is_ok());
    let e = call_tool(&cfg, "echo", json!({"text": "2"}), None).unwrap_err();
    assert!(e.contains("404") && !e.contains("SECRET-TOKEN"), "{e}");
    assert!(call_tool(&cfg, "echo", json!({"text": "3"}), None).is_ok());
    assert_eq!(inits.load(Ordering::Relaxed), 2);
}

#[test]
fn unreachable_http_does_not_leak_token() {
    let cfg = McpServerConfig { name: "off".into(), url: "http://127.0.0.1:1/mcp/x/SECRET-TOKEN".into(), ..Default::default() };
    let e = list_tools(&cfg, None).unwrap_err();
    assert!(!e.contains("SECRET-TOKEN"), "{e}");
}

/// Живой сервер этого ПК: `BFCODE_MCP_REAL` — запись сервера из mcp.json,
/// `BFCODE_MCP_CALL` — `инструмент {"аргументы":…}`. Только по явному запуску.
#[test]
#[ignore]
fn real_server() {
    let Ok(raw) = std::env::var("BFCODE_MCP_REAL") else { return };
    let cfg: McpServerConfig = serde_json::from_str(&raw).unwrap();
    let t = Instant::now();
    let tools = list_tools(&cfg, None).unwrap();
    println!("{}: инструментов {}, подключение {} мс", cfg.target(), tools.len(), t.elapsed().as_millis());
    if let Ok(call) = std::env::var("BFCODE_MCP_CALL") {
        let (tool, args) = call.split_once(' ').unwrap_or((&call, "{}"));
        for _ in 0..2 {
            let t = Instant::now();
            let out = call_tool(&cfg, tool, serde_json::from_str(args).unwrap(), None);
            println!("{tool}: {} мс\n{:.600}", t.elapsed().as_millis(), out.unwrap_or_else(|e| format!("ОШИБКА {e}")));
        }
    }
    disconnect(&cfg);
}
