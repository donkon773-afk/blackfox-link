//! `bf-apps` — программы BlackFox из командной строки: что запущено, открыть, описать.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use bf_apps::discover::{self, Hints, Outcome, Sources};
use bf_apps::launch::why;
use bf_apps::manifest::Policy;
use bf_apps::{AppState, LaunchError, Loaded, Manifest, Snapshot, Status, apps_dir, load_dir, mcp, probe, refusal};
use bflink_i18n::{tr, trs};
use serde_json::{Value, json};

const USAGE: &str = "bf-apps — программы BlackFox на этом ПК\n\n\
    bf-apps list                 программы и их состояние\n\
    bf-apps status ID            состояние одной программы\n\
    bf-apps launch ID [--yes]    открыть программу; --yes — ответ «да» на вопрос\n\
    bf-apps init [--dry-run]     найти программы и записать недостающие манифесты\n\
    \x20    [--app ID=ПУТЬ]...      указать программу самому\n\
    \x20    [--arma3 ПУТЬ]          run_server.py сервера Arma 3 MCP\n\
    bf-apps mcp                  команды для подключения MCP-серверов к BF-Code\n\n\
    --json                       ответ для программ\n\n\
    Манифесты: %APPDATA%\\BlackFox\\ecosystem\\apps, другая папка ecosystem — в BLACKFOX_ECOSYSTEM.\n\
    Готовые манифесты команда init не меняет.";

struct Args {
    cmd: String,
    id: String,
    json: bool,
    yes: bool,
    dry_run: bool,
    hints: Hints,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        cmd: String::new(),
        id: String::new(),
        json: false,
        yes: false,
        dry_run: false,
        hints: Hints::default(),
    };
    let mut it = args;
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| trs(format!("{arg}: нужно значение")));
        match arg.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--json" => a.json = true,
            "--yes" => a.yes = true,
            "--dry-run" => a.dry_run = true,
            "--arma3" => a.hints.arma3_mcp = Some(PathBuf::from(value()?)),
            "--app" => {
                let v = value()?;
                let (id, path) = v.split_once('=').ok_or(tr("--app: нужно ID=ПУТЬ"))?;
                a.hints.apps.push((id.into(), path.into()));
            }
            s if s.starts_with('-') => return Err(trs(format!("неизвестный ключ {s}"))),
            _ if a.cmd.is_empty() => a.cmd = arg,
            _ if a.id.is_empty() => a.id = arg,
            _ => return Err(tr("лишний аргумент").into()),
        }
    }
    match (a.cmd.as_str(), a.id.is_empty()) {
        ("list" | "init" | "mcp", true) | ("status" | "launch", false) => Ok(a),
        ("status" | "launch", true) => Err(tr("укажите ID программы из списка bf-apps list").into()),
        _ => Err(String::new()),
    }
}

fn state_text(st: &Status) -> &'static str {
    match st.state {
        AppState::Running => tr("работает"),
        AppState::Stopped => tr("не запущена"),
        AppState::Foreign => tr("занято другой программой"),
        AppState::Missing => tr("не найдена"),
    }
}

/// Те же поля, что отдаёт `GET /api/apps` в Multi-Harness.
fn describe(m: &Manifest, st: &Status) -> Value {
    let no = refusal(m, st);
    json!({
        "id": m.id, "title": m.title, "about": m.about_text(), "color": m.color, "glyph": m.glyph,
        "state": st.state, "pid": st.pid, "port": st.port, "process": st.name, "health": st.health,
        "protected": m.protected, "policy": m.launch.policy, "agent": m.launch.agent,
        "can_launch": no.is_none(), "refusal": no, "reason": no.map(|r| why(r, st)).unwrap_or_default(),
    })
}

fn show(m: &Manifest, st: &Status) -> String {
    let mut line = format!("{:<14} {:<16} {}", m.id, m.title, state_text(st));
    if let Some(port) = st.port {
        line += &format!(", {} {port}", tr("порт"));
    }
    if let Some(pid) = st.pid {
        line += &format!(", PID {pid}");
    }
    if st.health == Some(false) {
        line += &format!(", {}", tr("не отвечает"));
    }
    line
}

fn say(s: impl std::fmt::Display) {
    // закрытый канал (`bf-apps list | head`) — не ошибка
    let _ = writeln!(std::io::stdout(), "{s}");
}

fn print_json(v: &Value) {
    say(serde_json::to_string_pretty(v).unwrap_or_default());
}

fn warn_bad(loaded: &Loaded) {
    for (file, e) in &loaded.bad {
        eprintln!("{file}: {e}");
    }
}

fn list(a: &Args, loaded: &Loaded) -> Result<(), LaunchError> {
    let seen = Snapshot::take(&loaded.apps);
    let rows: Vec<(&Manifest, Status)> = loaded
        .apps
        .iter()
        .filter(|m| a.id.is_empty() || m.id == a.id)
        .map(|m| (m, probe::status(m, &seen)))
        .collect();
    if !a.id.is_empty() && rows.is_empty() {
        return Err(LaunchError::Unknown);
    }
    if a.json {
        let mut all: Vec<Value> = rows.iter().map(|(m, st)| describe(m, st)).collect();
        print_json(&if a.id.is_empty() { Value::Array(all) } else { all.remove(0) });
    } else if rows.is_empty() {
        say(tr("Программы ещё не описаны. Найти их: bf-apps init"));
    } else {
        rows.iter().for_each(|(m, st)| say(show(m, st)));
    }
    Ok(())
}

fn launch(a: &Args, loaded: &Loaded) -> Result<(), LaunchError> {
    let mut yes = a.yes;
    // вопрос — только человеку у терминала; программа обязана передать --yes явно
    if let Some(m) = loaded.apps.iter().find(|m| m.id == a.id && m.launch.policy == Policy::Confirm) {
        if !yes && !a.json && std::io::stdin().is_terminal() && refusal(m, &probe::probe(m)).is_none() {
            print!("{} {}? [y/N] ", tr("Открыть"), m.title);
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            yes = matches!(answer.trim().to_lowercase().as_str(), "y" | "yes" | "д" | "да" | "т" | "так");
        }
    }
    let pid = bf_apps::launch(&loaded.apps, &a.id, yes)?;
    if a.json {
        print_json(&json!({"id": a.id, "pid": pid}));
    } else {
        say(format!("{}: PID {pid}", tr("Программа запущена")));
    }
    Ok(())
}

fn init(a: &Args) -> Result<(), String> {
    let dir = apps_dir();
    let plans = discover::plan(&dir, &Sources::look(), &a.hints);
    let mut rows = Vec::new();
    let mut failed = String::new();
    for p in &plans {
        let (what, manifest, others) = match &p.outcome {
            Outcome::Kept => ("kept", None, vec![]),
            Outcome::NotFound => ("not_found", None, vec![]),
            Outcome::New { manifest, others } => {
                let result = if a.dry_run { Ok(PathBuf::new()) } else { discover::write(&dir, manifest) };
                match result {
                    Ok(_) => (if a.dry_run { "would_write" } else { "written" }, Some(manifest), others.clone()),
                    Err(e) => {
                        failed = format!("{}.json: {e}", p.id);
                        ("failed", None, vec![])
                    }
                }
            }
        };
        if !a.json {
            let text = match what {
                "kept" => tr("манифест уже есть"),
                "not_found" => tr("не найдена"),
                "would_write" => tr("будет записан манифест"),
                "written" => tr("манифест записан"),
                _ => tr("манифест не записан"),
            };
            say(format!("{:<14} {:<16} {text}", p.id, p.title));
            if let Some(m) = manifest.filter(|_| a.dry_run) {
                say(serde_json::to_string_pretty(m).unwrap_or_default());
            }
            for path in &others {
                say(format!("{:<31} {}: {}", "", tr("есть и другая копия"), path.display()));
            }
        }
        rows.push(json!({"id": p.id, "result": what, "manifest": manifest, "others": others}));
    }
    if a.json {
        print_json(&json!({"dir": dir, "apps": rows}));
    } else {
        say(format!("{}: {}", tr("Папка манифестов"), dir.display()));
        if plans.iter().any(|p| p.outcome == Outcome::NotFound) {
            say(tr("Не найденную программу можно запустить и повторить команду или указать: --app ID=ПУТЬ"));
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed) }
}

fn show_mcp(a: &Args, loaded: &Loaded) {
    let all = mcp::registrations(&loaded.apps);
    if a.json {
        let rows: Vec<Value> =
            all.iter().map(|r| json!({"name": r.name, "command": r.command, "note": r.note})).collect();
        return print_json(&json!(rows));
    }
    for r in &all {
        if !r.note.is_empty() {
            say(format!("# {}", r.note));
        }
        say(&r.command);
        say("");
    }
    if !all.iter().any(|r| r.name == "arma3") {
        say(format!("# arma3: {}", tr("укажите сервер в манифесте war-architect.json (поле mcp) или при создании: bf-apps init --arma3 ПУТЬ")));
    }
}

fn main() -> ExitCode {
    bflink_i18n::init();
    let a = match parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{e}\n");
            }
            eprintln!("{}", tr(USAGE));
            return ExitCode::from(2);
        }
    };
    let loaded = load_dir(&apps_dir());
    warn_bad(&loaded);
    let result = match a.cmd.as_str() {
        "list" | "status" => list(&a, &loaded),
        "launch" => launch(&a, &loaded),
        "mcp" => {
            show_mcp(&a, &loaded);
            Ok(())
        }
        _ => match init(&a) {
            Ok(()) => Ok(()),
            Err(e) => Err(LaunchError::Failed(e)),
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if a.json {
                print_json(&json!({"error": e.to_string(), "code": e.code()}));
            } else {
                eprintln!("{e}");
            }
            ExitCode::FAILURE
        }
    }
}
