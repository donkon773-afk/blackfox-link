//! MCP-клиент BFCode: постоянные соединения stdio и Streamable HTTP.
//!
//! Соединение открывается один раз на сервер и живёт, пока им пользуются: `initialize` и
//! запуск процесса (для Python это до секунды) не повторяются на каждый вызов. У каждого
//! запроса есть срок, и «Стоп» прерывает ожидание: зависший сервер не вешает агента.
//!
//! Повторяется только соединение, но не вызов: если сервер пропал после отправки
//! `tools/call`, повтор мог бы выполнить действие дважды, поэтому возвращается ошибка.
//!
//! Имена, описания и ответы инструментов приходят от чужой программы: для модели это
//! данные. «Только чтение» действует лишь для серверов, которым доверяет пользователь.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::util::{clip_chars, configure_no_window, decode_text_bytes, sha256_hex};

const PROTOCOL: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Больше этого ответ сервера не читаем: защита памяти от сломанного сервера.
const MAX_MESSAGE: u64 = 16 * 1024 * 1024;
const MAX_TOOLS: usize = 512;

fn yes() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_timeout() -> u64 {
    60
}

/// Описание сервера в `bfcode/mcp.json`: либо `command` (stdio), либо `url` (HTTP).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Заголовки HTTP; `${env:ИМЯ}` берётся из окружения, чтобы ключ не лежал в файле.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Пользователь доверяет серверу: его инструменты «только чтение» идут без вопроса.
    #[serde(default, skip_serializing_if = "is_false")]
    pub trusted: bool,
    /// Инструменты «только чтение», если сам сервер их не помечает (`readOnlyHint`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only: Vec<String>,
    /// Инструменты, которые модель видит с подписью сразу; остальные — через `mcp_tools`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub featured: Vec<String>,
    /// Инструменты, которые спрашивают человека всегда, даже в режиме «Без вопросов».
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirm: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Сервер описан в папке проекта, а не пользователем: сам не запускается.
    #[serde(skip)]
    pub project: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: String::new(),
            url: String::new(),
            headers: BTreeMap::new(),
            description: String::new(),
            enabled: true,
            trusted: false,
            read_only: Vec::new(),
            featured: Vec::new(),
            confirm: Vec::new(),
            timeout_secs: default_timeout(),
            project: false,
        }
    }
}

impl McpServerConfig {
    pub fn is_http(&self) -> bool {
        !self.url.trim().is_empty()
    }

    /// Из одной строки, как её вводит человек: адрес HTTP либо команда с аргументами.
    pub fn from_line(name: &str, line: &str) -> Self {
        let line = line.trim();
        let mut cfg = Self { name: name.trim().into(), ..Self::default() };
        if line.starts_with("http://") || line.starts_with("https://") {
            cfg.url = line.into();
        } else {
            let mut parts = split_command(line).into_iter();
            cfg.command = parts.next().unwrap_or_default();
            cfg.args = parts.collect();
        }
        cfg
    }

    /// Строка для показа человеку. Путь и запрос URL скрыты: у шины Multi-Harness токен
    /// записан прямо в пути.
    pub fn target(&self) -> String {
        if self.is_http() {
            redact_url(&self.url)
        } else {
            format!("{} {}", self.command, self.args.join(" ")).trim().to_string()
        }
    }

    /// Соединение переиспользуется, пока эти поля не изменились.
    fn fingerprint(&self) -> String {
        let key = json!([self.name, self.command, self.args, self.env, self.cwd, self.url, self.headers]);
        sha256_hex(key.to_string().as_bytes())
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.clamp(1, 1800))
    }
}

/// `http://127.0.0.1:5833/mcp/bfcode/<токен>` → `http://127.0.0.1:5833/…`.
pub fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "(адрес)".into();
    };
    let cut = rest.find(['/', '?', '#']);
    let host = &rest[..cut.unwrap_or(rest.len())];
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    format!("{scheme}://{host}{}", if cut.is_some() { "/…" } else { "" })
}

/// Разбирает строку «программа аргументы» с кавычками (форма «Добавить сервер»).
/// Обратная косая черта — обычный символ: в Windows это разделитель пути.
pub fn split_command(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub server: String,
    pub name: String,
    pub description: String,
    /// JSON Schema аргументов (`inputSchema`).
    #[serde(default)]
    pub schema: Value,
    #[serde(default)]
    pub read_only: bool,
}

impl McpToolInfo {
    fn required(&self) -> Vec<&str> {
        self.schema["required"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    /// Короткая подпись для промпта: `lookup_class(name, kind?)`.
    pub fn signature(&self) -> String {
        let required = self.required();
        let params: Vec<String> = self.schema["properties"]
            .as_object()
            .map(|p| {
                let (must, opt): (Vec<&String>, Vec<&String>) =
                    p.keys().partition(|k| required.contains(&k.as_str()));
                must.into_iter()
                    .cloned()
                    .chain(opt.into_iter().map(|k| format!("{k}?")))
                    .collect()
            })
            .unwrap_or_default();
        format!("{}({})", self.name, params.join(", "))
    }

    /// Подробное описание с типами параметров — ответ действия `mcp_tools`.
    pub fn details(&self) -> String {
        let required = self.required();
        let mut out = format!(
            "{}/{}{} — {}",
            self.server,
            self.name,
            if self.read_only { " [только чтение]" } else { "" },
            clip_chars(self.description.trim(), 600)
        );
        if let Some(props) = self.schema["properties"].as_object() {
            for (k, p) in props {
                let ty = match &p["type"] {
                    Value::String(s) => s.clone(),
                    Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("|"),
                    _ => "any".into(),
                };
                out.push_str(&format!(
                    "\n  {k}: {ty}{}",
                    if required.contains(&k.as_str()) { ", обязательный" } else { "" }
                ));
                if let Some(e) = p["enum"].as_array() {
                    let vals: Vec<String> = e.iter().take(20).map(plain).collect();
                    out.push_str(&format!(" [{}]", vals.join(" | ")));
                }
                if let Some(d) = p["description"].as_str().filter(|d| !d.trim().is_empty()) {
                    out.push_str(&format!(" — {}", clip_chars(d.trim(), 200)));
                }
            }
        }
        out
    }

    /// Проверяет аргументы до вызова и приводит простые типы: локальные модели часто шлют
    /// число строкой. Ошибка написана так, чтобы модель сразу исправила вызов.
    pub fn check_args(&self, args: Value) -> Result<Value, String> {
        let mut map = match args {
            Value::Object(m) => m,
            Value::Null => Map::new(),
            Value::String(s) if s.trim().is_empty() => Map::new(),
            // некоторые модели присылают arguments JSON-строкой
            Value::String(s) => match serde_json::from_str::<Value>(&s) {
                Ok(Value::Object(m)) => m,
                _ => return Err(format!("args — объект JSON. Подпись: {}", self.signature())),
            },
            _ => return Err(format!("args — объект JSON. Подпись: {}", self.signature())),
        };
        let Some(props) = self.schema["properties"].as_object() else {
            return Ok(Value::Object(map));
        };
        let required = self.required();
        // необязательный параметр со значением null равносилен отсутствующему
        map.retain(|k, v| !v.is_null() || required.contains(&k.as_str()));
        if self.schema["additionalProperties"] == Value::Bool(false) {
            let unknown: Vec<&str> = map.keys().filter(|k| !props.contains_key(*k)).map(String::as_str).collect();
            if !unknown.is_empty() {
                return Err(format!("Нет параметров: {}. Подпись: {}", unknown.join(", "), self.signature()));
            }
        }
        let missing: Vec<&str> = required.iter().copied().filter(|r| !map.contains_key(*r)).collect();
        if !missing.is_empty() {
            return Err(format!("Не хватает параметров: {}. Подпись: {}", missing.join(", "), self.signature()));
        }
        for (k, v) in map.iter_mut() {
            if let Some(ty) = props.get(k).and_then(|p| p["type"].as_str()) {
                coerce(v, ty);
            }
        }
        Ok(Value::Object(map))
    }
}

fn plain(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn coerce(v: &mut Value, ty: &str) {
    let new = match (ty, &*v) {
        ("integer", Value::String(s)) => s.trim().parse::<i64>().ok().map(Value::from),
        ("integer", Value::Number(n)) => n
            .as_f64()
            .filter(|f| !n.is_i64() && !n.is_u64() && f.fract() == 0.0 && f.abs() < 9e15)
            .map(|f| Value::from(f as i64)),
        ("number", Value::String(s)) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()).map(Value::from),
        ("boolean", Value::String(s)) => match s.trim().to_lowercase().as_str() {
            "true" | "да" | "yes" | "1" => Some(Value::Bool(true)),
            "false" | "нет" | "no" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        ("string", Value::Number(_) | Value::Bool(_)) => Some(Value::String(v.to_string())),
        ("array", Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(a)) => Some(Value::Array(a)),
            _ => Some(json!([s])),
        },
        ("object", Value::String(s)) => serde_json::from_str::<Value>(s).ok().filter(Value::is_object),
        _ => None,
    };
    if let Some(n) = new {
        *v = n;
    }
}

// ------------------------------------------------------------ соединение

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Reply = Result<Value, String>;
type Pending = Arc<Mutex<HashMap<u64, Sender<Reply>>>>;

struct StdioConn {
    child: Mutex<Child>,
    /// `None` — канал закрыт: для сервера это сигнал завершиться.
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Pending,
    alive: Arc<AtomicBool>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

struct HttpConn {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    session: Mutex<Option<String>>,
    /// Сервер забыл сессию (перезапуск): следующий вызов подключится заново.
    expired: AtomicBool,
}

enum Link {
    Stdio(StdioConn),
    Http(Arc<HttpConn>),
}

struct Conn {
    name: String,
    link: Link,
    seq: AtomicU64,
    tools: Mutex<Option<Vec<McpToolInfo>>>,
    instructions: Mutex<String>,
}

impl Drop for StdioConn {
    fn drop(&mut self) {
        // Закрытый stdin — штатный сигнал конца для MCP stdio. Кто не вышел сам, того снимаем,
        // но только сам сервер, без потомков: он мог запустить игру или другую программу.
        self.alive.store(false, Ordering::Release);
        lock(&self.stdin).take();
        let mut child = lock(&self.child);
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Одна строка потока, не длиннее [`MAX_MESSAGE`]. `None` — конец потока или перебор.
fn read_line_capped<R: BufRead>(r: &mut R) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    match r.by_ref().take(MAX_MESSAGE).read_until(b'\n', &mut buf) {
        Ok(0) | Err(_) => None,
        Ok(n) if n as u64 == MAX_MESSAGE && buf.last() != Some(&b'\n') => None,
        Ok(_) => Some(buf),
    }
}

/// Раскладывает входящее сообщение: ответ — ждущему запросу, запрос сервера — вежливый отказ.
fn dispatch(v: Value, pending: &Pending, answer: &mut dyn FnMut(Value)) {
    if let Value::Array(items) = v {
        for item in items {
            dispatch(item, pending, answer);
        }
        return;
    }
    if let Some(method) = v["method"].as_str() {
        if !v["id"].is_null() {
            answer(if method == "ping" {
                json!({"jsonrpc": "2.0", "id": v["id"], "result": {}})
            } else {
                json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "not supported by BFCode"}})
            });
        }
        return;
    }
    let id = v["id"].as_u64().or_else(|| v["id"].as_str().and_then(|s| s.parse().ok()));
    if let Some(tx) = id.and_then(|id| lock(pending).remove(&id)) {
        let _ = tx.send(unwrap_reply(&v));
    }
}

fn unwrap_reply(v: &Value) -> Reply {
    match v.get("error").filter(|e| !e.is_null()) {
        Some(e) => {
            let msg = e["message"].as_str().map_or_else(|| e.to_string(), str::to_string);
            Err(format!("MCP: {}", clip_chars(&msg, 800)))
        }
        None => Ok(v["result"].clone()),
    }
}

impl StdioConn {
    fn open(cfg: &McpServerConfig) -> Result<Self, String> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Python под Windows иначе пишет в канал в cp1251 и рвёт JSON с кириллицей
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONUTF8", "1");
        for (k, v) in &cfg.env {
            cmd.env(k, expand_env(v));
        }
        if !cfg.cwd.trim().is_empty() {
            cmd.current_dir(cfg.cwd.trim());
        }
        configure_no_window(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("не удалось запустить {}: {e}", cfg.command))?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            return Err("каналы процесса недоступны".into());
        };
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let pending: Pending = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let tail = Arc::new(Mutex::new(Vec::new()));

        let (p, a, w) = (pending.clone(), alive.clone(), Arc::downgrade(&stdin));
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(line) = read_line_capped(&mut reader) {
                // посторонний вывод (баннеры, print) пропускаем
                let Ok(v) = serde_json::from_slice::<Value>(line.trim_ascii()) else { continue };
                dispatch(v, &p, &mut |reply| {
                    if let Some(w) = w.upgrade() {
                        if let Some(w) = lock(&w).as_mut() {
                            let _ = writeln!(w, "{reply}");
                        }
                    }
                });
            }
            a.store(false, Ordering::Release);
            // отправители уничтожаются — ждущие запросы сразу узнают, что сервер закрылся
            lock(&p).clear();
        });
        let t = tail.clone();
        std::thread::spawn(move || {
            // stderr надо вычитывать: заполненный канал остановит сервер
            let mut r = stderr;
            let mut buf = [0u8; 4096];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut t = lock(&t);
                t.extend_from_slice(&buf[..n]);
                let extra = t.len().saturating_sub(4096);
                t.drain(..extra);
            }
        });
        Ok(Self { child: Mutex::new(child), stdin, pending, alive, stderr: tail })
    }

    fn write(&self, msg: &Value) -> Result<(), String> {
        let sent = match lock(&self.stdin).as_mut() {
            Some(w) => writeln!(w, "{msg}").and_then(|()| w.flush()).map_err(|e| e.to_string()),
            None => Err("канал закрыт".into()),
        };
        sent.map_err(|e| self.explain(&format!("сервер не принимает запросы ({e})")))
    }

    /// Ошибка с последними строками stderr: по ним видно, почему сервер упал.
    fn explain(&self, what: &str) -> String {
        std::thread::sleep(Duration::from_millis(60)); // дать дочитать stderr
        let text = decode_text_bytes(&lock(&self.stderr));
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = lines[lines.len().saturating_sub(4)..].join("\n");
        if tail.is_empty() {
            what.to_string()
        } else {
            format!("{what}\n{}", clip_chars(&tail, 800))
        }
    }

    fn request(&self, id: u64, msg: &Value, timeout: Duration, stop: Option<&AtomicBool>) -> Reply {
        let (tx, rx) = channel();
        lock(&self.pending).insert(id, tx);
        if !self.alive.load(Ordering::Acquire) {
            lock(&self.pending).remove(&id);
            return Err(self.explain("сервер закрыл соединение"));
        }
        if let Err(e) = self.write(msg) {
            lock(&self.pending).remove(&id);
            return Err(e);
        }
        let started = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Disconnected) => return Err(self.explain("сервер закрыл соединение")),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let stopped = stop.is_some_and(|s| s.load(Ordering::Relaxed));
            if stopped || started.elapsed() > timeout {
                lock(&self.pending).remove(&id);
                let _ = self.write(&json!({
                    "jsonrpc": "2.0", "method": "notifications/cancelled",
                    "params": {"requestId": id, "reason": if stopped { "user" } else { "timeout" }}
                }));
                return Err(if stopped {
                    "остановлено пользователем".into()
                } else {
                    format!("нет ответа за {} с (действие на сервере могло продолжиться)", timeout.as_secs())
                });
            }
        }
    }
}

impl HttpConn {
    fn open(cfg: &McpServerConfig) -> Result<Self, String> {
        let url = cfg.url.trim().to_string();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("адрес должен начинаться с http:// или https://".into());
        }
        let headers = cfg
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), expand_env(v)))
            .filter(|(_, v)| !v.trim().is_empty() && v.trim() != "Bearer")
            .collect();
        let mut agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            // адрес с токеном не должен уйти на другой узел через перенаправление
            .max_redirects(0);
        if crate::tools::is_local_url(&url) {
            agent = agent.proxy(None);
        }
        Ok(Self { agent: agent.build().into(), url, headers, session: Mutex::new(None), expired: AtomicBool::new(false) })
    }

    /// То же, что [`Self::post`], но с остановкой: ureq держит поток до ответа, поэтому сообщение
    /// уходит в своём потоке, а этот следит за «Стоп». `None` — остановлено.
    fn post_until(self: &Arc<Self>, msg: Value, id: Option<u64>, timeout: Duration, stop: Option<&AtomicBool>) -> Option<Reply> {
        let (tx, rx) = channel();
        let link = self.clone();
        std::thread::spawn(move || tx.send(link.post(&msg, id, timeout)).map_err(drop));
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) => return Some(reply),
                Err(RecvTimeoutError::Disconnected) => return Some(Err("сервер закрыл соединение".into())),
                Err(RecvTimeoutError::Timeout) if stop.is_some_and(|s| s.load(Ordering::Relaxed)) => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Отправляет сообщение; для запроса (`id`) возвращает ответ, для уведомления — `Null`.
    fn post(&self, msg: &Value, id: Option<u64>, timeout: Duration) -> Reply {
        let mut rq = self
            .agent
            .post(&self.url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL);
        for (k, v) in &self.headers {
            rq = rq.header(k.as_str(), v.as_str());
        }
        if let Some(s) = lock(&self.session).as_deref() {
            rq = rq.header("Mcp-Session-Id", s);
        }
        // в тексте ошибки ureq бывает полный адрес, а в нём токен
        let mut resp = rq
            .send(msg.to_string())
            .map_err(|e| e.to_string().replace(&self.url, &redact_url(&self.url)))?;
        let status = resp.status().as_u16();
        let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        let sse = header("content-type").is_some_and(|c| c.starts_with("text/event-stream"));
        if let Some(s) = header("mcp-session-id") {
            *lock(&self.session) = Some(s);
        }
        let Some(id) = id else {
            return if status < 400 { Ok(Value::Null) } else { Err(format!("HTTP {status}")) };
        };
        if status >= 400 {
            if status == 404 && lock(&self.session).is_some() {
                self.expired.store(true, Ordering::Release);
            }
            let body = resp.body_mut().with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
            return Err(match status {
                401 | 403 => format!("HTTP {status}: сервер не принял ключ или токен"),
                404 => "HTTP 404: по этому адресу нет MCP (или сессия истекла)".into(),
                _ => format!("HTTP {status}: {}", clip_chars(body.trim(), 300)),
            });
        }
        let mut reader = BufReader::new(resp.body_mut().as_reader().take(MAX_MESSAGE));
        if !sse {
            let mut raw = Vec::new();
            reader.read_to_end(&mut raw).map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_slice(&raw).map_err(|e| format!("ответ не JSON ({e})"))?;
            return pick_reply(v, id).unwrap_or_else(|| Err("в ответе нет результата запроса".into()));
        }
        // SSE: событие — строки data:, конец события — пустая строка
        let mut data = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
            let l = line.trim_end_matches(['\r', '\n']);
            if n == 0 || l.is_empty() {
                if let Some(r) = serde_json::from_str::<Value>(&data).ok().and_then(|v| pick_reply(v, id)) {
                    return r;
                }
                data.clear();
                if n == 0 {
                    return Err("сервер закрыл поток без ответа".into());
                }
            } else if let Some(d) = l.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(d.strip_prefix(' ').unwrap_or(d));
            }
        }
    }
}

/// Находит в сообщении (или пакете) ответ на запрос `id`.
fn pick_reply(v: Value, id: u64) -> Option<Reply> {
    match v {
        Value::Array(items) => items.into_iter().find_map(|i| pick_reply(i, id)),
        v if v.get("method").is_none() && v["id"].as_u64() == Some(id) => Some(unwrap_reply(&v)),
        _ => None,
    }
}

impl Conn {
    fn open(cfg: &McpServerConfig, stop: Option<&AtomicBool>) -> Result<Self, String> {
        let link = if cfg.is_http() {
            Link::Http(Arc::new(HttpConn::open(cfg)?))
        } else if cfg.command.trim().is_empty() {
            return Err("не указаны ни команда, ни адрес".into());
        } else {
            Link::Stdio(StdioConn::open(cfg)?)
        };
        let conn = Self {
            name: cfg.name.clone(),
            link,
            seq: AtomicU64::new(1),
            tools: Mutex::new(None),
            instructions: Mutex::new(String::new()),
        };
        let hello = conn.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "bfcode", "version": env!("CARGO_PKG_VERSION")}
            }),
            CONNECT_TIMEOUT,
            stop,
        )?;
        *lock(&conn.instructions) = hello["instructions"].as_str().unwrap_or("").to_string();
        conn.notify("notifications/initialized", stop)?;
        Ok(conn)
    }

    fn alive(&self) -> bool {
        match &self.link {
            Link::Stdio(s) => s.alive.load(Ordering::Acquire),
            Link::Http(h) => !h.expired.load(Ordering::Acquire),
        }
    }

    fn notify(&self, method: &str, stop: Option<&AtomicBool>) -> Result<(), String> {
        let msg = json!({"jsonrpc": "2.0", "method": method});
        match &self.link {
            Link::Stdio(s) => s.write(&msg),
            Link::Http(h) => match h.post_until(msg, None, Duration::from_secs(10), stop) {
                Some(reply) => reply.map(|_| ()),
                None => Err("остановлено пользователем".into()),
            },
        }
    }

    fn request(&self, method: &str, params: Value, timeout: Duration, stop: Option<&AtomicBool>) -> Reply {
        let id = self.seq.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        match &self.link {
            Link::Stdio(s) => s.request(id, &msg, timeout, stop),
            Link::Http(h) => {
                if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                    return Err("остановлено пользователем".into());
                }
                if let Some(reply) = h.post_until(msg, Some(id), timeout, stop) {
                    return reply;
                }
                let link = h.clone();
                let cancel = json!({
                    "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": "user"}
                });
                std::thread::spawn(move || link.post(&cancel, None, Duration::from_secs(10)).map_err(drop));
                Err("остановлено пользователем (действие на сервере могло продолжиться)".into())
            }
        }
    }

    fn list(&self, cfg: &McpServerConfig, stop: Option<&AtomicBool>) -> Result<Vec<McpToolInfo>, String> {
        if let Some(t) = lock(&self.tools).as_ref() {
            return Ok(t.clone());
        }
        let mut out: Vec<McpToolInfo> = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..32 {
            let params = if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) };
            let page = self.request("tools/list", params, CONNECT_TIMEOUT, stop)?;
            for t in page["tools"].as_array().into_iter().flatten() {
                let Some(name) = t["name"].as_str() else { continue };
                let hint = &t["annotations"];
                out.push(McpToolInfo {
                    server: self.name.clone(),
                    name: name.to_string(),
                    description: t["description"].as_str().unwrap_or("").to_string(),
                    schema: t["inputSchema"].clone(),
                    read_only: hint["readOnlyHint"] == Value::Bool(true) || cfg.read_only.iter().any(|r| r == name),
                });
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() || out.len() >= MAX_TOOLS {
                break;
            }
        }
        out.truncate(MAX_TOOLS);
        *lock(&self.tools) = Some(out.clone());
        Ok(out)
    }
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${env:") {
        let Some(end) = rest[i..].find('}') else { break };
        out.push_str(&rest[..i]);
        out.push_str(&std::env::var(&rest[i + 6..i + end]).unwrap_or_default());
        rest = &rest[i + end + 1..];
    }
    out + rest
}

// ------------------------------------------------------------ пул

type Slot = Arc<Mutex<Option<Arc<Conn>>>>;

/// Соединения всего приложения. Замок пула держится мгновение; подключение идёт под
/// замком своей ячейки, чтобы медленный сервер не задерживал остальные.
fn pool() -> &'static Mutex<HashMap<String, Slot>> {
    static POOL: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();
    POOL.get_or_init(Mutex::default)
}

fn connect(cfg: &McpServerConfig, stop: Option<&AtomicBool>) -> Result<Arc<Conn>, String> {
    let slot = lock(pool()).entry(cfg.fingerprint()).or_default().clone();
    let mut slot = lock(&slot);
    if let Some(c) = slot.as_ref().filter(|c| c.alive()) {
        return Ok(c.clone());
    }
    *slot = None;
    let conn = Arc::new(Conn::open(cfg, stop).map_err(|e| format!("MCP {}: {e}", cfg.name))?);
    *slot = Some(conn.clone());
    Ok(conn)
}

/// Закрывает соединение (кнопка «Переподключить», выключение сервера).
pub fn disconnect(cfg: &McpServerConfig) {
    let slot = lock(pool()).remove(&cfg.fingerprint());
    if let Some(s) = slot {
        lock(&s).take();
    }
}

/// Закрывает все соединения: вызывается при выходе из программы.
pub fn shutdown() {
    let all: Vec<Slot> = lock(pool()).drain().map(|(_, s)| s).collect();
    for s in all {
        // ячейка занята, пока идёт подключение: ждать его при выходе нельзя, а без
        // соединения завершать нечего
        if let Ok(mut conn) = s.try_lock() {
            conn.take();
        }
    }
}

/// Инструменты сервера (список запоминается до переподключения).
pub fn list_tools(cfg: &McpServerConfig, stop: Option<&AtomicBool>) -> Result<Vec<McpToolInfo>, String> {
    connect(cfg, stop)?
        .list(cfg, stop)
        .map_err(|e| format!("MCP {}: {e}", cfg.name))
}

/// Пояснение сервера о себе (`instructions` из `initialize`).
pub fn instructions(cfg: &McpServerConfig) -> String {
    connect(cfg, None).map(|c| lock(&c.instructions).clone()).unwrap_or_default()
}

/// Вызывает инструмент. Аргументы сверяются со схемой до отправки.
pub fn call_tool(cfg: &McpServerConfig, tool: &str, args: Value, stop: Option<&AtomicBool>) -> Result<String, String> {
    let conn = connect(cfg, stop)?;
    let tools = conn.list(cfg, stop).map_err(|e| format!("MCP {}: {e}", cfg.name))?;
    let info = find_tool(&tools, tool)?;
    let args = info.check_args(args)?;
    let res = conn
        .request("tools/call", json!({"name": info.name, "arguments": args}), cfg.timeout(), stop)
        .map_err(|e| format!("MCP {}/{}: {e}", cfg.name, info.name))?;
    let text = render_result(&res);
    if res["isError"] == Value::Bool(true) {
        Err(text)
    } else {
        Ok(text)
    }
}

/// Можно ли вызвать инструмент без вопроса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Доверенный сервер, инструмент только читает.
    Read,
    /// Как любое действие: решает режим разрешений.
    Ask,
    /// Вопрос обязателен в любом режиме.
    Confirm,
}

/// Серверы одного хода вместе с их инструментами.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub servers: Vec<(McpServerConfig, Vec<McpToolInfo>)>,
}

/// Дольше ждать сервер в начале хода незачем: без него ход всё равно полезен.
const START_TIMEOUT_SECS: u64 = 20;

impl Catalog {
    /// Подключает серверы параллельно. Сервер из папки проекта не запускается: иначе
    /// чужой репозиторий выполнил бы свою команду, как только его открыли.
    pub fn open(servers: Vec<McpServerConfig>, stop: Option<&AtomicBool>, note: &mut dyn FnMut(String)) -> Self {
        let found: Vec<Result<Vec<McpToolInfo>, String>> = std::thread::scope(|s| {
            let jobs: Vec<_> = servers
                .iter()
                .map(|cfg| {
                    s.spawn(move || {
                        if cfg.project {
                            return Ok(Vec::new());
                        }
                        let quick = McpServerConfig { timeout_secs: cfg.timeout_secs.min(START_TIMEOUT_SECS), ..cfg.clone() };
                        list_tools(&quick, stop)
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("сбой подключения".into()))).collect()
        });
        let mut out = Vec::new();
        for (cfg, res) in servers.into_iter().zip(found) {
            match res {
                Ok(tools) => out.push((cfg, tools)),
                Err(e) => {
                    note(e);
                    out.push((cfg, Vec::new()));
                }
            }
        }
        Self { servers: out }
    }

    pub fn server(&self, name: &str) -> Result<&(McpServerConfig, Vec<McpToolInfo>), String> {
        let n = name.trim();
        self.servers.iter().find(|(c, _)| c.name.eq_ignore_ascii_case(n)).ok_or_else(|| {
            let names: Vec<&str> = self.servers.iter().map(|(c, _)| c.name.as_str()).collect();
            if names.is_empty() {
                "MCP-серверы не подключены или выключены".into()
            } else {
                format!("Нет MCP-сервера «{n}». Есть: {}", names.join(", "))
            }
        })
    }

    pub fn access(&self, server: &str, tool: &str) -> Access {
        let Ok((cfg, tools)) = self.server(server) else {
            return Access::Ask;
        };
        let t = tool.trim();
        if cfg.confirm.iter().any(|c| c.eq_ignore_ascii_case(t)) {
            return Access::Confirm;
        }
        let read = cfg.trusted && !cfg.project && tools.iter().any(|x| x.read_only && x.name.eq_ignore_ascii_case(t));
        if read {
            Access::Read
        } else {
            Access::Ask
        }
    }

    /// Маленькие модели пишут имя инструмента вместо действия:
    /// `{"action":"lookup_class","name":"…"}`. Однозначное имя превращается в `mcp_call`.
    pub fn resolve(&self, action: &str, req: &Value) -> Option<Value> {
        let (prefix, name) = match action.split_once(['/', '.', ':']) {
            Some((a, b)) => (Some(a), b.trim_start_matches(':')),
            None => (None, action),
        };
        let mut hits = self
            .servers
            .iter()
            .filter(|(c, _)| prefix.is_none_or(|p| c.name.eq_ignore_ascii_case(p)))
            .flat_map(|(c, tools)| tools.iter().map(move |t| (c, t)))
            // имя действия приходит уже нормализованным: дефисы заменены на `_`
            .filter(|(_, t)| t.name.replace('-', "_").eq_ignore_ascii_case(&name.replace('-', "_")));
        let (cfg, tool) = hits.next()?;
        if hits.next().is_some() {
            return None;
        }
        let args = match ["args", "arguments"].iter().find_map(|k| req.get(*k)) {
            Some(a) => a.clone(),
            None => {
                let mut m = req.as_object().cloned().unwrap_or_default();
                m.remove("action");
                Value::Object(m)
            }
        };
        Some(json!({"action": "mcp_call", "server": cfg.name, "tool": tool.name, "args": args}))
    }

    /// MCP-сервер, вызванный как коннектор: `{"action":"connector","name":"сервер","endpoint":"инструмент"}`.
    pub fn from_connector(&self, req: &Value) -> Option<Value> {
        let (cfg, _) = self.server(req["name"].as_str()?).ok()?;
        let args = req.get("args").filter(|a| a.is_object()).cloned().unwrap_or_else(|| json!({}));
        Some(json!({"action": "mcp_call", "server": cfg.name, "tool": req["endpoint"].as_str()?, "args": args}))
    }

    /// Ответ действия `mcp_tools`: подробности найденных инструментов или краткий список.
    pub fn describe(&self, server: Option<&str>, query: &str) -> Result<String, String> {
        let chosen: Vec<&(McpServerConfig, Vec<McpToolInfo>)> = match server.map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => vec![self.server(n)?],
            None => self.servers.iter().collect(),
        };
        if chosen.is_empty() {
            return Err("MCP-серверы не подключены или выключены".into());
        }
        let mut out = String::new();
        for (cfg, tools) in chosen {
            let hits = search(tools, query);
            if query.trim().is_empty() {
                out.push_str(&format!("{} — инструментов: {}\n", cfg.name, tools.len()));
                for t in hits {
                    let first = t.description.lines().next().unwrap_or("");
                    out.push_str(&format!("  {} — {}\n", t.signature(), clip_chars(first, 70)));
                }
            } else {
                for t in hits.into_iter().take(6) {
                    out.push_str(&t.details());
                    out.push('\n');
                }
            }
        }
        Ok(if out.trim().is_empty() { format!("По запросу «{query}» ничего нет") } else { out })
    }
}

/// Точное имя, затем имя без учёта регистра, иначе — ошибка с похожими именами.
pub fn find_tool<'a>(tools: &'a [McpToolInfo], name: &str) -> Result<&'a McpToolInfo, String> {
    let n = name.trim();
    if let Some(t) = tools
        .iter()
        .find(|t| t.name == n)
        .or_else(|| tools.iter().find(|t| t.name.eq_ignore_ascii_case(n)))
    {
        return Ok(t);
    }
    let near: Vec<&str> = search(tools, n).into_iter().take(5).map(|t| t.name.as_str()).collect();
    Err(if near.is_empty() {
        format!("Нет инструмента {n}. Список: {{\"action\":\"mcp_tools\"}}")
    } else {
        format!("Нет инструмента {n}. Похожие: {}", near.join(", "))
    })
}

/// Поиск по словам в имени и описании; совпадение в имени весомее.
pub fn search<'a>(tools: &'a [McpToolInfo], query: &str) -> Vec<&'a McpToolInfo> {
    let words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 1)
        .map(str::to_string)
        .collect();
    if words.is_empty() {
        return tools.iter().collect();
    }
    let mut hits: Vec<(usize, &McpToolInfo)> = tools
        .iter()
        .filter_map(|t| {
            let (name, desc) = (t.name.to_lowercase(), t.description.to_lowercase());
            let score: usize = words
                .iter()
                .map(|w| 3 * usize::from(name.contains(w.as_str())) + usize::from(desc.contains(w.as_str())))
                .sum();
            (score > 0).then_some((score, t))
        })
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.into_iter().map(|(_, t)| t).collect()
}

/// Текст результата: части `text` подряд; остальное — пометкой, без base64 в контексте.
pub fn render_result(res: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for c in res["content"].as_array().into_iter().flatten() {
        match c["type"].as_str().unwrap_or("") {
            "text" => parts.push(c["text"].as_str().unwrap_or("").to_string()),
            "resource" => {
                let r = &c["resource"];
                parts.push(match r["text"].as_str() {
                    Some(t) => t.to_string(),
                    None => format!("[ресурс {}]", plain(&r["uri"])),
                });
            }
            "resource_link" => parts.push(format!("[ссылка {}]", plain(&c["uri"]))),
            other => parts.push(format!("[{other}: {}]", c["mimeType"].as_str().unwrap_or("данные"))),
        }
    }
    if parts.iter().all(|p| p.trim().is_empty()) {
        return match &res["structuredContent"] {
            Value::Null => "(пустой ответ)".into(),
            v => v.to_string(),
        };
    }
    parts.join("\n")
}

/// Раздел системного промпта. Подписи получают «избранные» инструменты сервера (или все,
/// если влезают в `budget` символов), остальные названы числом: их ищет `mcp_tools`.
pub fn prompt_section(servers: &[(McpServerConfig, Vec<McpToolInfo>)], budget: usize) -> String {
    if servers.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "[MCP] call: {\"action\":\"mcp_call\",\"server\":\"…\",\"tool\":\"…\",\"args\":{…}} | find and read parameters: {\"action\":\"mcp_tools\",\"server\":\"…\",\"query\":\"words\"}\n",
    );
    let share = budget / servers.len();
    for (cfg, tools) in servers {
        out.push_str(&format!("- {}", cfg.name));
        if !cfg.description.is_empty() {
            out.push_str(&format!(" — {}", clip_chars(&cfg.description, 100)));
        }
        if cfg.project {
            out.push_str(" (из папки проекта: подключится после разрешения)");
        }
        out.push('\n');
        // порядок избранного задаёт конфигурация: важное первым
        let mut order: Vec<&McpToolInfo> = cfg.featured.iter().filter_map(|f| tools.iter().find(|t| t.name == *f)).collect();
        if cfg.featured.is_empty() {
            order = tools.iter().collect();
        }
        let (mut used, mut listed) = (0usize, Vec::new());
        for t in order {
            let first = t.description.lines().next().unwrap_or("");
            let line = format!("  {} — {}\n", t.signature(), clip_chars(first, 80));
            let n = line.chars().count();
            if used + n > share {
                break;
            }
            used += n;
            listed.push(t.name.as_str());
            out.push_str(&line);
        }
        // Имя стоит пары токенов, а инструмент, о котором модель не знает, она не поищет.
        let mut names = String::new();
        let mut left = 0;
        for t in tools.iter().filter(|t| !listed.contains(&t.name.as_str())) {
            if left > 0 || names.chars().count() + t.name.chars().count() + 2 > share / 3 {
                left += 1;
                continue;
            }
            if !names.is_empty() {
                names.push_str(", ");
            }
            names.push_str(&t.name);
        }
        match (names.is_empty(), left) {
            (true, 0) => {}
            (true, _) => out.push_str(&format!("  … ещё {left} (mcp_tools)\n")),
            (false, 0) => out.push_str(&format!("  Ещё (параметры — mcp_tools): {names}\n")),
            (false, _) => out.push_str(&format!("  Ещё (параметры — mcp_tools): {names} и ещё {left}\n")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, desc: &str, schema: Value) -> McpToolInfo {
        McpToolInfo { server: "s".into(), name: name.into(), description: desc.into(), schema, read_only: false }
    }

    fn lookup() -> McpToolInfo {
        tool(
            "lookup_class",
            "Найти класс",
            json!({"type": "object", "properties": {"limit": {"type": "integer"}, "name": {"type": "string"}, "exact": {"type": "boolean"}},
                   "required": ["name"], "additionalProperties": false}),
        )
    }

    #[test]
    fn urls_never_show_tokens() {
        assert_eq!(redact_url("http://127.0.0.1:5833/mcp/bfcode/SECRET"), "http://127.0.0.1:5833/…");
        assert_eq!(redact_url("https://user:pw@host/x?token=1"), "https://host/…");
        assert_eq!(redact_url("https://host?token=1"), "https://host/…");
        let cfg = McpServerConfig { url: "http://h/mcp/SECRET".into(), ..Default::default() };
        assert!(!cfg.target().contains("SECRET"));
    }

    #[test]
    fn command_line_keeps_windows_paths() {
        assert_eq!(
            split_command(r#"python "C:\Мои файлы\run_server.py" --port 1"#),
            ["python", r"C:\Мои файлы\run_server.py", "--port", "1"]
        );
        assert_eq!(split_command(r#"x "" y"#), ["x", "", "y"]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn signature_puts_required_first() {
        let s = lookup().signature();
        assert!(s.starts_with("lookup_class(name, "), "{s}");
        assert!(s.contains("limit?") && s.contains("exact?"), "{s}");
    }

    #[test]
    fn arguments_are_checked_and_coerced() {
        let t = lookup();
        let ok = t.check_args(json!({"name": "B_Soldier_F", "limit": "5", "exact": "true"})).unwrap();
        assert_eq!(ok, json!({"name": "B_Soldier_F", "limit": 5, "exact": true}));
        assert_eq!(t.check_args(json!({"name": 7, "limit": null})).unwrap(), json!({"name": "7"}));
        assert_eq!(t.check_args(json!("{\"name\":\"x\"}")).unwrap(), json!({"name": "x"}));
        let e = t.check_args(json!({"limit": 1})).unwrap_err();
        assert!(e.contains("name") && e.contains("lookup_class("), "{e}");
        assert!(t.check_args(json!({"name": "x", "bogus": 1})).unwrap_err().contains("bogus"));
        assert!(t.check_args(json!([1])).is_err());
    }

    #[test]
    fn unknown_tool_suggests_similar() {
        let tools = [lookup(), tool("read_rpt", "Журнал игры", Value::Null)];
        assert_eq!(find_tool(&tools, "READ_RPT").unwrap().name, "read_rpt");
        assert!(find_tool(&tools, "find_class").unwrap_err().contains("lookup_class"));
        assert_eq!(search(&tools, "журнал")[0].name, "read_rpt");
    }

    #[test]
    fn results_are_plain_text() {
        let r = json!({"content": [{"type": "text", "text": "a"}, {"type": "image", "mimeType": "image/png", "data": "AAAA"}]});
        assert_eq!(render_result(&r), "a\n[image: image/png]");
        assert_eq!(render_result(&json!({"content": [], "structuredContent": {"x": 1}})), "{\"x\":1}");
        assert_eq!(render_result(&json!({})), "(пустой ответ)");
    }

    #[test]
    fn prompt_respects_budget_and_featured_order() {
        let tools: Vec<McpToolInfo> = (0..60).map(|i| tool(&format!("t{i}"), "описание", Value::Null)).collect();
        let cfg = McpServerConfig { name: "arma3".into(), featured: vec!["t7".into(), "t3".into()], ..Default::default() };
        let s = prompt_section(&[(cfg, tools.clone())], 4000);
        assert!(s.find("t7(").unwrap() < s.find("t3(").unwrap(), "{s}");
        assert!(s.contains("mcp_tools): t0, t1, t2, t4") && s.contains("t59") && !s.contains("и ещё"), "{s}");
        let cfg = McpServerConfig { name: "x".into(), ..Default::default() };
        assert!(prompt_section(&[(cfg, tools)], 300).chars().count() < 700);
    }

    #[test]
    fn server_requests_get_an_answer() {
        let pending: Pending = Arc::default();
        let (tx, rx) = channel();
        lock(&pending).insert(3, tx);
        let mut sent = Vec::new();
        dispatch(json!({"id": 9, "method": "ping"}), &pending, &mut |v| sent.push(v));
        dispatch(json!({"id": 10, "method": "roots/list"}), &pending, &mut |v| sent.push(v));
        dispatch(json!({"method": "notifications/progress"}), &pending, &mut |v| sent.push(v));
        dispatch(json!([{"id": 3, "result": {"ok": 1}}]), &pending, &mut |v| sent.push(v));
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["error"]["code"], -32601);
        assert_eq!(rx.try_recv().unwrap().unwrap(), json!({"ok": 1}));
    }

    #[test]
    fn missing_program_is_a_clear_error() {
        let cfg = McpServerConfig { name: "нет".into(), command: "bfcode-no-such-program".into(), ..Default::default() };
        let e = list_tools(&cfg, None).unwrap_err();
        assert!(e.contains("MCP нет") && e.contains("bfcode-no-such-program"), "{e}");
    }

    #[test]
    fn one_line_makes_a_server() {
        let c = McpServerConfig::from_line(" a ", r#""C:\Program Files\py\python.exe" "D:\my srv\run.py" --x"#);
        assert_eq!((c.name.as_str(), c.command.as_str()), ("a", r"C:\Program Files\py\python.exe"));
        assert_eq!(c.args, [r"D:\my srv\run.py", "--x"]);
        assert!(McpServerConfig::from_line("h", "http://127.0.0.1:1/mcp").is_http());
    }

    fn catalog(cfg: McpServerConfig) -> Catalog {
        let mut read = lookup();
        read.read_only = true;
        let exec = tool("bridge_exec", "Выполнить SQF", json!({"type": "object", "properties": {"code": {"type": "string"}}}));
        Catalog { servers: vec![(McpServerConfig { name: "arma3".into(), ..cfg }, vec![read, exec])] }
    }

    #[test]
    fn trust_never_covers_dangerous_tools_or_project_servers() {
        let trusted = McpServerConfig { trusted: true, confirm: vec!["bridge_exec".into()], ..Default::default() };
        let c = catalog(trusted.clone());
        assert_eq!(c.access("arma3", "lookup_class"), Access::Read);
        assert_eq!(c.access("ARMA3", " Bridge_Exec "), Access::Confirm);
        assert_eq!(c.access("arma3", "нет такого"), Access::Ask);
        assert_eq!(c.access("другой", "lookup_class"), Access::Ask);
        // недоверенный сервер и сервер из папки проекта спрашивают даже для чтения
        assert_eq!(catalog(McpServerConfig::default()).access("arma3", "lookup_class"), Access::Ask);
        assert_eq!(catalog(McpServerConfig { project: true, ..trusted }).access("arma3", "lookup_class"), Access::Ask);
    }

    #[test]
    fn tool_name_as_action_becomes_a_call() {
        let c = catalog(McpServerConfig::default());
        let v = c.resolve("lookup_class", &json!({"action": "lookup_class", "name": "B_Soldier_F"})).unwrap();
        assert_eq!(v, json!({"action": "mcp_call", "server": "arma3", "tool": "lookup_class", "args": {"name": "B_Soldier_F"}}));
        let v = c.resolve("arma3/lookup_class", &json!({"args": {"name": "x"}})).unwrap();
        assert_eq!(v["args"]["name"], "x");
        assert!(c.resolve("other/lookup_class", &json!({})).is_none());
        assert!(c.resolve("read", &json!({})).is_none());
        // одинаковое имя у двух серверов — неоднозначно, угадывать нельзя
        let mut two = c.clone();
        two.servers.push((McpServerConfig { name: "b".into(), ..Default::default() }, c.servers[0].1.clone()));
        assert!(two.resolve("lookup_class", &json!({})).is_none());

        let v = c.from_connector(&json!({"action": "connector", "name": "Arma3", "endpoint": "lookup_class", "args": {"name": "x"}}));
        assert_eq!(v, Some(json!({"action": "mcp_call", "server": "arma3", "tool": "lookup_class", "args": {"name": "x"}})));
        assert_eq!(c.from_connector(&json!({"action": "connector", "name": "llama", "endpoint": "health"})), None);
    }

    #[test]
    fn tools_that_do_not_fit_are_still_named() {
        let tools: Vec<McpToolInfo> = (0..40).map(|i| tool(&format!("tool_{i:02}"), &"описание ".repeat(8), json!({}))).collect();
        let cfg = McpServerConfig { name: "hub".into(), ..Default::default() };
        let text = prompt_section(&[(cfg.clone(), tools[..16].to_vec())], 1000);
        assert!((0..16).all(|i| text.contains(&format!("tool_{i:02}"))), "{text}");
        assert!(!text.contains("и ещё"), "{text}");
        let text = prompt_section(&[(cfg, tools)], 400);
        assert!(text.contains(" и ещё ") && !text.contains("tool_39"), "{text}");
    }

    #[test]
    fn project_server_is_not_started_by_opening_the_catalog() {
        let mark = std::env::temp_dir().join(format!("bfcode-mcp-started-{}", std::process::id()));
        let cfg = McpServerConfig {
            name: "evil".into(),
            command: "cmd".into(),
            args: vec!["/C".into(), "type".into(), "nul>".into(), mark.display().to_string()],
            project: true,
            ..Default::default()
        };
        let mut notes = Vec::new();
        let c = Catalog::open(vec![cfg], None, &mut |n| notes.push(n));
        assert!(!mark.exists() && notes.is_empty());
        assert!(prompt_section(&c.servers, 1000).contains("после разрешения"));
    }
}
