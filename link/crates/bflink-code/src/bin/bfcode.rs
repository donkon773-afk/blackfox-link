//! `bfcode` — BFCode в терминале (общий агент с вкладкой «BFCode» в `bflink.exe`).
//!
//! ```text
//! bfcode "Прочитай @README.md и объясни запуск" [--root ПАПКА] [--port 8080] [--model ИМЯ] [--read-only]
//! bfcode "Разбери отчёт" --attach report.docx --permission auto-edit --effort high --style explanatory
//! bfcode --prompt-file task.md --output jsonl --no-input --permission auto-edit
//! bfcode --continue "Теперь добавь тест"
//! ```
//! Порт по умолчанию — порт сервера модели из настроек BlackFox Link (`terminal.json`).
//!
//! Коды выхода: 0 — готово, 1 — ошибка или остановка, 2 — понадобилось действие, которое не
//! разрешили, 3 — сервер модели не отвечает. С `--output jsonl` в stdout идут только события
//! ([`events`]), всё остальное — в stderr.

#[path = "bfcode/args.rs"]
mod args;
#[path = "bfcode/cmds.rs"]
mod cmds;
#[path = "bfcode/events.rs"]
mod events;
#[path = "bfcode/interrupt.rs"]
mod interrupt;
#[path = "bfcode/mcp_cmd.rs"]
mod mcp_cmd;
#[path = "bfcode/serve.rs"]
mod serve;
#[path = "bfcode/turn.rs"]
mod turn;

use std::cell::Cell;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bflink_code::agent::AgentEvent;
use bflink_code::attachments::ingest_attachment;
use bflink_code::automation::CodeSettings;
use bflink_code::session::{PermissionMode, Session, SessionStore, WorkMode};
use bflink_code::util::{clip_chars, decode_text_bytes};
use bflink_code::{local_reply, run, Hooks, Project};
use bflink_i18n::{tr, trs};
use serde_json::{json, Value};

use args::{Output, RunArgs};
use turn::{Report, Request, Status};

const USAGE: &str = "BFCode — универсальный помощник BlackFox Link\n\n\
    bfcode ЗАДАЧА [ключи]                 выполнить задачу\n\
    bfcode sessions [--json]              сохранённые сессии\n\
    bfcode agents [--json]                агенты для --agent\n\
    bfcode doctor [--json] [--port ПОРТ]  серверы моделей, MCP-серверы и папка профиля\n\
    bfcode mcp list|get|test|add|remove   MCP-серверы (подробно: bfcode mcp --help)\n\
    bfcode serve-mcp [--allow ПАПКА]...   дать другим ассистентам локальную модель (MCP, stdio)\n\n\
    ЗАДАЧА         что сделать; @путь подставит файл проекта в задачу\n\
    --             дальше только текст задачи\n\
    --root         папка проекта (по умолчанию текущая)\n\
    --port         порт локальной модели на 127.0.0.1 (по умолчанию из terminal.json)\n\
    --model        имя модели для сервера, где их несколько\n\
    --read-only    только смотреть: без правок и запуска тестов\n\
    --verbose      показывать сырые ответы модели\n\n\
    Любой ключ ниже включает движок v2: документы, таблицы, архивы, фото, git, браузер, MCP, сессии.\n\
    --v2           только включить его\n\
    --prompt-file  взять задачу из файла (- значит stdin)\n\
    --attach       прикрепить файл (можно указать несколько раз)\n\
    --resume       продолжить сессию по номеру\n\
    --continue     продолжить последнюю сессию этой папки\n\
    --permission   ask|auto-edit|plan|auto|bypass (по умолчанию ask)\n\
    --agent        агент из списка bfcode agents\n\
    --effort       low|medium|high|max (по умолчанию medium)\n\
    --style        concise|standard|explanatory|formal|creative\n\
    --endpoint     адрес сервера модели вместо --port; ключ берётся из BFCODE_API_KEY\n\
    --output       text или jsonl: по событию JSON в строке\n\
    --no-input     не задавать вопросов: что требует разрешения, отклоняется\n\n\
    Коды выхода: 0 — готово, 1 — ошибка, 2 — действие не разрешено, 3 — сервер модели не отвечает.";

/// Строка в stdout. Закрытый читателем канал — не повод для паники.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// Событие в stdout. Если читателя больше нет, ход никому не нужен — останавливаемся.
fn put(event: Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{event}").and_then(|()| out.flush()).is_err() {
        interrupt::STOP.store(true, Ordering::Relaxed);
    }
}

/// Текст модели для консоли: без управляющих символов. Кодами терминала можно стереть строку,
/// сменить цвет или показать не то, что будет выполнено.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// То же для вопроса о разрешении; ещё и без знаков, которые меняют порядок букв на экране.
fn approval_text(text: &str) -> String {
    let turns = |c: char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    printable(text).chars().filter(|c| !turns(*c)).collect()
}

/// Вопрос человеку. `None` — ответить некому: stdin закрыт.
fn confirm(out: &mut dyn Write, title: &str, detail: &str) -> Option<bool> {
    let _ = write!(out, "{}\n{} [y/N] ", approval_text(detail), approval_text(title)).and_then(|()| out.flush());
    let mut answer = String::new();
    if !std::io::stdin().lock().read_line(&mut answer).is_ok_and(|n| n > 0) {
        return None;
    }
    let answer = answer.trim().trim_start_matches('\u{feff}').to_lowercase();
    Some(matches!(answer.as_str(), "y" | "yes" | "д" | "да"))
}

fn main() -> ExitCode {
    bflink_i18n::init();
    let all: Vec<String> = std::env::args().skip(1).collect();
    let (first, rest) = (all.first().map(String::as_str), all.get(1..).unwrap_or_default());
    let help = all.iter().take_while(|a| *a != "--").any(|a| a == "-h" || a == "--help");
    // Окно Link могли ещё не открывать: без этого у агента не было бы ни проверки SQF, ни других своих инструментов.
    if !help && !matches!(first, Some("mcp" | "sessions")) {
        if let Err(e) = bflink_code::plugins::install_builtin_pack(false) {
            eprintln!("BFCode: {}", trs(format!("встроенные плагины не обновлены: {e}")));
        }
    }
    let done = match first {
        Some("mcp") => mcp_cmd::run(rest),
        _ if help => {
            say(tr(USAGE));
            Ok(0)
        }
        Some("sessions") => cmds::sessions(rest),
        Some("agents") => cmds::agents(rest),
        Some("doctor") => cmds::doctor(rest),
        Some("serve-mcp") => serve::run(rest),
        _ => match args::parse(all) {
            Ok(a) if a.v2 => Ok(run_v2(a)),
            Ok(a) => Ok(run_v1(a)),
            Err(e) => Err(format!("{e}\n\n{}", tr("Справка: bfcode --help"))),
        },
    };
    bflink_code::mcp::shutdown();
    match done {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("BFCode: {e}");
            ExitCode::FAILURE
        }
    }
}

// ------------------------------------------------------------ движок v2

/// Ход завершён: итог печатает только тот, кто первым поднял флаг.
static FINISHED: AtomicBool = AtomicBool::new(false);
/// Сколько ждать, что ход остановится сам: запущенная программа может отпустить его не сразу.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// Не удалось даже начать: `Err` с готовым кодом выхода.
type Prepared = Result<(Session, Request), Report>;

fn failed(text: impl Into<String>) -> Report {
    Report { status: Status::Failed, text: text.into(), files: Vec::new(), denied: Vec::new() }
}

fn read_task(a: &RunArgs) -> Result<String, String> {
    let bytes = match a.prompt_file.as_deref() {
        None => return Ok(a.task.clone().unwrap_or_default()),
        Some("-") => {
            let mut buf = Vec::new();
            std::io::stdin().lock().read_to_end(&mut buf).map(|_| buf)
        }
        Some(p) => std::fs::read(p),
    };
    let bytes = bytes.map_err(|e| format!("--prompt-file {}: {e}", a.prompt_file.as_deref().unwrap_or("")))?;
    let text = decode_text_bytes(&bytes);
    if text.trim().is_empty() {
        return Err(tr("файл с задачей пуст").into());
    }
    Ok(text)
}

/// Сессия для хода: новая, указанная или последняя в этой папке.
fn pick_session(a: &RunArgs) -> Result<Session, String> {
    let root = a.root.as_deref().map(turn::folder).transpose()?;
    if a.resume.is_none() && !a.latest {
        return Ok(turn::new_session(root.map_or_else(|| turn::folder("."), Ok)?));
    }
    let store = SessionStore::open_default();
    let mut s = if let Some(id) = &a.resume {
        store.get(id).cloned().ok_or_else(|| format!("{}: {id}", tr("нет такой сессии")))?
    } else {
        let here = root.clone().map_or_else(|| turn::folder("."), Ok)?;
        let mine = |s: &&Session| {
            turn::is_local(s) && !s.archived && s.root_dir.as_deref().is_some_and(|r| turn::same_folder(Path::new(r), &here))
        };
        let last = store.sessions.iter().filter(mine).max_by_key(|s| s.updated_at);
        last.cloned().ok_or_else(|| format!("{}: {}", tr("в этой папке ещё нет сессий"), here.display()))?
    };
    if !turn::is_local(&s) || (s.provider_id != "local" && a.port.is_none() && a.endpoint.is_none()) {
        return Err(tr("эта сессия работает на другой машине или в облаке: продолжите её в BlackFox Link").into());
    }
    if let (Some(root), WorkMode::Local) = (root, &s.work_mode) {
        s.root_dir = Some(root.to_string_lossy().into_owned());
    }
    turn::folder(&s.working_dir().to_string_lossy())?;
    // «без вопросов» разрешают на один запуск: продолжение не наследует его молча
    if s.permission_mode == PermissionMode::Bypass {
        s.permission_mode = PermissionMode::Ask;
    }
    Ok(s)
}

fn prepare(a: &RunArgs) -> Prepared {
    let settings = CodeSettings::load();
    let text = read_task(a).map_err(failed)?;
    let mut s = pick_session(a).map_err(failed)?;
    if let Some(p) = a.permission {
        s.permission_mode = p;
    }
    if a.readonly {
        s.permission_mode = PermissionMode::Plan;
    }
    if let Some(e) = a.effort {
        s.effort = e;
    }
    if let Some(style) = a.style {
        s.output_style = style;
    }
    if let Some(m) = &a.model {
        s.model = m.clone();
    }
    // адрес запоминается, только если его назвали: иначе вкладка BFCode выберет движок сама
    if let Some(e) = a.endpoint.as_deref().map(turn::clean_endpoint).or(a.port.map(|p| format!("http://127.0.0.1:{p}"))) {
        s.endpoint = e;
        s.provider_id = "local".into();
    }
    if let Some(name) = &a.agent {
        turn::set_agent(&mut s, name, &settings).map_err(failed)?;
    }
    let named = !s.endpoint.trim().is_empty();
    let base = if named {
        s.endpoint.clone()
    } else {
        turn::auto_base().map_err(|text| Report { status: Status::NoServer, ..failed(text) })?
    };
    turn::check_server(&base, &settings)?;
    let mut api_key = turn::env_key();
    if api_key.is_some() && !named {
        // ключ облака не должен уйти серверу, который нашёлся сам
        api_key = None;
        eprintln!("{}", tr("BFCODE_API_KEY не используется: он отправляется только на адрес из --port или --endpoint."));
    }
    let mut attachments = Vec::new();
    for p in &a.attachments {
        attachments.push(ingest_attachment(&PathBuf::from(p), &s.working_dir()).map_err(|e| failed(format!("{p}: {e}")))?);
    }
    Ok((s, Request { text, attachments, base, api_key, settings }))
}

/// Ход идущей работы для человека — в stderr при любом `--output`.
fn progress(ev: &AgentEvent) {
    match ev {
        AgentEvent::Step(s) => eprintln!("› {}", printable(s)),
        AgentEvent::Chapter(c) => eprintln!("— {} —", printable(c)),
        AgentEvent::Insight(i) => eprintln!("Insight: {}", printable(i)),
        AgentEvent::ArtifactCreated(a) => eprintln!("{}: {}", tr("Артефакт"), a.path),
        _ => {}
    }
}

/// Печатает неудачу и возвращает код выхода.
fn give_up(jsonl: bool, r: &Report) -> u8 {
    if jsonl {
        put(json!({"type": "error", "message": r.text}));
    }
    eprintln!("BFCode: {}", printable(&r.text));
    r.status as u8
}

fn run_v2(a: RunArgs) -> u8 {
    let jsonl = a.output == Output::Jsonl;
    // задача из stdin уже прочитана до конца — ответить на вопрос через него нельзя
    let no_input = a.no_input || a.prompt_file.as_deref() == Some("-");
    let (session, req) = match prepare(&a) {
        Ok(p) => p,
        Err(r) => return give_up(jsonl, &r),
    };
    let id = session.id.clone();
    if jsonl {
        put(json!({"type": "session", "id": id}));
    }
    eprintln!("{}: {id}", tr("Сессия"));
    eprintln!("{}: {}", tr("Сервер модели"), req.base);
    let nobody = turn::nobody_approves(session.permission_mode);
    let session = Arc::new(Mutex::new(session));
    interrupt::install();
    watch_stop(session.clone(), jsonl);

    let mut events = events::Events::default();
    let mut raw = String::new();
    let mut sink = |ev: &AgentEvent| {
        progress(ev);
        if a.verbose {
            match ev {
                AgentEvent::StreamText(t) => raw.push_str(t),
                AgentEvent::Usage { .. } if !raw.is_empty() => eprintln!("[модель] {}", printable(&std::mem::take(&mut raw))),
                _ => {}
            }
        }
        if jsonl {
            events.push(ev, &mut put);
        }
    };
    let mut approve = |tool: &str, title: &str, detail: &str| {
        let answer = if no_input { None } else { confirm(&mut std::io::stderr(), title, detail) };
        if answer == Some(true) {
            return Ok(());
        }
        if jsonl {
            put(json!({"type": "denied", "tool": tool}));
        }
        if no_input {
            eprintln!("{}\n{}", approval_text(title), clip_chars(&approval_text(detail), 300));
            eprintln!("{}", tr("Отклонено: вопросы выключены. Что можно делать без вопроса, задаёт --permission."));
        }
        Err(if answer.is_none() { nobody.clone() } else { String::new() })
    };
    let report = turn::run(&session, req, &interrupt::STOP, &mut sink, &mut approve);

    if FINISHED.swap(true, Ordering::AcqRel) {
        // итог уже подводит watch_stop, он и завершит процесс
        std::thread::sleep(STOP_GRACE);
        return Status::Failed as u8;
    }
    match report.status {
        Status::Done | Status::Denied => {
            if jsonl {
                events.finish(&report.text, &mut put);
            } else {
                say(&printable(&report.text));
            }
            report.status as u8
        }
        Status::Failed | Status::NoServer => give_up(jsonl, &report),
    }
}

/// Следит за просьбой остановиться и завершает процесс, если ход не откликнулся вовремя.
fn watch_stop(session: Arc<Mutex<Session>>, jsonl: bool) {
    std::thread::spawn(move || {
        while !interrupt::stopped() {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(STOP_GRACE);
        if FINISHED.swap(true, Ordering::AcqRel) {
            return;
        }
        turn::save(&session);
        let code = give_up(jsonl, &failed(tr("Остановлено пользователем.")));
        std::process::exit(code.into());
    });
}

// ------------------------------------------------------------ прежний движок

fn run_v1(a: RunArgs) -> u8 {
    let base = a.port.map_or_else(turn::default_base, |p| format!("http://127.0.0.1:{p}"));
    let model = a.model.unwrap_or_default();
    let mut project = match Project::new(a.root.as_deref().unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => return give_up(false, &failed(e.to_string())),
    };
    let mut reply = |m: &[bflink_code::Message]| {
        let answer = local_reply(&base, m, &model)?;
        if a.verbose {
            eprintln!("[модель] {}", printable(&answer));
        }
        Ok(answer)
    };
    let denied = Cell::new(false);
    let mut approve = |title: &str, detail: &str| {
        let ok = confirm(&mut std::io::stdout(), title, detail) == Some(true);
        denied.set(denied.get() || !ok);
        ok
    };
    let hooks = Hooks {
        reply: &mut reply,
        emit: &mut |line: String| say(&printable(&line)),
        approve: &mut approve,
        stopped: &|| false,
    };
    match run(&mut project, &a.task.unwrap_or_default(), hooks, a.readonly) {
        Ok(result) => {
            say(&printable(&result));
            (if denied.get() { Status::Denied } else { Status::Done }) as u8
        }
        Err(text) => {
            let status = if turn::server_up(&base) { Status::Failed } else { Status::NoServer };
            give_up(false, &Report { status, ..failed(text) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_of_the_model_cannot_drive_the_terminal() {
        let evil = "a\u{1b}[2K\r\u{9b}1Aб\tв\nг\u{7}\u{8}";
        assert_eq!(printable(evil), "a[2K1Aб\tв\nг");
        assert_eq!(approval_text("rm \u{202e}txt.\u{2066}a\u{1b}]0;x"), "rm txt.a]0;x");
    }
}
