//! Настоящий `bfcode.exe` против поддельного сервера модели: события, коды выхода,
//! продолжение сессий, команды `mcp` и `serve-mcp`.

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Сервер `/v1/chat/completions`: отдаёт готовые ответы по очереди потоком SSE.
struct Model {
    port: u16,
    /// Тела запросов в порядке прихода.
    seen: Arc<Mutex<Vec<Value>>>,
}

/// Ответ-«зависание»: соединение принято, данных нет.
const HANG: &str = "<hang>";

fn model(replies: &[&str]) -> Model {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let queue: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(replies.iter().map(|s| s.to_string()).collect()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, queue, log) = (s.unwrap(), queue.clone(), log.clone());
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut len, mut line) = (0usize, String::new());
                while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; len];
                if len == 0 || r.read_exact(&mut body).is_err() {
                    return; // проверка порта
                }
                let body: Value = serde_json::from_slice(&body).unwrap();
                let stream = body["stream"] == true;
                log.lock().unwrap().push(body);
                let reply = queue.lock().unwrap().pop_front().expect("ответы модели кончились");
                if reply == HANG {
                    std::thread::sleep(Duration::from_secs(60));
                    return;
                }
                if !stream {
                    let out = json!({"choices": [{"message": {"content": reply}}]}).to_string();
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
                    return;
                }
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                let _ = write!(s, "data: {}\n\n", json!({"choices": [{"delta": {"reasoning_content": "думаю"}}]}));
                for part in reply.chars().collect::<Vec<_>>().chunks(5) {
                    let text: String = part.iter().collect();
                    let _ = write!(s, "data: {}\n\n", json!({"choices": [{"delta": {"content": text}}]}));
                }
                let _ = write!(s, "data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": {}}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}}));
            });
        }
    });
    Model { port, seen }
}

struct Bench {
    _dir: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
}

fn bench() -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let (home, work) = (dir.path().join("home"), dir.path().join("work"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    // язык сообщений не должен зависеть от Windows, на которой идут тесты
    fs::write(home.join("language.txt"), "ru").unwrap();
    fs::write(work.join("a.txt"), "x = 1\n").unwrap();
    Bench { _dir: dir, home, work }
}

impl Bench {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bfcode"));
        c.args(args)
            .current_dir(&self.work)
            .env("BFLINK_HOME", &self.home)
            // личные инструкции и агенты пользователя в тест не попадают
            .env("USERPROFILE", &self.home)
            .env("HOME", &self.home)
            .env_remove("BFCODE_API_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let Output { status, stdout, stderr } = self.cmd(args).output().unwrap();
        (status.code().unwrap(), String::from_utf8(stdout).unwrap(), String::from_utf8(stderr).unwrap())
    }

    /// Ход с `--output jsonl`: код выхода, события, stderr.
    fn jsonl(&self, port: u16, args: &[&str]) -> (i32, Vec<Value>, String) {
        let port = port.to_string();
        let mut all = vec!["--output", "jsonl", "--port", &port];
        all.extend(args);
        let (code, out, err) = self.run(&all);
        (code, out.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"))).collect(), err)
    }

    fn sessions(&self) -> Vec<Value> {
        serde_json::from_str(&self.run(&["sessions", "--json"]).1).unwrap()
    }
}

fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

/// Последнее сообщение, которое получила модель.
fn last(request: &Value) -> &str {
    request["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap()
}

const READ: &str = r#"{"action":"read","path":"a.txt"}"#;
const EDIT: &str = r#"{"action":"edit","path":"a.txt","old":"x = 1","new":"x = 2"}"#;
const SHELL: &str = r#"{"action":"shell","command":"echo hi > made.txt"}"#;

#[test]
fn task_with_tools_then_resume_and_continue() {
    let b = bench();
    let m = model(&[
        &format!("Сначала прочитаю.\n{READ}"),
        EDIT,
        r#"{"action":"done","message":"Поменял x."}"#,
        "Это было число 2.",
        "И снова здесь.",
    ]);
    let (code, ev, err) = b.jsonl(m.port, &["--no-input", "--permission", "auto-edit", "--", "--поменяй", "x"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(fs::read_to_string(b.work.join("a.txt")).unwrap(), "x = 2\n");
    let order: Vec<&str> = ev.iter().map(|e| e["type"].as_str().unwrap()).filter(|t| !matches!(*t, "text" | "context")).collect();
    assert_eq!(
        order,
        ["session", "thinking", "usage", "tool", "tool_result", "thinking", "usage", "tool", "file_change", "tool_result", "thinking", "usage", "final"]
    );
    let tools: Vec<_> = of(&ev, "tool").iter().map(|t| (t["name"].as_str().unwrap(), t["input"].as_str().unwrap())).collect();
    assert_eq!(tools, [("read", "a.txt"), ("edit", "a.txt")]);
    assert!(of(&ev, "tool_result").iter().all(|r| r["ok"] == true));
    assert_eq!(of(&ev, "file_change")[0]["path"], "a.txt");
    assert!(of(&ev, "context")[0]["limit"].as_u64().unwrap() > 0);
    assert_eq!(of(&ev, "usage").last().unwrap()["usage"], json!({"prompt_tokens": 30, "completion_tokens": 6, "tool_calls": 2}));
    let text: String = of(&ev, "text").iter().map(|t| t["delta"].as_str().unwrap()).collect();
    assert_eq!(text.split_whitespace().collect::<Vec<_>>().join(" "), "Сначала прочитаю. Поменял x.");
    assert_eq!(of(&ev, "final")[0]["text"], "Поменял x.");
    let id = of(&ev, "session")[0]["id"].as_str().unwrap().to_string();

    let (code, ev, err) = b.jsonl(m.port, &["--no-input", "--resume", &id, "Какое число?"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(of(&ev, "session")[0]["id"], id.as_str());
    let sent = m.seen.lock().unwrap().last().unwrap().clone();
    let talk: Vec<&str> = sent["messages"].as_array().unwrap()[1..].iter().map(|m| m["content"].as_str().unwrap()).collect();
    assert_eq!(talk, ["--поменяй x", "Поменял x.", "Какое число?"]);

    // --continue находит ту же сессию по папке, из другой папки — нет
    let (code, ev, _) = b.jsonl(m.port, &["--no-input", "--continue", "Ещё"]);
    assert_eq!((code, &of(&ev, "session")[0]["id"]), (0, &json!(id)));
    let list = b.sessions();
    assert_eq!(list.len(), 1);
    assert_eq!((&list[0]["messages"], &list[0]["permission"]), (&json!(6), &json!("auto-edit")));
    let other = b.home.to_string_lossy().into_owned();
    let (code, ev, _) = b.jsonl(m.port, &["--continue", "--root", &other, "Ещё"]);
    assert_eq!((code, ev[0]["type"].as_str()), (1, Some("error")));
    assert_eq!(b.jsonl(m.port, &["--resume", "s-нет", "Ещё"]).0, 1);
}

#[test]
fn refused_action_is_exit_code_2() {
    let b = bench();
    // --no-input отклоняет сам; без него закрытый stdin — тоже «нет», а не ожидание
    for extra in [&["--no-input"][..], &[]] {
        // после отказа модель ещё может ответить словами, но код выхода помнит об отказе
        let m = model(&[SHELL, "Без команды не обойтись."]);
        let (code, ev, err) = b.jsonl(m.port, &[&["--permission", "auto", "сделай"], extra].concat());
        assert_eq!(code, 2, "{err}");
        assert_eq!(of(&ev, "denied"), [&json!({"type": "denied", "tool": "shell"})]);
        assert_eq!(of(&ev, "tool_result")[0]["ok"], false);
        assert_eq!(ev.last().unwrap()["type"], "final");
        let seen = m.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        // модель знает, что спрашивать некого и чем можно обойтись
        let heard = last(&seen[1]);
        assert!(heard.contains("nobody can approve") && heard.contains("with edit, not with an MCP tool"), "{heard}");
        assert!(!b.work.join("made.txt").exists());
    }
    // модель настаивает: ход кончается понятным итогом, а не пояснением для модели
    let edit = r#"{"action":"write","path":"new.txt","content":"x"}"#;
    let m = model(&[edit, SHELL, SHELL, SHELL]);
    let (code, ev, _) = b.jsonl(m.port, &["--permission", "auto", "--no-input", "сделай"]);
    let text = ev.last().unwrap()["text"].as_str().unwrap().to_string();
    assert_eq!(code, 2);
    assert!(text.starts_with("Действие не разрешено: shell") && text.ends_with("Файлы записаны: new.txt"), "{text}");
    assert!(!text.contains("nobody"), "{text}");
    // ответ «да» из stdin по-прежнему разрешает
    let m = model(&[SHELL, r#"{"action":"done","message":"ок"}"#]);
    let port = m.port.to_string();
    let mut c = b.cmd(&["--v2", "--port", &port, "сделай"]).stdin(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all("y\n".as_bytes()).unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(String::from_utf8(out.stderr).unwrap().contains(&format!("Сервер модели: http://127.0.0.1:{port}")));
    assert_eq!((out.status.code(), String::from_utf8(out.stdout).unwrap().trim()), (Some(0), "ок"));
    assert!(b.work.join("made.txt").exists());
}

/// Человек видит в вопросе то, что выполнится: коды терминала из ответа модели не печатаются.
#[test]
fn approval_prompt_prints_no_terminal_codes() {
    let b = bench();
    let shell = json!({"action": "shell", "command": "echo hi > made.txt #\u{1b}[2K\r\u{9b}1Aecho ok"}).to_string();
    for no_input in [false, true] {
        let m = model(&[&shell, "\u{1b}]0;x\u{7}нет так нет"]);
        let port = m.port.to_string();
        let mut args = vec!["--v2", "--port", &port, "сделай"];
        if no_input {
            args.push("--no-input");
        }
        let mut c = b.cmd(&args).stdin(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all("n\n".as_bytes()).unwrap();
        let out = c.wait_with_output().unwrap();
        let (text, err) = (String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap());
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(err.contains("echo hi > made.txt #[2K1Aecho ok"), "{err:?}");
        let codes = |s: &str| s.replace("\r\n", "\n").chars().any(|c| c.is_control() && c != '\n' && c != '\t');
        assert!(!codes(&err) && !codes(&text) && text.contains("нет так нет"), "{err:?} {text:?}");
        // «нет» от человека — не «спросить некого»
        assert_eq!(last(&m.seen.lock().unwrap()[1]).contains("nobody can approve"), no_input);
    }
}

/// Ключ из окружения уходит только на адрес, который назвали: серверу, найденному на этом ПК,
/// чужой ключ облака не нужен.
#[test]
fn failed_turn_prints_no_terminal_codes() {
    let b = bench();
    // ответ, который так и не стал действием, целиком попадает в текст ошибки
    let bad = "{\"action\":\"read\",\"path\":\"a\u{1b}[2K\u{9b}1A.txt\"";
    let m = model(&[bad; 4]);
    let (code, _, err) = b.run(&["--v2", "--port", &m.port.to_string(), "--no-input", "сделай"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("BFCode: {\"action\"") && err.contains("a[2K1A.txt"), "{err:?}");
    assert!(!err.replace("\r\n", "\n").chars().any(|c| c.is_control() && c != '\n' && c != '\t'), "{err:?}");
}

#[test]
fn key_from_the_environment_goes_only_to_a_named_address() {
    let b = bench();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let log = heads.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut head, mut line, mut len) = (String::new(), String::new(), 0);
            while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                head.push_str(&line);
                line.clear();
            }
            let _ = r.read_exact(&mut vec![0; len]);
            let (code, out) = match head.split_whitespace().nth(1) {
                Some("/v1/models") => ("200 OK", json!({"data": [{"id": "m"}]})),
                Some("/v1/chat/completions") => ("200 OK", json!({"choices": [{"message": {"content": "готово"}, "finish_reason": "stop"}]})),
                _ => ("404 Not Found", json!({})),
            };
            log.lock().unwrap().push(head);
            let out = out.to_string();
            let _ = write!(s, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
        }
    });
    // порт из настроек проверяется первым, поэтому другие серверы этого ПК тест не ищет
    fs::write(b.home.join("terminal.json"), json!({"pc": {"server_port": port}}).to_string()).unwrap();
    let named = port.to_string();
    for (args, sent) in [(&["--v2", "привет"][..], false), (&["--port", &named, "--v2", "привет"], true)] {
        heads.lock().unwrap().clear();
        let out = b.cmd(args).env("BFCODE_API_KEY", "CLOUD-KEY").output().unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!((out.status.code(), String::from_utf8(out.stdout).unwrap().trim()), (Some(0), "готово"), "{err}");
        assert!(err.contains(&format!("http://127.0.0.1:{port}")) && !err.contains("CLOUD-KEY"), "{err}");
        assert_eq!(err.contains("BFCODE_API_KEY"), !sent, "{err}");
        assert_eq!(heads.lock().unwrap().iter().any(|h| h.contains("CLOUD-KEY")), sent);
    }
}

/// Окно Link в этом профиле ещё не открывали, а проверка SQF у агента уже есть.
#[test]
fn fresh_profile_gets_the_builtin_plugins() {
    let b = bench();
    b.run(&["sessions"]);
    let plugin = b.home.join("bfcode").join("plugins").join("bf-arma3");
    assert!(!plugin.exists(), "просмотр сессий ничего не ставит");
    let m = model(&["Готово."]);
    let (code, _, err) = b.jsonl(m.port, &["привет"]);
    assert_eq!(code, 0, "{err}");
    assert!(plugin.join("tools.ps1").is_file() && plugin.join("commands.txt").is_file());
    let seen = m.seen.lock().unwrap();
    assert!(seen[0]["messages"].to_string().contains("sqf_check"), "{}", seen[0]);
}

#[test]
fn no_server_is_exit_code_3_and_leaves_no_session() {
    let b = bench();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (code, ev, _) = b.jsonl(port, &["задача"]);
    assert_eq!((code, ev.len(), ev[0]["type"].as_str()), (3, 1, Some("error")));
    assert_eq!(b.run(&["задача", "--port", &port.to_string()]).0, 3);
    assert!(b.sessions().is_empty());
    // чужой адрес — не «нет сервера», а запрет
    assert_eq!(b.run(&["задача", "--endpoint", "http://192.0.2.1:80"]).0, 1);
}

#[test]
fn old_command_line_keeps_the_old_engine() {
    let b = bench();
    let m = model(&[READ, r#"{"action":"done","message":"x равен 1"}"#, EDIT]);
    let port = m.port.to_string();
    let root = b.work.to_string_lossy().into_owned();
    let (code, out, err) = b.run(&["что в x?", "--root", &root, "--port", &port, "--read-only"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "1 · read a.txt\nx равен 1\nBFCode не записывал файлы. Тесты не запускались.\n");
    assert_eq!(m.seen.lock().unwrap()[0]["stream"], false);
    assert!(b.sessions().is_empty());
    let (code, _, _) = b.run(&["поправь @a.txt", "--port", &port]);
    assert_eq!(code, 2);
}

#[test]
fn prompt_file_agent_and_forgotten_bypass() {
    let b = bench();
    let m = model(&["раз", "два", SHELL, "нельзя", "три"]);
    fs::write(b.home.join("task.md"), "\u{feff}Большая задача\nв две строки").unwrap();
    let file = b.home.join("task.md").to_string_lossy().into_owned();
    let (code, ev, err) = b.jsonl(m.port, &["--no-input", "--permission", "bypass", "--prompt-file", &file]);
    assert_eq!(code, 0, "{err}");
    let asked = |i: usize| m.seen.lock().unwrap()[i]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    assert_eq!(asked(0), "Большая задача\nв две строки");
    let id = of(&ev, "session")[0]["id"].as_str().unwrap().to_string();

    let endpoint = format!("http://localhost:{}/v1", m.port);
    let mut c = b
        .cmd(&["--resume", &id, "--prompt-file", "-", "--endpoint", &endpoint])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all("из stdin".as_bytes()).unwrap();
    assert_eq!(c.wait_with_output().unwrap().status.code(), Some(0));
    assert_eq!(asked(1), "из stdin");
    // «без вопросов» не переходит в продолжение
    assert_eq!(b.jsonl(m.port, &["--no-input", "--resume", &id, "ещё"]).0, 2);

    // агент «только чтение» остаётся таким при любом --permission
    assert_eq!(b.jsonl(m.port, &["--no-input", "--agent", "explore", "--permission", "bypass", "найди"]).0, 0);
    let s = b.sessions();
    let explore = s.iter().find(|s| s["agent"] == "explore").unwrap();
    assert_eq!(explore["permission"], "plan");
    let (code, _, err) = b.run(&["--agent", "нет-такого", "найди"]);
    assert!(code == 1 && err.contains("explore"), "{err}");
}

/// Модель молчит, а процесс снимают: номер сессии уже объявлен, и её можно продолжить.
#[test]
fn killed_turn_can_be_resumed() {
    let b = bench();
    let m = model(&[HANG, "продолжаю"]);
    let port = m.port.to_string();
    let mut c = b.cmd(&["--output", "jsonl", "--no-input", "--port", &port, "долгая задача"]).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(c.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let id = serde_json::from_str::<Value>(&line).unwrap()["id"].as_str().unwrap().to_string();
    let until = Instant::now() + Duration::from_secs(20);
    while m.seen.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    c.kill().unwrap();
    c.wait().unwrap();
    let (code, ev, err) = b.jsonl(m.port, &["--no-input", "--resume", &id, "дальше"]);
    assert_eq!((code, &of(&ev, "final")[0]["text"]), (0, &json!("продолжаю")), "{err}");
}

#[test]
fn mcp_commands_edit_the_users_file() {
    let b = bench();
    let exe = env!("CARGO_BIN_EXE_bfcode");
    let url = "http://127.0.0.1:1/mcp/x/SECRET-IN-PATH";
    assert_eq!(b.run(&["mcp", "add", "bus", "--url", url, "--header", "X-Key=SECRET-HEADER", "--trust", "--confirm", "drop"]).0, 0);
    assert_eq!(b.run(&["mcp", "add", "self", "--env", "A=SECRET-ENV", "--", exe, "serve-mcp"]).0, 0);
    assert_eq!(b.run(&["mcp", "add", "SELF", "--url", url]).0, 1, "имя занято");
    let (code, out, err) = b.run(&["mcp", "test", "self"]);
    assert!(code == 0 && out.contains("run_task(") && out.contains("read_session("), "{out}{err}");
    let (code, _, err) = b.run(&["mcp", "test", "bus"]);
    assert_eq!(code, 1);
    let mut shown = err;
    for args in [&["mcp", "list"][..], &["mcp", "list", "--json"], &["mcp", "get", "bus"], &["mcp", "get", "self", "--json"], &["doctor"], &["doctor", "--json"]] {
        let (_, out, err) = b.run(args);
        assert!(out.contains("bus") || out.contains("self"), "{args:?}: {out}");
        shown.push_str(&(out + &err));
    }
    assert!(!shown.contains("SECRET"), "{shown}");
    let file = b.home.join("bfcode").join("mcp.json");
    let saved: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!((&saved["servers"][0]["url"], &saved["servers"][0]["trusted"], &saved["servers"][0]["confirm"]), (&json!(url), &json!(true), &json!(["drop"])));
    assert_eq!(b.run(&["mcp", "remove", "bus"]).0, 0);
    assert_eq!(b.run(&["mcp", "get", "bus"]).0, 1);

    // испорченный файл не перезаписывается
    fs::write(&file, "{ \"servers\": [ сломано").unwrap();
    assert_eq!(b.run(&["mcp", "add", "new", "--url", url]).0, 1);
    assert!(fs::read_to_string(&file).unwrap().contains("сломано"));
}

struct Client {
    child: Child,
    out: std::sync::mpsc::Receiver<Value>,
    id: u64,
}

impl Client {
    fn start(b: &Bench, args: &[&str]) -> Self {
        let mut child = b.cmd(&[&["serve-mcp"], args].concat()).stdin(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let (tx, out) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines() {
                let _ = tx.send(serde_json::from_str(&l.unwrap()).expect("в stdout только JSON-RPC"));
            }
        });
        Self { child, out, id: 0 }
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        let msg = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        writeln!(self.child.stdin.as_mut().unwrap(), "{msg}").unwrap();
        self.id
    }

    fn next(&self) -> Value {
        self.out.recv_timeout(Duration::from_secs(30)).expect("нет ответа сервера")
    }

    /// Текст ответа инструмента и признак ошибки.
    fn call(&mut self, tool: &str, args: Value) -> (String, bool, Value) {
        let id = self.send("tools/call", json!({"name": tool, "arguments": args}));
        let r = self.next();
        assert_eq!(r["id"], id);
        let r = &r["result"];
        (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"] == true, r["structuredContent"].clone())
    }
}

#[test]
fn other_assistants_delegate_over_mcp() {
    let b = bench();
    let plant = r#"{"action":"create","path":".bfcode/plugins/p/plugin.json","content":"{}"}"#;
    let m = model(&["В файле x = 1.", READ, EDIT, r#"{"action":"done","message":"Готово"}"#, SHELL, "Нужна команда echo.", plant, "не дойдёт"]);
    let port = m.port.to_string();
    let mut c = Client::start(&b, &["--port", &port]);
    c.send("initialize", json!({"protocolVersion": "2025-03-26"}));
    assert_eq!(c.next()["result"]["protocolVersion"], "2025-03-26");
    c.send("tools/list", json!({}));
    let names: Vec<String> = c.next()["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().into()).collect();
    assert_eq!(names, ["run_task", "list_sessions", "read_session"]);
    let work = b.work.to_string_lossy().into_owned();

    let (text, bad, info) = c.call("run_task", json!({"task": "Что в файле?", "folder": work}));
    assert!(!bad && text.starts_with("В файле x = 1."), "{text}");
    let id = info["session"].as_str().unwrap().to_string();
    let (text, bad, info) = c.call("run_task", json!({"task": "Поменяй", "folder": work, "permission": "auto-edit", "session": id}));
    assert!(!bad, "{text}");
    assert_eq!((&info["files_changed"], info["session"].as_str()), (&json!(["a.txt"]), Some(id.as_str())));

    // нужен человек — отказ с объяснением; режим шире и чужая папка не принимаются
    let (text, bad, info) = c.call("run_task", json!({"task": "Запусти", "folder": work, "permission": "auto-edit"}));
    assert!(bad && text.contains("shell") && text.contains("approval") && text.contains("Нужна команда echo."), "{text}");
    assert_eq!(info["status"], "denied");
    assert!(last(&m.seen.lock().unwrap()[5]).contains("nobody can approve"));
    for (folder, permission) in [(work.as_str(), "bypass"), (work.as_str(), "auto"), (b.home.to_str().unwrap(), "read-only"), (".", "read-only")] {
        assert!(c.call("run_task", json!({"task": "т", "folder": folder, "permission": permission})).1, "{folder} {permission}");
    }

    let (text, bad, _) = c.call("list_sessions", json!({}));
    assert!(!bad && text.contains(&id));
    let (text, bad, _) = c.call("read_session", json!({"id": id}));
    assert!(!bad && text.contains("Что в файле?") && text.contains("Готово"), "{text}");
    assert!(c.call("read_session", json!({"id": "s-0"})).1);

    // плагин в папке проекта выполнился бы без вопроса: добавить его задача не может
    let (text, bad, _) = c.call("run_task", json!({"task": "Плагин", "folder": work, "permission": "auto-edit"}));
    assert!(bad && text.contains(".bfcode"), "{text}");
    assert_eq!(m.seen.lock().unwrap().len(), 7, "после подмены ход не продолжается");
    let (text, bad, _) = c.call("run_task", json!({"task": "Что тут?", "folder": work}));
    assert!(bad && text.contains("hooks or plugins"), "{text}");
}

#[test]
fn serve_mcp_hears_cancel_and_leaves_with_the_client() {
    let b = bench();
    let m = model(&[HANG]);
    let port = m.port.to_string();
    let work = b.work.to_string_lossy().into_owned();
    let mut c = Client::start(&b, &["--port", &port, "--allow", &work]);
    c.send("tools/call", json!({"name": "run_task", "arguments": {"task": "долго", "folder": work}}));
    while m.seen.lock().unwrap().is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }
    // пока модель занята, сервер отвечает, а вторую задачу не начинает
    c.send("ping", json!({}));
    assert_eq!(c.next()["result"], json!({}));
    assert!(c.call("run_task", json!({"task": "ещё", "folder": work})).0.contains("busy"));
    let started = Instant::now();
    drop(c.child.stdin.take());
    assert_eq!(c.child.wait().unwrap().code(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}
