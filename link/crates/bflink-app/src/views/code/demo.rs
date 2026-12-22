//! Учебные сцены вкладки для снимков: длинная переписка, ход в работе, план, панели.
//!
//! События хода идут через тот же обработчик, что и настоящие, поэтому на снимке — то,
//! что увидит пользователь. Сцены создают сессии и папку проекта, так что запускать их
//! можно только с отдельной папкой в `BFLINK_HOME`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bflink_code::agent::{AgentEvent, AgentOutcome};
use bflink_code::extensibility::{McpServerConfig, McpToolInfo};
use bflink_code::session::{EntryKind, FileChange, NextStepAction, NextStepBox, Session, TaskItem, TaskStatus};
use bflink_code::util::{bfcode_home, run_cmd};
use eframe::egui;

use super::{composer, on_event, on_turn_done, DockTab};
use crate::app::App;

type Scene = (&'static str, fn(&mut App));

/// Имя снимка и то, что сделать перед ним.
pub const SCENES: [Scene; 19] = [
    ("code-welcome", welcome),
    ("code-chat", chat),
    ("code-details", details),
    ("code-running", running),
    ("code-answering", answering),
    ("code-plan", plan),
    ("code-slash", |app| popup(app, "/co")),
    ("code-mention", |app| popup(app, "Сравни @main")),
    ("code-run-menu", |app| menu(app, "bfcode-run-menu")),
    ("code-agent-menu", |app| menu(app, "bfcode-agent-menu")),
    ("code-split", split),
    ("code-changes", |app| dock(app, DockTab::Diff)),
    ("code-file", file),
    ("code-terminal-out", terminal),
    ("code-git-tree", |app| dock(app, DockTab::Git)),
    ("code-tasks", |app| dock(app, DockTab::Tasks)),
    ("code-mcp", mcp),
    ("code-settings", |app| dock(app, DockTab::More)),
    ("code-wide", wide),
];

const MAIN: &str = r#"use std::path::Path;

/// Предел одной записи журнала: дальше идёт мусор из чужих модов.
const MAX_LINE: usize = 4_096;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("укажите журнал")?;
    let report = scan(Path::new(&path))?;
    for (kind, count) in report {
        println!("{kind:>12}  {count}");
    }
    Ok(())
}

fn scan(path: &Path) -> std::io::Result<Vec<(String, usize)>> {
    let text = std::fs::read_to_string(path)?;
    let mut found = std::collections::BTreeMap::new();
    for line in text.lines().filter(|l| l.len() < MAX_LINE) {
        if let Some((kind, _)) = line.split_once(": ") {
            *found.entry(kind.trim().to_string()).or_insert(0) += 1;
        }
    }
    Ok(found.into_iter().collect())
}
"#;

const ANSWER: &str = r#"Журнал теперь разбирается потоково: файл на 1,4 ГБ проходит за **6,2 с** и занимает 9 МБ памяти вместо 1,5 ГБ.

### Что изменено

- `scan` читает строки через `BufReader`, а не весь файл сразу
- длинные строки пропускаются **до** разбора, а не после
- счётчики лежат в `BTreeMap`, порядок вывода не зависит от запуска

```rust
fn scan(path: &Path) -> io::Result<Report> {
    let file = BufReader::new(File::open(path)?);
    let mut found = Report::default();
    for line in file.lines() {
        let line = line?; // битая кодировка — тоже ошибка чтения
        if line.len() < MAX_LINE {
            found.add(&line);
        }
    }
    Ok(found)
}
```

| Журнал | Размер | Было | Стало |
|:--|--:|--:|--:|
| Сервер, сутки | 1,4 ГБ | 41,0 с | 6,2 с |
| Клиент, вечер | 210 МБ | 5,8 с | 0,9 с |
| Пустая миссия | 3 МБ | 0,1 с | 0,1 с |

> Проверено на трёх журналах; сжатые `.gz` пока не читаются.

Подробности о формате — в [справке по RPT](https://community.bistudio.com/wiki/Crash_Files)."#;

const SCRIPT: &str = "Скрипт для сервера: считает живых и пишет в журнал раз в минуту.\n\n\
```sqf\n// запускать только на сервере\nif (!isServer) exitWith {};\n[] spawn {\n    while {true} do {\n        \
private _alive = {alive _x && isPlayer _x} count allUnits;\n        diag_log format [\"players: %1\", _alive];\n        \
sleep 60;\n    };\n};\n```\n\n1. Положите файл в `functions/fn_watch.sqf`\n2. Добавьте класс в `CfgFunctions`\n   \
- `file` — папка, `preInit` не нужен\n3. Проверьте строку `players:` в RPT";

fn project() -> PathBuf {
    let dir = bfcode_home().join("demo-project");
    if dir.join(".git").is_dir() {
        return dir;
    }
    for (name, text) in [
        ("src/main.rs", MAIN),
        ("src/report.rs", "//! Сводка по журналу.\n\n#[derive(Default)]\npub struct Report {\n    lines: usize,\n}\n"),
        ("tests/scan.rs", "#[test]\nfn empty_log_is_fine() {}\n"),
        ("functions/fn_watch.sqf", "if (!isServer) exitWith {};\n"),
        ("README.md", "# rpt-scan\n\nСчитает записи журнала Arma 3 по видам.\n"),
        ("Cargo.toml", "[package]\nname = \"rpt-scan\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    ] {
        let path = dir.join(name);
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(&dir));
        let _ = std::fs::write(path, text);
    }
    for args in ["init -q -b main", "add -A", "-c user.name=demo -c user.email=demo commit -q -m demo"] {
        let args: Vec<String> = args.split(' ').map(String::from).collect();
        let done = run_cmd("git", &args, Some(&dir), None, Duration::from_secs(20), None);
        // без своего репозитория следующая команда попала бы в тот, внутри которого лежит папка
        if !done.is_ok_and(|o| o.success()) {
            break;
        }
    }
    let changed = MAIN
        .replace("use std::path::Path;", "use std::fs::File;\nuse std::io::{BufRead, BufReader};\nuse std::path::Path;")
        .replace("    let text = std::fs::read_to_string(path)?;\n", "    let file = BufReader::new(File::open(path)?);\n")
        .replace("    for line in text.lines()", "    for line in file.lines().map_while(Result::ok)");
    let _ = std::fs::write(dir.join("src/main.rs"), changed);
    let _ = std::fs::write(dir.join("src/args.rs"), "pub struct Args {\n    pub path: String,\n}\n");
    dir
}

/// Сессия с этим названием: старая или только что созданная.
fn session(app: &mut App, title: &str, dir: Option<&Path>, fill: impl FnOnce(&mut Session)) -> String {
    if let Some(s) = app.code.store.sessions.iter().find(|s| s.title == title) {
        let id = s.id.clone();
        app.code.select_session(&id);
        return id;
    }
    let id = app.code.new_session(title, dir.map(Path::to_path_buf));
    if let Some(s) = app.code.store.get_mut(&id) {
        fill(s);
    }
    id
}

fn base(app: &mut App) {
    app.code.input.clear();
    app.code.note.clear();
    app.code.split_id = None;
    app.code.show_sidebar = true;
    app.code.show_inspector = false;
    app.code.settings.include_claude_files = false;
    egui::Popup::close_all(&app.tx.ctx);
}

fn welcome(app: &mut App) {
    base(app);
    for (title, group, marks) in [
        ("Починить сборку мода", "Arma 3", [true, false, false]),
        ("Баланс экономики миссии", "Arma 3", [false, true, false]),
        ("Отчёт по практике", "Документы", [false, false, true]),
        ("Таблица замеров", "Документы", [false, false, false]),
    ] {
        session(app, title, None, |s| {
            s.group = group.into();
            [s.pinned, s.unread, s.done] = marks;
            s.push(EntryKind::User, title);
        });
    }
    session(app, "Новая сессия", None, |_| {});
}

fn tool(app: &mut App, id: &str, n: u32, action: &str, arg: &str, millis: u64, ok: bool, preview: &str) {
    let mut send = |ev| on_event(app, id.to_string(), ev);
    send(AgentEvent::Step(format!("{n} · {action} {arg}")));
    send(AgentEvent::ToolStart { id: n, action: action.into(), summary: arg.into() });
    send(AgentEvent::ToolEnd { id: n, ok, millis, preview: preview.into() });
}

fn finish(app: &mut App, id: &str, text: &str, next: Option<NextStepBox>) {
    let done = AgentOutcome {
        final_text: text.into(),
        files_changed: Vec::new(),
        cancelled: false,
        needs_plan_approval: false,
        next_steps: next,
    };
    on_turn_done(app, id.to_string(), Ok(done));
}

fn ask(app: &mut App, id: &str, text: &str) {
    if let Some(s) = app.code.store.get_mut(id) {
        s.next_steps = None;
        s.push(EntryKind::User, text);
    }
}

const TITLE: &str = "Разбор журнала RPT";

fn chat(app: &mut App) {
    base(app);
    let dir = project();
    let known = app.code.store.sessions.iter().any(|s| s.title == TITLE);
    let id = session(app, TITLE, Some(&dir), |s| {
        s.group = "Arma 3".into();
        s.branch = "main".into();
    });
    if known {
        return;
    }
    ask(app, &id, "Нужен скрипт SQF, который следит за числом игроков.");
    finish(app, &id, SCRIPT, None);
    if let Some(s) = app.code.store.get_mut(&id) {
        s.push_chapter("Ускорение разбора");
    }
    ask(app, &id, "Разбор большого журнала съедает всю память. Посмотри `src/main.rs` и исправь, потом прогони тесты.");
    on_event(app, id.clone(), AgentEvent::StreamText("Сначала посмотрю, как файл читается сейчас.".into()));
    tool(app, &id, 1, "tree", ".", 40, true, "src/\n  main.rs\n  report.rs\ntests/\n  scan.rs");
    tool(app, &id, 2, "read", "src/main.rs", 12, true, MAIN);
    tool(app, &id, 3, "read", "src/report.rs", 9, true, "//! Сводка по журналу.");
    tool(app, &id, 4, "grep", "read_to_string", 31, true, "src/main.rs:18:    let text = std::fs::read_to_string(path)?;");
    on_event(app, id.clone(), AgentEvent::StreamText("Файл читается целиком. Перевожу на построчное чтение.".into()));
    tool(app, &id, 5, "edit", "src/main.rs", 18, true, "Заменено 3 строки в src/main.rs");
    let change = FileChange {
        path: "src/main.rs".into(),
        action: "edit".into(),
        diff: "@@ -18,3 +18,3 @@\n-    let text = std::fs::read_to_string(path)?;\n+    let file = BufReader::new(File::open(path)?);\n     let mut found = BTreeMap::new();".into(),
        timestamp: 0,
    };
    on_event(app, id.clone(), AgentEvent::FileChanged(change));
    tool(app, &id, 6, "test", "cargo", 8_400, false, "error[E0433]: failed to resolve: use of undeclared type `BufReader`");
    tool(app, &id, 7, "edit", "src/main.rs", 14, true, "Добавлены импорты");
    tool(app, &id, 8, "test", "cargo", 12_900, true, "test result: ok. 14 passed; 0 failed");
    on_event(app, id.clone(), AgentEvent::Context { used: 19_800, limit: 28_000 });
    let next = NextStepBox {
        summary: "Тесты проходят, правка в одном файле.".into(),
        actions: vec![
            NextStepAction { label: "Сделать коммит".into(), prompt: "!commit".into() },
            NextStepAction { label: "Добавить чтение .gz".into(), prompt: "Добавь чтение сжатых журналов".into() },
        ],
    };
    finish(app, &id, ANSWER, Some(next));
}

/// Карточки прошлого хода раскрыты.
fn details(app: &mut App) {
    chat(app);
    let id = app.code.active_id.clone();
    let Some(s) = app.code.store.get(&id) else { return };
    let steps: Vec<u64> =
        s.entries.iter().filter(|e| e.kind == EntryKind::Step).map(|e| super::feed::key(("tool", &e.id))).collect();
    app.code.look.open.extend(steps);
    // раскрыта и группа чтений: она начинается с первой своей записи
    if let Some(first) = s.entries.iter().find(|e| e.kind == EntryKind::Step) {
        app.code.look.open.insert(super::feed::key(("group", &first.id)));
    }
    app.code.jump_to_entry = s.entries.iter().position(|e| e.kind == EntryKind::Chapter);
}

fn start(app: &mut App) -> String {
    chat(app);
    app.code.look.open.clear();
    let id = app.code.active_id.clone();
    if let Some(t) = app.code.threads.get_mut(&id) {
        t.feed.to_end();
    }
    if !app.code.is_busy(&id) {
        ask(app, &id, "Добавь чтение сжатых журналов.");
        let dir = app.code.active_working_dir();
        app.code.busy_flags.insert(id.clone(), super::Busy::new(dir));
        app.code.live.insert(id.clone(), super::live::Live::default());
        let tasks = [("Найти место чтения", TaskStatus::Done), ("Подключить распаковку", TaskStatus::InProgress), ("Тест на сжатый журнал", TaskStatus::Pending)];
        let tasks = tasks.map(|(t, status)| TaskItem { title: t.into(), status }).into();
        on_event(app, id.clone(), AgentEvent::Tasks(tasks));
        tool(app, &id, 1, "read", "src/main.rs", 11, true, MAIN);
        tool(app, &id, 2, "read", "Cargo.toml", 7, true, "[package]");
    }
    id
}

fn running(app: &mut App) {
    let id = start(app);
    on_event(app, id.clone(), AgentEvent::StreamText("Проверю, что сборка с распаковкой проходит.".into()));
    on_event(app, id.clone(), AgentEvent::Step("3 · shell cargo check --offline".into()));
    let call = AgentEvent::ToolStart { id: 3, action: "shell".into(), summary: "cargo check --offline".into() };
    on_event(app, id, call);
}

fn answering(app: &mut App) {
    let id = start(app);
    on_event(app, id.clone(), AgentEvent::ToolEnd { id: 3, ok: true, millis: 5_300, preview: "Finished dev".into() });
    let text = "Сжатые журналы читаются тем же кодом: по расширению `.gz` выбирается распаковщик.\n\n\
                ```rust\nfn open(path: &Path) -> io::Result<Box<dyn BufRead>> {\n    let file = File::open(path)?;\n    \
                Ok(match path.extension().and_then(|e| e.to_str()) {\n        Some(\"gz\") => Box::new(";
    on_event(app, id.clone(), AgentEvent::StreamText(text.into()));
    on_event(app, id, AgentEvent::Context { used: 25_900, limit: 28_000 });
}

fn plan(app: &mut App) {
    base(app);
    // предыдущая сцена осталась посреди хода
    let busy: Vec<String> = app.code.busy_flags.keys().cloned().collect();
    for id in busy {
        finish(app, &id, "Готово: `.gz` читаются, тест добавлен.", None);
    }
    let dir = project();
    let id = session(app, "Перенос экономики на сервер", Some(&dir), |s| {
        s.group = "Arma 3".into();
        s.agent_profile = Some("planner".into());
        s.permission_mode = bflink_code::session::PermissionMode::Plan;
        s.push(EntryKind::User, "Составь план: деньги игроков должны считаться только на сервере.");
        s.push(EntryKind::Assistant, "План готов. Правки начнутся после утверждения.");
    });
    if let Some(s) = app.code.store.get_mut(&id) {
        s.suggested_branch = Some("bfcode/server-economy".into());
        s.pending_plan = Some(
            "1. Найти все `setVariable [\"money\", …]` на клиенте\n2. Перенести расчёт в `fn_pay.sqf` и вызывать через `remoteExecCall`\n\
             3. Проверять отправителя по `remoteExecutedOwner`\n4. Прогнать миссию с двумя клиентами\n\n**Риск:** старые сохранения хранят деньги в профиле игрока."
                .into(),
        );
    }
}

fn popup(app: &mut App, text: &str) {
    chat(app);
    composer::fill(app, text.into());
}

fn menu(app: &mut App, id: &'static str) {
    chat(app);
    egui::Popup::open_id(&app.tx.ctx, egui::Id::unique(id));
}

fn split(app: &mut App) {
    chat(app);
    app.code.show_sidebar = false;
    app.code.split_id =
        app.code.store.sessions.iter().find(|s| s.title.starts_with("Перенос")).map(|s| s.id.clone());
}

fn dock(app: &mut App, tab: DockTab) {
    chat(app);
    app.code.open_dock(tab);
}

fn file(app: &mut App) {
    dock(app, DockTab::Files);
    let path = project().join("src/main.rs");
    app.code.file_goto_line = "19".into();
    super::inspector::open_file_preview(app, "src/main.rs", &path);
    app.code.preview.goto = Some(19);
}

fn terminal(app: &mut App) {
    dock(app, DockTab::Terminal);
    if let Some(t) = app.code.terminals.first_mut() {
        t.output = "> cargo test --offline\n   Compiling rpt-scan v0.1.0\nrunning 14 tests\ntest empty_log_is_fine ... ok\n\
                    test broken_encoding_is_an_error ... ok\ntest result: ok. 14 passed; 0 failed\n[exit=0]\n"
            .into();
    }
}

fn mcp(app: &mut App) {
    dock(app, DockTab::Extensions);
    let ctx = app.tx.ctx.clone();
    super::extensions::open_mcp(&ctx);
    let server = |name: &str, line: &str, about: &str| McpServerConfig {
        description: about.into(),
        ..McpServerConfig::from_line(name, line)
    };
    app.code.mcp.servers = vec![
        McpServerConfig {
            trusted: true,
            confirm: vec!["apply_approved".into()],
            ..server("arma3", "python run_server.py", "Журналы RPT, команды SQF, классы модов, правка миссий")
        },
        server("docs", "http://127.0.0.1:9010/mcp", ""),
        McpServerConfig { project: true, ..server("project-db", "node tools/db.js", "") },
    ];
    let tool = |name: &str, about: &str, read_only| McpToolInfo {
        server: "arma3".into(),
        name: name.into(),
        description: about.into(),
        read_only,
        ..McpToolInfo::default()
    };
    let tools = vec![
        tool("read_rpt", "Ошибки из журнала игры", true),
        tool("lookup_command", "Справка по команде SQF", true),
        tool("propose_edit", "Предложить правку миссии", false),
        tool("apply_approved", "Применить одобренную правку", false),
    ];
    app.code.mcp_tools.insert("arma3".into(), tools);
    app.code.mcp_state.insert("arma3".into(), super::extensions::McpState::Ready);
    let error = "MCP docs: сервер не ответил за 20 с".to_string();
    app.code.mcp_state.insert("docs".into(), super::extensions::McpState::Failed(error));
}

/// Обе панели свёрнуты, лента посередине.
fn wide(app: &mut App) {
    chat(app);
    app.code.show_sidebar = false;
}
