//! `bfcode sessions`, `bfcode agents`, `bfcode doctor`.

use std::path::Path;

use bflink_code::automation::CodeSettings;
use bflink_code::extensibility::{load_subagents, McpRegistry};
use bflink_code::mcp::list_tools;
use bflink_code::providers::fetch_models;
use bflink_code::session::{EntryKind, Session, SessionStore};
use bflink_code::util::{bfcode_home, clip_chars, format_ts};
use bflink_i18n::{tr, trs};
use serde_json::{json, Value};

use super::args::{permission_name, port};
use super::{mcp_cmd, say, turn};

fn print_json(v: &Value) {
    say(&serde_json::to_string_pretty(v).unwrap_or_default());
}

/// Единственный ключ команд-списков — `--json`.
fn only_json(args: &[String]) -> Result<bool, String> {
    match args {
        [] => Ok(false),
        [a] if a == "--json" => Ok(true),
        _ => Err(trs(format!("неизвестный ключ {}", args.iter().find(|a| *a != "--json").unwrap_or(&args[0])))),
    }
}

pub fn session_json(s: &Session) -> Value {
    json!({
        "id": s.id,
        "title": s.title,
        "folder": s.root_dir,
        "group": s.group,
        "agent": s.agent_profile,
        "model": s.model,
        "permission": permission_name(s.permission_mode),
        "messages": s.entries.iter().filter(|e| matches!(e.kind, EntryKind::User | EntryKind::Assistant)).count(),
        "archived": s.archived,
        "created_at": s.created_at,
        "updated_at": s.updated_at,
    })
}

pub fn sessions(args: &[String]) -> Result<u8, String> {
    let as_json = only_json(args)?;
    let mut list = SessionStore::open_default().sessions;
    list.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    if as_json {
        print_json(&list.iter().map(session_json).collect());
        return Ok(0);
    }
    if list.is_empty() {
        say(tr("Сохранённых сессий нет."));
    }
    for s in &list {
        let folder = s.root_dir.as_deref().unwrap_or(tr("(временная папка)"));
        say(&format!("{}  {}  {}\n    {folder}", s.id, format_ts(s.updated_at), clip_chars(&s.title, 60)));
    }
    Ok(0)
}

pub fn agents(args: &[String]) -> Result<u8, String> {
    let as_json = only_json(args)?;
    let list = load_subagents(Path::new("."), CodeSettings::load().include_claude_files);
    if as_json {
        print_json(
            &list
                .iter()
                .map(|a| json!({"name": a.name, "description": a.description, "read_only": a.read_only, "source": a.source}))
                .collect(),
        );
        return Ok(0);
    }
    for a in &list {
        let mark = if a.read_only { format!(" [{}]", tr("только чтение")) } else { String::new() };
        say(&format!("{}{mark} — {}", a.name, clip_chars(&a.description, 160)));
    }
    Ok(0)
}

/// Порты, на которых серверы моделей слушают по умолчанию.
const KNOWN: &[(&str, u16)] = &[
    ("llama.cpp", 8080),
    ("Ollama", 11434),
    ("LM Studio", 1234),
    ("Strata", 18500),
    ("vLLM", 8000),
    ("SGLang", 30000),
    ("KoboldCpp", 5001),
    ("Jan", 1337),
];

struct Server {
    name: String,
    base: String,
    /// `None` — порт закрыт.
    models: Option<Result<Vec<String>, String>>,
}

fn probe(name: String, base: String) -> Server {
    // на знакомом порту бывает чужая программа, и отвечает она целой страницей
    let short = |e: String| clip_chars(&e.split_whitespace().collect::<Vec<_>>().join(" "), 80).to_string();
    let models = turn::server_up(&base).then(|| fetch_models(&base, None, false).map_err(short));
    Server { name, base, models }
}

/// Выполняет `job` для всех сразу: недоступный порт отвечает отказом только через секунду.
fn together<T: Send, R: Send>(items: Vec<T>, job: impl Fn(T) -> R + Sync) -> Vec<R> {
    std::thread::scope(|s| {
        let job = &job;
        let all: Vec<_> = items.into_iter().map(|i| s.spawn(move || job(i))).collect();
        all.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

pub fn doctor(args: &[String]) -> Result<u8, String> {
    let (mut as_json, mut own_port) = (false, None);
    let mut it = args.iter().cloned();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => as_json = true,
            "--port" => own_port = Some(port(&mut it)?),
            other => return Err(trs(format!("неизвестный ключ {other}"))),
        }
    }

    let configured = own_port.map_or_else(turn::default_base, |p| format!("http://127.0.0.1:{p}"));
    let mut places = vec![(tr("порт BFCode").to_string(), configured)];
    // Strata из Link берёт свободный порт, если её обычный занят
    if let Some(run) = bflink_core::strata::Run::load(&bflink_core::paths::home_dir()) {
        places.push(("Strata".into(), format!("http://127.0.0.1:{}", run.port)));
    }
    for (name, port) in KNOWN {
        let base = format!("http://127.0.0.1:{port}");
        match places.iter_mut().find(|(_, b)| *b == base) {
            Some((n, _)) => *n = format!("{n}, {name}"),
            None => places.push((name.to_string(), base)),
        }
    }
    let servers = together(places, |(n, b)| probe(n, b));
    let alive = servers.iter().any(|s| matches!(s.models, Some(Ok(_))));

    let home = bfcode_home();
    let writable = std::fs::create_dir_all(&home).is_ok() && tempfile::tempfile_in(&home).is_ok();
    let saved = SessionStore::open_default().sessions.len();

    // сервер из папки проекта — чужая команда: проверка его не запускает
    let registry = mcp_cmd::load_user();
    let mcp = McpRegistry::load(Some(Path::new("."))).servers;
    let mcp = together(mcp, |cfg| {
        let state = if cfg.project {
            Err("project".to_string())
        } else if !cfg.enabled {
            Err("disabled".to_string())
        } else {
            Ok(list_tools(&cfg, None).map(|t| t.len()))
        };
        (cfg, state)
    });

    if as_json {
        print_json(&json!({
            "version": env!("CARGO_PKG_VERSION"),
            "profile": {"path": home, "writable": writable, "sessions": saved},
            "models": servers.iter().map(|s| json!({
                "name": s.name,
                "url": s.base,
                "state": match &s.models { None => "closed", Some(Ok(_)) => "ready", Some(Err(_)) => "error" },
                "models": s.models.as_ref().and_then(|m| m.as_ref().ok()),
                "error": s.models.as_ref().and_then(|m| m.as_ref().err()),
            })).collect::<Vec<_>>(),
            "mcp": mcp.iter().map(|(cfg, state)| json!({
                "name": cfg.name,
                "target": mcp_cmd::target(cfg),
                "state": match state { Err(s) => s.as_str(), Ok(Ok(_)) => "ready", Ok(Err(_)) => "error" },
                "tools": state.as_ref().ok().and_then(|r| r.as_ref().ok()),
                "error": state.as_ref().ok().and_then(|r| r.as_ref().err()),
            })).collect::<Vec<_>>(),
            "mcp_error": registry.as_ref().err(),
        }));
        return Ok(if alive { 0 } else { turn::Status::NoServer as u8 });
    }

    say(&format!("BFCode {}", env!("CARGO_PKG_VERSION")));
    say(&format!("\n{}", tr("Профиль")));
    let state = if writable { tr("запись есть") } else { tr("НЕТ ЗАПИСИ") };
    say(&format!("  {} ({state}; {}: {saved})", home.display(), tr("сессий")));
    say(&format!("\n{}", tr("Серверы моделей на этом ПК")));
    for s in &servers {
        let state = match &s.models {
            None => tr("нет").to_string(),
            Some(Ok(m)) if m.is_empty() => tr("отвечает").to_string(),
            Some(Ok(m)) => format!("{}: {}", tr("отвечает"), clip_chars(&m.join(", "), 200)),
            Some(Err(e)) => format!("{} ({e})", tr("порт занят, но это не готовый сервер модели")),
        };
        say(&format!("  {:<24} {:<24} {state}", s.name, s.base));
    }
    say("\nMCP");
    if let Err(e) = &registry {
        say(&format!("  {e}"));
    } else if mcp.is_empty() {
        say(&format!("  {}", tr("серверов нет (добавить: bfcode mcp add)")));
    }
    for (cfg, state) in &mcp {
        let state = match state {
            Err(s) if s == "project" => tr("описан в папке проекта, сам не запускается").to_string(),
            Err(_) => tr("выключен").to_string(),
            Ok(Ok(n)) => format!("{}, {}: {n}", tr("работает"), tr("инструментов")),
            Ok(Err(e)) => format!("{}: {e}", tr("ошибка")),
        };
        say(&format!("  {} ({}) — {state}", cfg.name, mcp_cmd::target(cfg)));
    }
    if !alive {
        say(&format!("\n{}", tr("Ни один сервер модели не отвечает: запустите модель в BlackFox Link.")));
    }
    Ok(if alive { 0 } else { turn::Status::NoServer as u8 })
}
