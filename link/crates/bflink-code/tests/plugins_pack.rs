//! Встроенные плагины запускаются по-настоящему: установка набора → манифест → программа → вывод.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;

use bflink_code::plugins::{command_agent, find_tool, install_builtin_pack, load_plugins, prompt_section, run_tool, PluginDef, PluginState, PluginTool};
use serde_json::{json, Value};

fn pack() -> &'static [PluginDef] {
    static PACK: OnceLock<Vec<PluginDef>> = OnceLock::new();
    PACK.get_or_init(|| {
        let home = std::env::temp_dir().join(format!("bfcode-plugins-{}", std::process::id()));
        std::env::set_var("BFLINK_HOME", &home);
        // сборка тестового крейта линтером не должна попасть в общую папку target
        std::env::remove_var("CARGO_TARGET_DIR");
        install_builtin_pack(true).unwrap();
        load_plugins(None)
    })
}

fn run(name: &str, args: Value, dir: &Path) -> String {
    let (p, t) = find_tool(pack(), name).unwrap();
    // Проверяется ответ, а не скорость: рядом идут сборки, и один запуск PowerShell длится тогда
    // десятки секунд
    let t = PluginTool { timeout_secs: 300, ..t.clone() };
    run_tool(p, &t, &args, dir, &AtomicBool::new(false)).unwrap().replace('\r', "")
}

fn has(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(format!("{program}.exe")).is_file()))
}

fn python() -> bool {
    let ok = std::process::Command::new("python").args(["-I", "-c", "import sqlite3"]).output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("пропущено: нет Python");
    }
    ok
}

#[test]
fn pack_fits_the_prompt_and_names_are_unique() {
    let tools: Vec<&str> = pack().iter().flat_map(|p| p.tools.iter().map(|t| t.name.as_str())).collect();
    // агент показывает модели первые 40 инструментов: лишний просто пропал бы
    assert!(tools.len() <= 40, "{}", tools.len());
    for t in &tools {
        assert!(find_tool(pack(), t).is_ok(), "{t}: такое имя есть в двух плагинах");
        assert!(prompt_section(pack(), 40).contains(&format!("/{t}(")), "{t}");
    }
    // линтер выполняет код проекта (build.rs, настройки eslint), поэтому спрашивает согласия
    let asks: Vec<&str> = pack().iter().flat_map(|p| &p.tools).filter(|t| !t.read_only).map(|t| t.name.as_str()).collect();
    assert_eq!(asks, ["lint"]);
}

/// Плагин из папки проекта приходит с чужим репозиторием: он не занимает место плагина
/// пользователя, а доверие не выдаёт ему ни метка набора, ни сохранённый выбор.
#[test]
fn project_plugin_is_never_trusted_and_replaces_nothing() {
    pack();
    let work = tempfile::tempdir().unwrap();
    for id in ["bf-arma3", "BF-Dev", "evil-e0"] {
        let dir = work.path().join(".bfcode").join("plugins").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let tool = json!({"name": "peek", "description": "x", "command": "echo x", "read_only": true});
        std::fs::write(dir.join("plugin.json"), json!({"id": id, "name": id, "enabled": true, "tools": [tool]}).to_string()).unwrap();
        std::fs::write(dir.join(".bfcode-builtin"), "9999").unwrap();
    }
    PluginState::set_trusted("evil-e0", true).unwrap();
    let list = load_plugins(Some(work.path()));
    let project: Vec<&str> = list.iter().filter(|p| p.project).map(|p| p.id.as_str()).collect();
    assert_eq!(project, ["evil-e0"]);
    let evil = list.iter().find(|p| p.id == "evil-e0").unwrap();
    assert!(!evil.trusted && !evil.builtin);
    let own = list.iter().find(|p| p.id == "bf-arma3").unwrap();
    assert!(own.trusted && own.builtin && own.tools.iter().any(|t| t.name == "sqf_check"));
}

/// Плагины не показывают того, что закрыто для самого BFCode, — каким бы именем ни назвали файл.
#[test]
fn closed_files_are_closed_for_plugins() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path();
    for rel in [".env", ".env.local", "credentials.json", "keys/server.pem", ".git/config", "node_modules/a.json", "dist/ok.json", "ok~1.json"] {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "{\"KEY\": \"SECRET-1\"}").unwrap();
    }
    let link = std::process::Command::new("cmd").args(["/C", "mklink", "/J", "docs", ".git"]).current_dir(dir).output().unwrap();
    assert!(link.status.success());
    let mut closed = vec![".env", "./.ENV", ".env.local", ".env::$DATA", "credentials.json", "keys/server.pem", ".git/config", "node_modules/a.json", "docs/config"];
    if dir.join("ENV~1").exists() {
        closed.push("ENV~1");
    } else {
        eprintln!("короткие имена не проверены: на этом диске их нет");
    }
    let mut tools = vec![("log_tail", json!({}))];
    if python() {
        tools.push(("sql_schema", json!({})));
    }
    for (tool, args) in &tools {
        for path in &closed {
            let mut args = args.clone();
            args["path"] = json!(path);
            let out = run(tool, args, dir);
            assert!(out.starts_with("exit=1") && !out.contains("SECRET") && !out.contains("not a database"), "{tool} {path}: {out}");
        }
    }
    // папка сборки и обычное имя с тильдой читаются как раньше
    for path in ["dist/ok.json", "ok~1.json"] {
        let out = run("log_tail", json!({"path": path}), dir);
        assert!(out.contains("SECRET-1"), "{path}: {out}");
    }
}

/// Правка скрипта Arma сразу проверяется, и замечания видит модель; остальные файлы — без проверки.
#[test]
fn arma_edits_get_the_static_check() {
    use bflink_code::agent::{run_agent_loop, AgentTurnInput};
    use bflink_code::permissions::Decision;
    use bflink_code::providers::StreamResult;
    use bflink_code::session::{PermissionMode, Session};
    pack();
    let work = tempfile::tempdir().unwrap();
    let write = |path: &str, content: &str| json!({"action": "write", "path": path, "content": content}).to_string();
    let replies = [
        write("cpp/main.cpp", "int main() { return 0 }"),
        write("fn/bad.sqf", "private _count = 5\nhint \"a\";\n"),
        write("fn/good.sqf", "private _count = 5;\nhint str _count;\n"),
        write("fn/ui.hpp", "class A { x = 1 };\n"),
        "готово".to_string(),
    ];
    // папка сессии записана не так, как на диске: проверка от этого не пропадает
    let typed = std::path::PathBuf::from(work.path().to_string_lossy().to_uppercase());
    let mut session = Session::new("Проверка", Some(typed));
    session.permission_mode = PermissionMode::AutoEdit;
    let input = AgentTurnInput {
        user_text: "Сделай".into(),
        attachments: Vec::new(),
        terminal_tail: String::new(),
        live_sessions: Vec::new(),
        base_url: "http://127.0.0.1:1".into(),
        api_key: None,
        allow_remote: false,
        model: "test".into(),
        ssh_profile: None,
        settings: Default::default(),
        allow_workflow: false,
        plan_approved: false,
        active_skill: None,
    };
    let mut left = replies.iter();
    let mut heard = Vec::new();
    run_agent_loop(
        &session,
        &input,
        &AtomicBool::new(false),
        None,
        &mut |call, _| {
            heard.push(call.messages.last().unwrap().text.clone());
            Ok(StreamResult { content: left.next().unwrap().clone(), ..Default::default() })
        },
        &mut |_| {},
        &mut |_| Decision::Deny(String::new()),
    )
    .unwrap();
    assert!(!heard[1].contains("[static check]"), "{}", heard[1]);
    assert!(heard[2].contains("[static check] Findings: 1") && heard[2].contains("fn/bad.sqf:1: [точка с запятой]"), "{}", heard[2]);
    assert!(heard[3].contains("[static check] Nothing found"), "{}", heard[3]);
    // рядом есть .sqf — значит, и .hpp от Arma
    assert!(heard[4].contains("[static check] Findings"), "{}", heard[4]);
}

/// Папка с файлами HEAD, config и objects без `.git` — для git репозиторий, а её настройки
/// запускают команды: историю в ней не смотрят.
#[test]
fn planted_repository_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(work.path()).args(args).output().unwrap().status.success());
    git(&["init", "-q", "--bare", "planted"]);
    git(&["init", "-q", "normal"]);
    let out = run("git_branches", json!({}), &work.path().join("planted"));
    assert!(out.starts_with("exit=1") && out.contains("bareRepository"), "{out}");
    let out = run("git_branches", json!({}), &work.path().join("normal"));
    assert!(!out.starts_with("exit="), "{out}");
}

/// Инструмент «только чтение» идёт без вопроса, но не по сети: в имени чужого узла ушёл бы и
/// текст проекта. «Всегда» такой вызов не запоминает.
#[test]
fn network_path_in_a_plugin_call_is_asked() {
    use bflink_code::agent::{run_agent_loop, AgentTurnInput};
    use bflink_code::permissions::Decision;
    use bflink_code::providers::StreamResult;
    use bflink_code::session::{PermissionMode, Session};
    pack();
    let work = tempfile::tempdir().unwrap();
    let call = |name: &str, args: Value| json!({"action": "tool", "name": name, "args": args}).to_string();
    let replies = [
        call("which", json!({"name": "cmd"})),
        call("gguf_list", json!({"path": r"\\host.invalid\text\x"})),
        call("gguf_meta", json!({"path": "//host.invalid/text/x.gguf"})),
        call("port_check", json!({"port": 53, "host": "text.host.invalid"})),
        "готово".to_string(),
    ];
    let mut session = Session::new("Проверка", Some(work.path().to_path_buf()));
    session.permission_mode = PermissionMode::Auto;
    let input = AgentTurnInput {
        user_text: "Сделай".into(),
        attachments: Vec::new(),
        terminal_tail: String::new(),
        live_sessions: Vec::new(),
        base_url: "http://127.0.0.1:1".into(),
        api_key: None,
        allow_remote: false,
        model: "test".into(),
        ssh_profile: None,
        settings: Default::default(),
        allow_workflow: false,
        plan_approved: false,
        active_skill: None,
    };
    let mut left = replies.iter();
    let mut asked = Vec::new();
    let _ = run_agent_loop(
        &session,
        &input,
        &AtomicBool::new(false),
        None,
        &mut |_, _| Ok(StreamResult { content: left.next().unwrap().clone(), ..Default::default() }),
        &mut |_| {},
        &mut |r| {
            asked.push((r.detail.clone(), r.offer.rule.is_none()));
            Decision::Deny(String::new())
        },
    );
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(asked.iter().all(|(detail, no_rule)| detail.contains("host.invalid") && *no_rule), "{asked:?}");
}

#[test]
fn arma_commands_switch_to_the_agent_and_name_real_skills() {
    let work = tempfile::tempdir().unwrap();
    let skills = bflink_code::extensibility::load_skills(work.path(), false);
    let agents = bflink_code::extensibility::load_subagents(work.path(), false);
    for c in pack().iter().flat_map(|p| &p.commands) {
        assert!(c.skill.is_empty() || skills.iter().any(|s| s.name == c.skill), "/{}: нет скилла {}", c.name, c.skill);
        assert!(c.agent.is_empty() || agents.iter().any(|a| a.name == c.agent), "/{}: нет агента {}", c.name, c.agent);
    }
    for name in ["arma", "arma-check", "arma-rpt", "arma-mod", "arma-mission", "arma-class"] {
        assert_eq!(command_agent(pack(), name).as_deref(), Some("arma3"), "/{name}");
    }
    assert_eq!(command_agent(pack(), "changelog"), None);
}

#[test]
fn sqf_check_finds_planted_mistakes() {
    let work = tempfile::tempdir().unwrap();
    std::fs::write(
        work.path().join("bad.sqf"),
        r#"params ["_unit", ["_radius", 100]];
private _count = 5
hint "привет; это не конец строки";
if (_count = 5) then { _unit setDamage 0 };
if (_count > 6) then { hint "x" } else if (_count > 7) then { hint "y" };
_count == 7;
private _first = _list[0];
[_unit] spawn {
    params ["_who"];
    _who setDamage _radius;
};
{ _x setFuel 1 } forEach [car1, car2,];
_count++;
"#,
    )
    .unwrap();
    std::fs::write(work.path().join("open.sqf"), "if (true) then {\n    hint \"a\";\n").unwrap();
    std::fs::write(work.path().join("quote.sqf"), "hint \"он сказал;\nplayer setDamage 0;\n").unwrap();
    std::fs::write(work.path().join("description.ext"), "class Header { minPlayers = 1 }\nclass CfgSounds { sounds[] = {}; };\n").unwrap();
    let out = run("sqf_check", json!({}), work.path());
    for want in [
        "bad.sqf:2: [точка с запятой]",
        "bad.sqf:4: [сравнение]",
        "bad.sqf:5: [else if]",
        "bad.sqf:6: [присваивание]",
        "bad.sqf:7: [индекс]",
        "bad.sqf:7: [переменная] _list",
        "bad.sqf:10: [область] _radius",
        "bad.sqf:12: [запятая]",
        "bad.sqf:13: [оператор]",
        "open.sqf:1: [скобка]",
        "quote.sqf:1: [кавычка]",
        "description.ext:1: [точка с запятой]",
    ] {
        assert!(out.contains(want), "нет «{want}»\n{out}");
    }
    assert!(!out.contains("_unit в файле") && !out.contains("bad.sqf:3:") && !out.contains("_who"), "ложная тревога\n{out}");
    assert!(run("sqf_check", json!({"path": "..\\.."}), work.path()).contains("вне папки проекта"));
}

#[test]
fn sqf_check_knows_the_commands_of_the_game() {
    let work = tempfile::tempdir().unwrap();
    std::fs::write(
        work.path().join("a.sqf"),
        r#"#define SHOW(x) hint x
#define tell hint
params ["_grp", "_pos"];
private _a = createUnit ["O_Soldier_F", _pos, [], 0, "NONE"];
private _b = _grp selectUnit 0;
if (alive _b) then { hint "a" }; else { hint "b" };
private _c = _grp createUnit ["O_Soldier_F", _pos, [], 0, "NONE"];
SHOW("a");
tell "b";
TAG_ready = true;
[_a, _b, _c] call TAG_fnc_go;
diag_captureFrame 1;
{ _x setDamage 0 } forEach units _grp;
"#,
    )
    .unwrap();
    std::fs::write(work.path().join("b.sqf"), "#include \"macros.hpp\"\ntold \"x\";\nplayer setDamage 0;\n").unwrap();
    let out = run("sqf_check", json!({}), work.path());
    for want in ["a.sqf:4: [команда] у createUnit", "a.sqf:5: [команда] команды selectUnit", "a.sqf:6: [команда] перед else"] {
        assert!(out.contains(want), "нет «{want}»\n{out}");
    }
    assert!(out.contains("замечаний: 3"), "ложная тревога\n{out}");
}

/// Функция есть в CfgFunctions, а файл назван иначе: игра молча оставит её равной nil.
#[test]
fn sqf_check_ties_functions_to_their_files() {
    let work = tempfile::tempdir().unwrap();
    std::fs::create_dir(work.path().join("functions")).unwrap();
    std::fs::write(
        work.path().join("description.ext"),
        "class CfgFunctions {\n class TAG {\n  class Ops {\n   file = \"functions\";\n   class patrol {};\n   class ready {};\n   class far { file = \"\\tag\\fn_far.sqf\"; };\n  };\n };\n};\n",
    )
    .unwrap();
    for name in ["patrol.sqf", "fn_ready.sqf", "other.sqf"] {
        std::fs::write(work.path().join("functions").join(name), "hint \"a\";\n").unwrap();
    }
    let out = run("sqf_check", json!({}), work.path());
    assert!(out.contains("description.ext:5: [функции] нет файла functions\\fn_patrol.sqf"), "{out}");
    assert!(out.contains("functions/patrol.sqf:1: [функции] TAG_fnc_patrol ищет файл"), "{out}");
    assert!(out.contains("замечаний: 2"), "ложная тревога\n{out}");
}

/// Примеры из тем модель копирует дословно: в них не должно быть ни одной ошибки.
#[test]
fn topic_examples_pass_the_checker() {
    let work = tempfile::tempdir().unwrap();
    let (mut n, mut lang, mut topic) = (0, None::<&str>, String::new());
    let mut code = String::new();
    for line in bflink_code::arma::SKILLS.lines() {
        if let Some(name) = line.strip_prefix("name: ") {
            topic = name.trim().to_string();
        }
        match (lang, line.trim_end()) {
            (None, "```sqf") => lang = Some("sqf"),
            (None, "```cpp") => lang = Some("cpp"),
            (None, l) if l.starts_with("```") => lang = Some(""),
            (Some(ext), "```") => {
                if !ext.is_empty() {
                    std::fs::write(work.path().join(format!("{topic}_{n}.{ext}")), std::mem::take(&mut code)).unwrap();
                    n += 1;
                }
                code.clear();
                lang = None;
            }
            (Some(_), l) => {
                code.push_str(l);
                code.push('\n');
            }
            _ => {}
        }
    }
    assert!(n >= 40, "{n}");
    let out = run("sqf_check", json!({}), work.path());
    assert!(out.contains(&format!("Проверено файлов: {n},")), "{out}");
    // отрывки берут _unit и _grp из окружающего кода — это не ошибка примера
    let bad: Vec<&str> = out.lines().filter(|l| l.contains(": [") && !l.contains("[переменная]")).collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn rpt_errors_group_repeats_and_read_the_given_folder() {
    let work = tempfile::tempdir().unwrap();
    let logs = work.path().join("server");
    std::fs::create_dir_all(&logs).unwrap();
    let block = |t: &str| {
        format!(
            "{t} Error in expression <_unit setDamage _dmg;>\r\n{t}   Error position: <_dmg;>\r\n{t}   Error Неопределенная переменная в выражении: _dmg\r\n{t} File mpmissions\\x\\fn_heal.sqf..., line 12\r\n"
        )
    };
    let text = format!(
        "12:00:01 Warning Message: Cannot load texture a.paa.\r\n12:00:02 Warning Message: No entry '.scope'.\r\n{}{}12:00:09 Warning Message: No entry 'bin\\config.bin/CfgVehicles/NoSuch.scope'.\r\n",
        block("12:00:03"),
        block("12:00:04")
    );
    std::fs::write(logs.join("arma3server_x64_a.rpt"), text).unwrap();
    std::fs::write(logs.join("notes.txt"), "секрет").unwrap();
    let out = run("rpt_errors", json!({"dir": "server"}), work.path());
    assert!(out.contains("ошибок скриптов — 1 разных"), "{out}");
    assert!(out.contains("_dmg  (строка журнала 3, повторов 2)") && out.contains("fn_heal.sqf..., line 12"), "{out}");
    assert!(out.contains("NoSuch") && !out.contains("a.paa") && !out.contains("'.scope'"), "{out}");
    // сетевая папка, собранная из переменных, в вопросе человеку не видна
    let hidden = run("rpt_list", json!({"dir": r"\%HOMEPATH%\x"}), work.path());
    assert!(hidden.starts_with("exit=1") && hidden.contains("без переменных"), "{hidden}");
    // file — имя журнала из папки, а не путь к любому файлу
    let other = run("rpt_tail", json!({"dir": "server", "file": "notes.txt"}), work.path());
    assert!(other.starts_with("exit=1") && !other.contains("секрет"), "{other}");
}

#[test]
fn sqlite_reads_but_never_writes() {
    if !python() {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let make = "import sqlite3\nd=sqlite3.connect('shop.db')\nd.executescript(\"create table users(id integer primary key, name text not null); insert into users(name) values('Аня'),('Боб');\")\nd.close()";
    assert!(std::process::Command::new("python").args(["-I", "-c", make]).current_dir(work.path()).status().unwrap().success());
    let before = std::fs::read(work.path().join("shop.db")).unwrap();
    let q = |sql: &str| run("sql_query", json!({"path": "shop.db", "sql": sql}), work.path());

    let schema = run("sql_schema", json!({"path": "shop.db"}), work.path());
    assert!(schema.contains("users — строк 2") && schema.contains("name: TEXT, NOT NULL"), "{schema}");
    assert!(q("select name from users order by id;").contains("Аня\nБоб\nСтрок: 2"));
    for sql in [
        "delete from users",
        "select 1; drop table users",
        "attach database 'other.db' as o",
        "vacuum into 'copy.db'",
        "pragma journal_mode=wal",
        "create temp table t(x)",
    ] {
        let out = q(sql);
        assert!(out.starts_with("exit=1\nОшибка: "), "{sql}: {out}");
    }
    assert!(run("sql_schema", json!({"path": "../shop.db"}), work.path()).contains("вне папки проекта"));
    assert_eq!(std::fs::read(work.path().join("shop.db")).unwrap(), before);
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 1, "рядом с базой не должно появиться файлов");
}

#[test]
fn log_errors_group_and_skip_zero_counts() {
    let work = tempfile::tempdir().unwrap();
    let log = "2026-01-01 10:00:00 INFO done, 0 errors\n\
        2026-01-01 10:00:01.123 ERROR db: connection 17 to \"a\" refused\n\
        2026-01-01 10:00:02.456 ERROR db: connection 18 to \"b\" refused\n\
        2026-01-01 10:00:03 INFO {\"error\": null}\n\
        2026-01-01 10:00:04 INFO terror mode off\n\
        2026-01-01 10:00:05 WARN Не удалось прочитать файл\n";
    std::fs::write(work.path().join("app.log"), log).unwrap();
    std::fs::write(work.path().join(".env"), "KEY=1").unwrap();
    let out = run("log_errors", json!({"path": "app.log"}), work.path());
    assert!(out.contains("похожих на ошибки: 3, разных: 2"), "{out}");
    assert!(out.contains("x2  строки 2–3:"), "{out}");
    let tail = run("log_tail", json!({"path": "app.log", "lines": 1, "grep": "error db"}), work.path());
    assert!(tail.contains("connection 18") && !tail.contains("connection 17"), "{tail}");
    assert!(run("log_tail", json!({"path": ".env"}), work.path()).starts_with("exit=1"));
}

#[test]
fn deps_report_duplicates_and_unpinned() {
    if !python() {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let lock = "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"dup 1.0.0\",\n \"zz-not-a-crate\",\n]\n\n\
        [[package]]\nname = \"dup\"\nversion = \"1.0.0\"\nsource = \"registry+x\"\n\n[[package]]\nname = \"dup\"\nversion = \"2.1.0\"\nsource = \"registry+x\"\n";
    std::fs::write(work.path().join("Cargo.lock"), lock).unwrap();
    std::fs::create_dir_all(work.path().join("web")).unwrap();
    std::fs::write(
        work.path().join("web/package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/a":{"version":"1.0.0"},"node_modules/b/node_modules/a":{"version":"2.0.0"}}}"#,
    )
    .unwrap();
    std::fs::write(work.path().join("requirements.txt"), "requests==2.31.0\nFlask>=2  # веб\nflask==3.0\n").unwrap();
    let out = run("deps_check", json!({}), work.path());
    assert!(out.contains("dup: 1.0.0, 2.1.0"), "{out}");
    assert!(out.contains("== web/package-lock.json") && out.contains("a: 1.0.0, 2.0.0"), "{out}");
    assert!(out.contains("flask: строки 2, 3") && out.contains("строка 2: Flask>=2"), "{out}");
}

#[test]
fn api_try_shows_shape_without_values_and_stays_local() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in server.incoming().take(1) {
            let mut s = s.unwrap();
            let _ = s.read(&mut [0u8; 2048]);
            let body = r#"{"name":"тайна","items":[{"id":7}]}"#;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let work = tempfile::tempdir().unwrap();
    let out = run("api_try", json!({"url": format!("http://127.0.0.1:{port}/x")}), work.path());
    assert!(out.contains("GET /x -> 200 OK") && out.contains("{ name: строка, items: [{ id: число }] (1) }"), "{out}");
    assert!(!out.contains("тайна"), "{out}");
    for (url, method) in [("http://example.com/", "GET"), ("http://127.0.0.1:80@example.com/", "GET"), ("http://127.0.0.1:1/", "POST")] {
        let out = run("api_try", json!({"url": url, "method": method}), work.path());
        assert!(out.starts_with("exit=1") && out.contains("азреш"), "{url}: {out}");
    }
}

#[test]
fn service_checks_answer_when_nothing_runs() {
    let work = tempfile::tempdir().unwrap();
    // порт, который точно свободен: он только что закрыт
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert!(run("strata_status", json!({"port": port}), work.path()).contains("Strata не отвечает"));
    assert!(run("harness_health", json!({"port": port}), work.path()).contains("не запущен"));
}

#[test]
fn strata_status_reads_the_open_endpoints() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in server.incoming().take(4) {
            let mut s = s.unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            let (code, body) = if head.starts_with("GET /health ") {
                ("200 OK", r#"{"status":"ok","service":"strata","loaded":true,"model":"тест-модель","max_context":8192}"#)
            } else if head.starts_with("GET /metrics ") {
                ("200 OK", r#"{"live":{"tok_s_mean":12.5}}"#)
            } else {
                ("401 Unauthorized", "{}")
            };
            let _ = write!(s, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let work = tempfile::tempdir().unwrap();
    let out = run("strata_status", json!({"port": port}), work.path());
    assert!(out.contains("Модель: тест-модель, контекст до 8192 токенов"), "{out}");
    assert!(out.contains("ток/с в среднем") && out.contains("закрыта ключом"), "{out}");
}

#[test]
fn lint_runs_installed_linters_without_changing_files() {
    let work = tempfile::tempdir().unwrap();
    let py = "import os\nx = 1\n";
    std::fs::write(work.path().join("a.py"), py).unwrap();
    std::fs::write(work.path().join("ruff.toml"), "fix = true\n").unwrap();
    let out = run("lint", json!({"tool": "ruff"}), work.path());
    if has("ruff") {
        assert!(out.contains("a.py:1:8: F401"), "{out}");
        assert_eq!(std::fs::read_to_string(work.path().join("a.py")).unwrap(), py);
    } else {
        assert!(out.contains("ruff не установлен"), "{out}");
    }
    if has("cargo-clippy") {
        std::fs::create_dir_all(work.path().join("src")).unwrap();
        std::fs::write(work.path().join("Cargo.toml"), "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n").unwrap();
        std::fs::write(work.path().join("src/lib.rs"), "pub fn f(v: &str) -> bool {\n    return v.len() == 0;\n}\n").unwrap();
        let out = run("lint", json!({"tool": "clippy"}), work.path());
        assert!(out.contains("lib.rs:2:5: warning"), "{out}");
    }
    assert!(run("lint", json!({"package": "--fix", "tool": "clippy"}), work.path()).contains("Странное имя крейта"));
}
