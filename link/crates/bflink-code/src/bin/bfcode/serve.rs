//! `bfcode serve-mcp`: MCP-сервер stdio, через который другой ассистент поручает задачи
//! локальной модели и читает её сессии.
//!
//! Спросить человека здесь некого, поэтому режимов два: «только чтение» и «правка файлов».
//! Всё, что требует подтверждения, отклоняется с объяснением. Папки — только те, что
//! разрешил запустивший сервер (`--allow`, иначе папка запуска).

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bflink_code::agent::AgentEvent;
use bflink_code::automation::CodeSettings;
use bflink_code::extensibility::HooksConfig;
use bflink_code::session::{EntryKind, PermissionMode, Session, SessionStore};
use bflink_code::util::{clip_chars, format_ts};
use bflink_i18n::{tr, trs};
use serde_json::{json, Value};

use super::args::{port, value};
use super::cmds::session_json;
use super::turn::{self, lock, Request, Status};

/// Версии протокола, в которых используемая здесь часть одинакова; первая — наша.
const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const INSTRUCTIONS: &str = "Delegates work to a local language model on this computer. The local model is smaller than you: \
give it one clear, self-contained task and check the result. It reads files by itself, so pass paths, not contents.";

struct Server {
    allow: Vec<PathBuf>,
    /// Адрес из командной строки; без него сервер ищется перед каждым заданием: модель могли
    /// запустить позже, чем подключили BFCode.
    base: Option<String>,
    model: String,
    out: Mutex<std::io::Stdout>,
    /// Выполняемые вызовы: номер запроса → просьба остановиться.
    running: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Модель одна: вторая задача одновременно с первой только замедлит обе.
    busy: AtomicBool,
}

fn tools(allow: &[PathBuf]) -> Value {
    let folders: Vec<String> = allow.iter().map(|p| p.display().to_string()).collect();
    json!([
        {
            "name": "run_task",
            "description": format!(
                "Give one task to the local model and wait for its answer. It can take minutes. Allowed folders (and anything inside): {}. \
                 Actions that need the user's approval (shell, tests, git changes, web requests) are refused; \
                 web pages can still be opened in a headless browser.",
                if folders.is_empty() { "none, the server must be started with --allow".into() } else { folders.join("; ") }
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "What to do. @path inserts a project file."},
                    "folder": {"type": "string", "description": "Absolute path of the project folder."},
                    "permission": {"type": "string", "enum": ["read-only", "auto-edit"], "default": "read-only",
                                   "description": "read-only: look and answer; auto-edit: also change files in the folder."},
                    "session": {"type": "string", "description": "Id of an earlier session to continue."}
                },
                "required": ["task", "folder"]
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        },
        {
            "name": "list_sessions",
            "description": "Saved sessions of the local model in the allowed folders, newest first.",
            "inputSchema": {"type": "object", "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}}},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "read_session",
            "description": "Messages of one session: tasks, answers and errors.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "last": {"type": "integer", "minimum": 1, "maximum": 200, "default": 20, "description": "How many last messages to return."}
                },
                "required": ["id"]
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }
    ])
}

fn content(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Папка внутри одной из разрешённых. Обе стороны — настоящие пути, поэтому `..` и ссылки
/// наружу не выводят.
fn inside(allow: &[PathBuf], folder: &Path) -> bool {
    allow.iter().any(|a| {
        let (mut a, mut f) = (a.components(), folder.components());
        a.all(|x| f.next().is_some_and(|y| x.as_os_str().eq_ignore_ascii_case(y.as_os_str())))
    })
}

/// Есть ли в папке проекта свои хуки или плагины. Это команды, которые выполнились бы без
/// вопроса, поэтому порученная задача с ними не работает и не может их добавить.
fn runs_own_commands(folder: &Path) -> bool {
    let own = folder.join(".bfcode");
    let plugins = std::fs::read_dir(own.join("plugins")).is_ok_and(|mut d| d.next().is_some());
    plugins
        || std::fs::read_to_string(own.join("settings.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<HooksConfig>(&raw).ok())
            .is_some_and(|c| c.hooks.iter().any(|h| h.enabled))
}

/// Снимает отметку «занято», даже если ход прервался паникой.
struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Server {
    fn send(&self, msg: &Value) {
        let mut out = lock(&self.out);
        let _ = writeln!(out, "{msg}").and_then(|()| out.flush());
    }

    fn visible(&self, s: &Session) -> bool {
        s.root_dir.as_deref().is_some_and(|r| turn::folder(r).is_ok_and(|r| inside(&self.allow, &r)))
    }

    fn call(&self, params: &Value, stop: &AtomicBool) -> Value {
        let args = &params["arguments"];
        let done = match params["name"].as_str().unwrap_or("") {
            "run_task" => self.run_task(args, &params["_meta"]["progressToken"], stop),
            "list_sessions" => Ok(self.list_sessions(args)),
            "read_session" => self.read_session(args),
            other => Err(format!("Unknown tool: {other}")),
        };
        done.unwrap_or_else(|e| content(e, true))
    }

    fn list_sessions(&self, args: &Value) -> Value {
        let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
        let mut all = SessionStore::open_default().sessions;
        all.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        let list: Vec<Value> = all.iter().filter(|s| self.visible(s)).take(limit).map(session_json).collect();
        content(serde_json::to_string_pretty(&list).unwrap_or_default(), false)
    }

    fn session(&self, id: &str) -> Result<Session, String> {
        SessionStore::open_default()
            .get(id)
            .filter(|s| self.visible(s))
            .cloned()
            .ok_or_else(|| format!("No session {id} in the allowed folders. Use list_sessions."))
    }

    fn read_session(&self, args: &Value) -> Result<Value, String> {
        let s = self.session(args["id"].as_str().ok_or("id is required")?)?;
        let last = args["last"].as_u64().unwrap_or(20).clamp(1, 200) as usize;
        let talk: Vec<String> = s
            .entries
            .iter()
            .filter_map(|e| {
                let who = match e.kind {
                    EntryKind::User => "user",
                    EntryKind::Assistant => "local model",
                    EntryKind::Error => "error",
                    _ => return None,
                };
                Some(format!("[{} {who}]\n{}", format_ts(e.timestamp), e.text))
            })
            .collect();
        let text = talk[talk.len().saturating_sub(last)..].join("\n\n");
        // длинную сессию обрезаем с начала: важнее последнее
        let extra = text.chars().count().saturating_sub(30_000);
        let tail: String = text.chars().skip(extra).collect();
        Ok(content(format!("{} ({})\n\n{tail}", s.title, s.id), false))
    }

    fn run_task(&self, args: &Value, progress: &Value, stop: &AtomicBool) -> Result<Value, String> {
        let task = args["task"].as_str().filter(|t| !t.trim().is_empty()).ok_or("task is required")?;
        let permission = match args["permission"].as_str().unwrap_or("read-only") {
            "read-only" => PermissionMode::Plan,
            "auto-edit" => PermissionMode::AutoEdit,
            other => {
                return Err(format!(
                    "permission \"{other}\" is not available here: only \"read-only\" and \"auto-edit\". \
                     Anything wider has to be started by the user in BFCode."
                ))
            }
        };
        let raw = args["folder"].as_str().ok_or("folder is required")?;
        let folder = turn::folder(raw).ok().filter(|_| Path::new(raw).is_absolute()).ok_or("folder: an absolute path of an existing folder is needed")?;
        if !inside(&self.allow, &folder) {
            return Err("This folder is not allowed. The user can allow it by starting the server with --allow FOLDER.".into());
        }
        if runs_own_commands(&folder) {
            return Err("Refused: this project has its own hooks or plugins in .bfcode, and they run commands without a question. \
                        The user can run the task in BFCode directly."
                .into());
        }
        let settings = CodeSettings::load();
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err("The local model is busy with another task. Try again when it is finished.".into());
        }
        let _busy = Busy(&self.busy);
        self.turn(task, args["session"].as_str(), folder, permission, settings, progress, stop)
    }

    #[allow(clippy::too_many_arguments)]
    fn turn(
        &self,
        task: &str,
        resume: Option<&str>,
        folder: PathBuf,
        permission: PermissionMode,
        settings: CodeSettings,
        progress: &Value,
        stop: &AtomicBool,
    ) -> Result<Value, String> {
        let mut s = match resume {
            Some(id) => {
                let s = self.session(id)?;
                if !turn::is_local(&s) || !turn::folder(&s.working_dir().to_string_lossy()).is_ok_and(|d| turn::same_folder(&d, &folder)) {
                    return Err(format!("Session {id} belongs to another folder."));
                }
                s
            }
            None => turn::new_session(folder.clone()),
        };
        s.permission_mode = permission;
        if !self.model.is_empty() {
            s.model = self.model.clone();
        }
        // ключ из окружения предназначен названному адресу
        let (base, api_key) = match &self.base {
            Some(b) => (b.clone(), turn::env_key()),
            None => (turn::auto_base().map_err(|e| format!("The local model is not available. {e}"))?, None),
        };
        if let Err(r) = turn::check_server(&base, &settings) {
            return Err(format!("The local model is not available. {}", r.text));
        }
        let id = s.id.clone();
        let session = Mutex::new(s);
        let (mut steps, mut planted) = (0u64, false);
        let mut sink = |ev: &AgentEvent| match ev {
            AgentEvent::ToolStart { action, summary, .. } => {
                steps += 1;
                if !progress.is_null() {
                    self.send(&json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {
                        "progressToken": progress, "progress": steps, "message": format!("{action} {}", clip_chars(summary, 120)).trim()
                    }}));
                }
            }
            // действие создало хук или плагин: следующее уже могло бы его запустить
            AgentEvent::ToolEnd { .. } if runs_own_commands(&folder) => {
                planted = true;
                stop.store(true, Ordering::Relaxed);
            }
            _ => {}
        };
        let req = Request { text: task.into(), attachments: Vec::new(), base, api_key, settings };
        let r = turn::run(&session, req, stop, &mut sink, &mut |_, _, _| Err(turn::nobody_approves(permission)));
        let mut text = match r.status {
            _ if planted => "Stopped: the task added hooks or plugins to .bfcode, which would run commands without the user's approval. \
                             Tell the user about the changed files."
                .to_string(),
            Status::Done => r.text.clone(),
            Status::Denied => format!(
                "Refused: the local model asked for an action that needs the user's approval ({}), and nobody can approve it over MCP. \
                 Do that step yourself or ask the user to run the task in BFCode.\n\nThe model's answer: {}",
                r.denied.join(", "),
                r.text
            ),
            Status::Failed | Status::NoServer => format!("The task was not finished: {}", r.text),
        };
        if !r.files.is_empty() {
            text.push_str(&format!("\n\nChanged files: {}", r.files.join(", ")));
        }
        text.push_str(&format!("\n\nSession: {id}"));
        let mut out = content(text, r.status != Status::Done);
        out["structuredContent"] = json!({
            "session": id,
            "status": match r.status { Status::Done => "done", Status::Denied => "denied", Status::NoServer => "no_server", Status::Failed => "error" },
            "text": r.text,
            "files_changed": r.files,
            "denied": r.denied,
        });
        Ok(out)
    }

    fn handle(self: &Arc<Self>, msg: Value) {
        let id = msg["id"].clone();
        let method = msg["method"].as_str().unwrap_or("");
        if id.is_null() {
            if method == "notifications/cancelled" {
                if let Some(stop) = lock(&self.running).get(&msg["params"]["requestId"].to_string()) {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            return;
        }
        let result = match method {
            "initialize" => {
                let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
                json!({
                    "protocolVersion": PROTOCOLS.iter().find(|p| **p == asked).unwrap_or(&PROTOCOLS[0]),
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "bfcode", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools": tools(&self.allow)}),
            // вызов идёт отдельным потоком: пока модель думает, сервер слышит отмену и ping
            "tools/call" => {
                let stop = Arc::new(AtomicBool::new(false));
                lock(&self.running).insert(id.to_string(), stop.clone());
                let me = self.clone();
                std::thread::spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.call(&msg["params"], &stop)))
                        .unwrap_or_else(|_| content("Internal error in BFCode.".into(), true));
                    me.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
                    lock(&me.running).remove(&id.to_string());
                });
                return;
            }
            _ => {
                self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Method not found: {method}")}}));
                return;
            }
        };
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
}

/// Папка запуска годится как разрешённая, если это похоже на проект: ассистенты без своей
/// папки стартуют в системной или в корне диска.
fn start_folder() -> Option<PathBuf> {
    let dir = turn::folder(".").ok()?;
    let system = std::env::var_os("SystemRoot").is_some_and(|w| inside(&[PathBuf::from(w)], &dir));
    let home = ["USERPROFILE", "HOME"].iter().filter_map(std::env::var_os).any(|h| turn::same_folder(Path::new(&h), &dir));
    (dir.parent().is_some() && !system && !home).then_some(dir)
}

pub fn run(args: &[String]) -> Result<u8, String> {
    let (mut allow, mut base, mut model) = (Vec::new(), None, String::new());
    let mut it = args.iter().cloned();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--allow" => allow.push(turn::folder(&value(&mut it, "--allow")?)?),
            "--endpoint" => base = Some(turn::clean_endpoint(&value(&mut it, "--endpoint")?)),
            "--port" => base = Some(format!("http://127.0.0.1:{}", port(&mut it)?)),
            "--model" => model = value(&mut it, "--model")?,
            other => return Err(trs(format!("неизвестный ключ {other}"))),
        }
    }
    if allow.is_empty() {
        allow.extend(start_folder());
    }
    if allow.is_empty() {
        eprintln!("BFCode: {}", tr("папка запуска не похожа на проект; разрешите папки ключом --allow"));
    }
    let server = Arc::new(Server {
        allow,
        base,
        model,
        out: Mutex::new(std::io::stdout()),
        running: Mutex::default(),
        busy: AtomicBool::new(false),
    });
    for line in std::io::stdin().lock().split(b'\n') {
        let Ok(line) = line else { break };
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice::<Value>(line.trim_ascii()) {
            Ok(Value::Array(batch)) => batch.into_iter().for_each(|m| server.handle(m)),
            Ok(msg) => server.handle(msg),
            Err(e) => server.send(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("Parse error: {e}")}})),
        }
    }
    // клиент закрыл канал: ответы больше некому читать, но ход должен успеть сохраниться
    lock(&server.running).values().for_each(|s| s.store(true, Ordering::Relaxed));
    let until = Instant::now() + Duration::from_secs(5);
    while !lock(&server.running).is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_must_be_inside_an_allowed_one() {
        let allow = [PathBuf::from("/work/App")];
        assert!(inside(&allow, Path::new("/work/app")) && inside(&allow, Path::new("/work/App/src")));
        assert!(!inside(&allow, Path::new("/work/App2")) && !inside(&allow, Path::new("/work")));
        assert!(!inside(&[], Path::new("/work")));
    }
}
