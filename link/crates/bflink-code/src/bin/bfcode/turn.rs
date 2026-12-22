//! Один ход агента v2 без окна: сессия, запись хода, сохранение, итог с кодом выхода.
//! Общий для командной строки и `serve-mcp`.

use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use bflink_code::agent::{run_agent_turn_with, AgentEvent, AgentTurnInput};
use bflink_code::automation::CodeSettings;
use bflink_code::endpoints::{check_port, find_local_endpoints, EndpointState};
use bflink_code::extensibility::load_subagents;
use bflink_code::permissions::{ApprovalRequest, Decision};
use bflink_code::providers::sanitize_base;
use bflink_code::session::{AttachmentRef, EntryKind, PermissionMode, Session, SessionStore, WorkMode};
use bflink_code::util::plain_path;
use bflink_i18n::{tr, trs};

/// Чем кончился ход. Числа — коды выхода `bfcode`: на них опираются скрипты и адаптеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done = 0,
    Failed = 1,
    /// Понадобилось действие, которое не разрешили.
    Denied = 2,
    /// Сервер модели не отвечает.
    NoServer = 3,
}

pub struct Report {
    pub status: Status,
    /// Итоговый ответ, а для `Failed` и `NoServer` — причина.
    pub text: String,
    pub files: Vec<String>,
    pub denied: Vec<String>,
}

pub struct Request {
    pub text: String,
    pub attachments: Vec<AttachmentRef>,
    pub base: String,
    /// Ключ сервера из окружения ([`env_key`]); без него берётся сохранённый для этого адреса.
    pub api_key: Option<String>,
    pub settings: CodeSettings,
}

/// Ключ из окружения; в аргументах его нет: список процессов видят все. Годится только для
/// адреса, который человек назвал сам: найденному серверу чужой ключ не отправляют.
pub fn env_key() -> Option<String> {
    std::env::var("BFCODE_API_KEY").ok().filter(|k| !k.trim().is_empty())
}

/// Причина отказа для модели, когда спросить некого: без неё она повторяет тот же вызов или
/// ждёт ответа человека.
pub fn nobody_approves(mode: PermissionMode) -> String {
    let free = match mode {
        PermissionMode::Ask | PermissionMode::Plan => "reading (list, read, grep, git_status, git_diff)",
        PermissionMode::AutoEdit => "reading and changing project files (read, grep, edit, write)",
        PermissionMode::Auto => "reading, changing project files and running tests (read, grep, edit, write, test)",
        PermissionMode::Bypass => "everything except the few actions that always ask",
    };
    let hint = match mode {
        PermissionMode::Ask | PermissionMode::Plan => "",
        _ => " Change a project file with edit, not with an MCP tool that proposes an edit.",
    };
    format!(
        "nobody can approve actions in this run, so every action that needs approval is refused. \
         Allowed without approval in the current permission mode: {free}.{hint}"
    )
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Папка проекта полным путём: по нему сессию находит `--continue`, и продолжить её можно
/// из любого места.
pub fn folder(path: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(path)
        .ok()
        .filter(|p| p.is_dir())
        .map(|p| plain_path(&p))
        .ok_or_else(|| format!("{}: {path}", tr("нет такой папки")))
}

pub fn same_folder(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

pub fn new_session(root: PathBuf) -> Session {
    let mut s = Session::new(tr("Новая сессия"), Some(root));
    s.group = "CLI".into();
    s
}

/// Сессию другой машины здесь не продолжить: её файлы и модель не на этом ПК.
pub fn is_local(s: &Session) -> bool {
    matches!(s.work_mode, WorkMode::Local | WorkMode::Worktree { .. })
}

/// Назначает агента по имени. Агент «только чтение» получает режим «План» при любых ключах.
pub fn set_agent(s: &mut Session, name: &str, settings: &CodeSettings) -> Result<(), String> {
    let agents = load_subagents(&s.working_dir(), settings.include_claude_files);
    let Some(a) = agents.iter().find(|a| a.name.eq_ignore_ascii_case(name)) else {
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        return Err(format!("{} {name}. {}: {}", tr("Нет агента"), tr("Есть"), names.join(", ")));
    };
    s.agent_profile = Some(a.name.clone());
    if a.read_only {
        s.permission_mode = PermissionMode::Plan;
    }
    Ok(())
}

/// Адрес сервера без хвоста `/v1`: его часто копируют вместе с адресом.
pub fn clean_endpoint(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    u.strip_suffix("/v1").unwrap_or(u).to_string()
}

fn default_port() -> u16 {
    bflink_core::TerminalConfig::load(&bflink_core::paths::terminal_path())
        .map(|c| c.pc.server_port)
        .unwrap_or(8080)
}

pub fn default_base() -> String {
    format!("http://127.0.0.1:{}", default_port())
}

/// Адрес, когда его не назвали: модель, запущенная из Link, затем порт из настроек, а если
/// там тихо — любой готовый сервер этого ПК.
pub fn auto_base() -> Result<String, String> {
    let base = default_base();
    let ready = |s: EndpointState| matches!(s, EndpointState::Ready | EndpointState::Unloaded);
    let from_link = bflink_core::strata::Run::load(&bflink_core::paths::home_dir()).is_some();
    if !from_link && check_port(default_port()).is_some_and(|e| ready(e.state) || e.state == EndpointState::Loading) {
        return Ok(base);
    }
    let found = find_local_endpoints();
    match found.iter().find(|e| ready(e.state)) {
        Some(e) => Ok(e.base_url.clone()),
        None => {
            let known = found.iter().any(|e| e.base_url == base);
            not_a_stranger(known, base)
        }
    }
}

/// Программе, которая отвечает на порту из настроек, но не похожа на сервер моделей (часто это
/// сервер разработки), задача с текстом проекта не отправляется.
fn not_a_stranger(known: bool, base: String) -> Result<String, String> {
    if !known && server_up(&base) {
        return Err(trs(format!("По адресу {base} отвечает не сервер моделей. Укажите адрес ключом --port или --endpoint.")));
    }
    Ok(base)
}

/// Принимает ли кто-нибудь соединения по адресу модели.
pub fn server_up(base: &str) -> bool {
    let Some((scheme, rest)) = base.split_once("://") else { return false };
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let has_port = host.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok());
    let host = match (has_port, scheme) {
        (true, _) => host.to_string(),
        (false, "https") => format!("{host}:443"),
        (false, _) => format!("{host}:80"),
    };
    host.to_socket_addrs()
        .is_ok_and(|mut all| all.any(|a| TcpStream::connect_timeout(&a, Duration::from_millis(1500)).is_ok()))
}

/// Записывает сессию на диск. Ход важнее записи: неудача — предупреждение, а не ошибка.
pub fn save(session: &Mutex<Session>) {
    static STORE: OnceLock<SessionStore> = OnceLock::new();
    let s = lock(session).clone();
    if let Err(e) = STORE.get_or_init(SessionStore::open_default).save_one(&s) {
        eprintln!("BFCode: {}: {e}", tr("сессия не сохранена"));
    }
}

/// Проверка до начала хода: адрес разрешён и на нём кто-то отвечает.
pub fn check_server(base: &str, settings: &CodeSettings) -> Result<(), Report> {
    let fail = |status, text| Report { status, text, files: Vec::new(), denied: Vec::new() };
    let base = sanitize_base(base, settings.allow_remote_providers).map_err(|e| fail(Status::Failed, e))?;
    if server_up(&base) {
        Ok(())
    } else {
        Err(fail(Status::NoServer, format!("{} {base}", tr("Сервер модели не отвечает:"))))
    }
}

/// Выполняет ход. `approve` получает имя действия, вопрос и подробности; `Err` — отказ с
/// причиной для модели (может быть пустой).
pub fn run(
    session: &Mutex<Session>,
    req: Request,
    stop: &AtomicBool,
    sink: &mut dyn FnMut(&AgentEvent),
    approve: &mut dyn FnMut(&str, &str, &str) -> Result<(), String>,
) -> Report {
    let snapshot = {
        let mut s = lock(session);
        if s.context_chars() > req.settings.compact_threshold_chars {
            s.compact_local(4);
        }
        let snapshot = s.clone();
        s.maybe_auto_title(&req.text);
        let i = s.push(EntryKind::User, req.text.clone());
        s.entries[i].attachments = req.attachments.clone();
        s.next_steps = None;
        snapshot
    };
    // до ответа модели: ход могут снять вместе с процессом, а номер сессии уже объявлен
    save(session);
    let allow_remote = req.settings.allow_remote_providers;
    let input = AgentTurnInput {
        user_text: req.text,
        attachments: req.attachments,
        terminal_tail: String::new(),
        live_sessions: Vec::new(),
        base_url: req.base.clone(),
        api_key: req.api_key,
        allow_remote,
        model: snapshot.model.clone(),
        ssh_profile: None,
        settings: req.settings,
        allow_workflow: false,
        plan_approved: false,
        active_skill: None,
    };

    let mut reasoning = String::new();
    let mut files: Vec<String> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let outcome = {
        let mut emit = |ev: AgentEvent| {
            match &ev {
                AgentEvent::StreamReasoning(t) => reasoning.push_str(t),
                AgentEvent::FileChanged(f) if !files.contains(&f.path) => files.push(f.path.clone()),
                _ => {}
            }
            record(&mut lock(session), &ev);
            sink(&ev);
        };
        let mut ask = |r: &ApprovalRequest| {
            let name = r.action.clone();
            let Err(reason) = approve(&name, &r.title, &r.detail) else { return Decision::Once };
            if !stop.load(Ordering::Relaxed) && !denied.contains(&name) {
                denied.push(name);
            }
            Decision::Deny(reason)
        };
        run_agent_turn_with(&snapshot, &input, stop, &mut emit, &mut ask)
    };

    let mut s = lock(session);
    s.token_usage.turns += 1;
    if !reasoning.trim().is_empty() {
        s.push(EntryKind::Reasoning, reasoning.trim());
    }
    let (status, text) = match outcome {
        // остановка — не ответ: в историю для модели она не попадает
        Ok(out) if out.cancelled => {
            s.push(EntryKind::System, out.final_text.clone());
            (Status::Failed, out.final_text)
        }
        Ok(mut out) => {
            // это пояснение написано для модели, человек видел причину в ходе работы
            let hint = format!(". {}", nobody_approves(snapshot.permission_mode));
            out.final_text = out.final_text.replace(&hint, "");
            s.push(EntryKind::Assistant, out.final_text.clone());
            if out.next_steps.is_some() {
                s.next_steps = out.next_steps;
            }
            (if denied.is_empty() { Status::Done } else { Status::Denied }, out.final_text)
        }
        Err(e) => {
            s.push(EntryKind::Error, e.clone());
            (if server_up(&req.base) { Status::Failed } else { Status::NoServer }, e)
        }
    };
    drop(s);
    save(session);
    Report { status, text, files, denied }
}

/// Запись события в сессию — так же, как её ведёт вкладка BFCode.
fn record(s: &mut Session, ev: &AgentEvent) {
    match ev {
        AgentEvent::Step(line) => {
            s.push(EntryKind::Step, line.clone());
        }
        AgentEvent::Chapter(title) => s.push_chapter(title.clone()),
        AgentEvent::Tasks(items) => s.tasks = items.clone(),
        AgentEvent::Plan(md) => s.pending_plan = Some(md.clone()),
        AgentEvent::Insight(text) => {
            s.push(EntryKind::Insight, text.clone());
        }
        AgentEvent::FileChanged(f) => s.changes.push(f.clone()),
        AgentEvent::ArtifactCreated(a) => s.artifacts.push(a.clone()),
        AgentEvent::SideSession(card) => {
            let i = s.push(EntryKind::SideSession, card.title.clone());
            s.entries[i].side_card = Some(card.clone());
        }
        AgentEvent::Handoff { title, paused_prompt } => {
            s.push(EntryKind::System, format!("Hand-off: {title}\n{paused_prompt}"));
        }
        AgentEvent::NextSteps(n) => s.next_steps = Some(n.clone()),
        AgentEvent::SuggestBranch(b) => s.suggested_branch = Some(b.clone()),
        AgentEvent::Usage { prompt_tokens, completion_tokens, tool_calls } => {
            s.token_usage.prompt_tokens += prompt_tokens;
            s.token_usage.completion_tokens += completion_tokens;
            s.token_usage.tool_calls += tool_calls;
        }
        AgentEvent::Compacted(n) => {
            s.push(EntryKind::CompactMarker, trs(format!("Сжато {n} сообщений.")));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_tail_and_ports() {
        assert_eq!(clean_endpoint("http://127.0.0.1:1234/v1/"), "http://127.0.0.1:1234");
        assert_eq!(clean_endpoint("http://localhost:8080"), "http://localhost:8080");
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        assert!(server_up(&base));
        drop(l);
        assert!(!server_up(&base));
        assert!(!server_up("http://127.0.0.1:нет") && !server_up("127.0.0.1"));
        // тихий порт проверит check_server, а чужой программе задача не уходит
        assert_eq!(not_a_stranger(false, base.clone()), Ok(base));
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        assert!(not_a_stranger(false, base.clone()).unwrap_err().contains(&base));
        assert!(not_a_stranger(true, base).is_ok());
    }
}
