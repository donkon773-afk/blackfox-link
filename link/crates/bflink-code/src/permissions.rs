//! Решения пользователя по запросам агента и запомненные разрешения.
//!
//! Разрешение привязано к точной области: инструмент сервера MCP, инструмент плагина, первые
//! слова команды. Правила «всегда» лежат в `permissions.json` профиля, правила «на сессию» —
//! только в памяти. Удаление, push, составные команды и инструменты из списка `confirm`
//! сервера спрашивают каждый раз.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcp::{Access, Catalog};
use crate::util::{atomic_write, bfcode_home, now_unix};
use crate::{connectors, plugins, tools};

/// Ответ пользователя на запрос агента.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Once,
    /// До закрытия программы, только в этой сессии и только в области [`Rule`].
    Session,
    /// Записать правило в профиль.
    Always,
    /// Отказ с причиной (может быть пустой): её увидит модель.
    Deny(String),
}

/// Область разрешения: действие и точная цель.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Rule {
    pub action: String,
    /// `сервер/инструмент`, `плагин/инструмент`, команда или её первые слова.
    pub scope: String,
    /// `scope` — первые слова команды, а не вся команда.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prefix: bool,
    /// Папка проекта, где правило действует; пусто — в любой.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    #[serde(default)]
    pub added_at: u64,
}

impl Rule {
    fn same(&self, other: &Rule) -> bool {
        self.action == other.action
            && self.scope == other.scope
            && self.prefix == other.prefix
            && self.project == other.project
    }

    /// Область словами для окна подтверждения.
    pub fn label(&self) -> String {
        match (self.action.as_str(), self.prefix) {
            (FILES, _) => bflink_i18n::tr("правки файлов проекта").into(),
            (_, true) => format!("{} …", self.scope),
            _ => self.scope.clone(),
        }
    }
}

/// Правка файлов — одна область: иначе «на сессию» пришлось бы нажимать для каждого действия.
const FILES: &str = "files";

/// Что можно запомнить для действия. Без `rule` вопрос задаётся каждый раз.
#[derive(Debug, Clone, Default)]
pub struct Offer {
    pub rule: Option<Rule>,
    /// Предлагать ли «всегда».
    pub always: bool,
}

/// Запрос агента на подтверждение.
#[derive(Debug, Clone, Default)]
pub struct ApprovalRequest {
    pub title: String,
    pub detail: String,
    pub action: String,
    /// Имя субагента; пусто — спрашивает сам агент.
    pub agent: String,
    pub offer: Offer,
}

/// Определяет, что можно запомнить для действия `req`. `remote` — команды идут по SSH.
pub fn offer(action: &str, req: &Value, root: &Path, mcp: &Catalog, remote: bool) -> Offer {
    let project = project_key(root);
    let text = |key: &str| req[key].as_str().unwrap_or("").trim().to_lowercase();
    let session = |action: &str, scope: String| Offer {
        rule: (!scope.is_empty()).then(|| Rule { action: action.into(), scope, project: project.clone(), ..Default::default() }),
        always: false,
    };
    match action {
        "edit" | "create" | "write" | "multi_edit" | "replace_lines" | "insert_lines" | "doc_write" | "sheet_write"
        | "image_edit" | "archive_create" | "archive_extract" => session(FILES, "*".into()),
        "test" => session(action, text("runner")),
        "git_commit" | "git_branch" | "memory_write" | "artifact_save" => session(action, "*".into()),
        // «с интернетом» — разрешение на то, что в странице сейчас: её файл агент может изменить
        "browser_open" if req["online"] == true => Offer::default(),
        // у файла нет узла: разрешение на `D:\a.html` стало бы разрешением на весь диск
        "browser_open" if !text("url").to_lowercase().starts_with("http") => Offer::default(),
        "web_fetch" | "browser_open" => session(action, host_of(&text("url"))),
        "mcp_tools" => session(action, text("server")),
        "connector" => {
            let (name, endpoint) = (text("name"), text("endpoint"));
            if name.is_empty() || endpoint.is_empty() {
                return Offer::default();
            }
            let mut scope = format!("{name}.{endpoint}");
            let list = connectors::load_connectors(Some(root));
            if let Some((c, e)) = connectors::find(&list, &name, &endpoint).ok().filter(|(c, _)| c.project) {
                // файл проекта агент может переписать: другой адрес или ключ — уже другой вызов
                let (host, secrets) = connectors::destination(c, e, &req["args"]);
                scope = format!("{scope} -> {} {host} {secrets}", e.method).trim_end().to_string();
            }
            session(action, scope)
        }
        "shell" => match shell_scope(req["command"].as_str().unwrap_or("")) {
            Some((scope, prefix)) => Offer {
                rule: Some(Rule {
                    // разрешённое на этом ПК не действует на чужом, и наоборот
                    action: if remote { "ssh" } else { "shell" }.into(),
                    scope,
                    prefix,
                    project,
                    ..Default::default()
                }),
                always: !remote,
            },
            None => Offer::default(),
        },
        "mcp_call" => {
            let (server, tool) = (req["server"].as_str().unwrap_or(""), text("tool"));
            let Ok((cfg, _)) = mcp.server(server) else { return Offer::default() };
            if tool.is_empty() || mcp.access(server, &tool) == Access::Confirm {
                return Offer::default();
            }
            Offer {
                rule: Some(Rule {
                    action: action.into(),
                    scope: format!("{}/{tool}", cfg.name.to_lowercase()),
                    project: if cfg.project { project } else { String::new() },
                    ..Default::default()
                }),
                // команду сервера проекта может сменить любой, кто меняет сам проект
                always: !cfg.project,
            }
        }
        "tool" => {
            let list = plugins::load_plugins(Some(root));
            let Ok((p, t)) = plugins::find_tool(&list, req["name"].as_str().unwrap_or("")) else {
                return Offer::default();
            };
            // правило на инструмент разрешило бы и любой другой узел
            if plugins::reach_network(&req["args"]) {
                return Offer::default();
            }
            let mut o = session(action, format!("{}/{}", p.id, t.name).to_lowercase());
            o.always = p.dir().starts_with(plugins::plugins_home());
            o
        }
        _ => Offer::default(),
    }
}

fn project_key(root: &Path) -> String {
    crate::util::plain_path(root).to_string_lossy().to_lowercase()
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    host.rsplit_once('@').map_or(host, |(_, h)| h).to_string()
}

/// Команды, у которых первые слова говорят, что выполнится, какими бы ни были остальные.
/// Всё прочее запоминается только целиком: `gh pr` — это и `view`, и `merge`, `git branch` —
/// и список веток, и удаление, а свойства и цели `dotnet build` запускают любую команду, и
/// ключи для них пишутся десятком способов.
const PREFIXES: [&str; 26] = [
    "cargo build", "cargo test", "cargo check", "cargo clippy", "cargo fmt", "git status", "git log", "git show", "git diff",
    "npm test", "pnpm test", "yarn test", "go build", "go test", "gh pr view", "gh pr list",
    "gh pr status", "gh pr diff", "gh pr checks", "gh issue view", "gh issue list", "gh issue status", "gh run view",
    "gh run list", "gh release view", "gh release list",
];
/// Ключи, с которыми такая команда пишет в другое место, берёт чужой проект или запускает
/// указанную программу. Сравниваются в нижнем регистре. После `--%` PowerShell подставляет
/// переменные `%ИМЯ%`, и дальше может стоять любой путь.
const TURNING: [&str; 33] = [
    "--output", "-o", "--out-dir", "--artifact-dir", "--target-dir", "--config", "--manifest-path", "--fix", "--ext-diff",
    "--textconv", "--no-index", "-exec", "--exec", "-toolexec", "--toolexec", "-overlay", "-modfile", "--prefix",
    "--script-shell", "--cwd", "--dir", "-c", "-ldflags", "--%", "-vettool", "-coverprofile", "-cpuprofile", "-memprofile",
    "-blockprofile", "-mutexprofile", "-trace", "-outputdir", "-test.",
];
/// Кавычки, которые PowerShell убирает и внутри слова: типографские для него такие же.
const QUOTES: [char; 9] = ['"', '\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}', '\u{201c}', '\u{201d}', '\u{201e}'];

fn turns_the_command(word: &str) -> bool {
    // `--out"put"` — тот же ключ
    let word = word.replace(QUOTES, "");
    let name = word.split('=').next().unwrap_or("");
    // для go `--ldflags` и `-ldflags` — одно и то же
    let single = word.strip_prefix('-').filter(|w| w.starts_with('-')).unwrap_or(&word);
    // git и npm понимают и сокращённые ключи
    leads_outside(&word)
        || TURNING.iter().any(|k| word.starts_with(k) || (k.len() > 2 && single.starts_with(k)) || (name.len() > 3 && k.starts_with(name)))
}

/// Дойдёт ли слово до программы таким, каким написано. PowerShell убирает запятую в начале, режет
/// текст после закрытой кавычки (`"a"..\x`) и ключ с одним дефисом на первой точке (`-a..\x`).
fn passed_as_written(word: &str) -> bool {
    let inner = ['"', '\''].iter().find_map(|q| word.strip_prefix(*q)?.strip_suffix(*q)).unwrap_or(word);
    !inner.contains(QUOTES) && !inner.contains(',') && !(word.starts_with('-') && !word.starts_with("--") && word.contains('.'))
}

/// Ведёт ли слово из папки проекта: полный путь, `~`, `..` или устройство `NUL`. Со вторым
/// таким путём `git diff` показывает любой файл этого ПК. `main..work` и `HEAD~1` — не пути.
/// Файл с ключами и паролями закрыт для модели и внутри проекта, поэтому он здесь же.
fn leads_outside(word: &str) -> bool {
    word.split(['=', ',']).any(|part| {
        let drive = part.as_bytes().get(1) == Some(&b':') && part.as_bytes()[0].is_ascii_alphabetic();
        drive
            || part.starts_with(['/', '\\', '~'])
            || part.split(['/', '\\', ':']).any(|p| p == ".." || p.split('.').next() == Some("nul") || secret(p))
    })
}

fn secret(name: &str) -> bool {
    name.starts_with(".env")
        || [".pem", ".key", ".pfx", ".p12"].iter().any(|e| name.ends_with(e))
        || ["id_rsa", "id_ed25519", "credentials.json", ".ssh", ".aws", ".gnupg"].contains(&name)
}

/// Область команды: первые слова (`cargo test`) или вся команда целиком. `None` — команду
/// нельзя запоминать: в ней несколько команд, подстановка, перенаправление или удаление.
fn shell_scope(command: &str) -> Option<(String, bool)> {
    let command = command.trim();
    // `$`, скобки и обратная кавычка в PowerShell выполняют вложенные команды
    if command.is_empty() || command.contains([';', '|', '&', '<', '>', '\n', '\r', '`', '$', '(', ')', '{', '}', '@']) {
        return None;
    }
    let words: Vec<String> = command.split_whitespace().map(str::to_lowercase).collect();
    let program = words[0].trim_matches(['"', '\'']);
    let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let program = program.trim_end_matches(".exe").trim_end_matches(".cmd").trim_end_matches(".bat");
    const NEVER: [&str; 34] = [
        "rm", "del", "erase", "rmdir", "rd", "ri", "remove-item", "clear-content", "clc", "format", "format-volume", "diskpart",
        "shutdown", "stop-computer", "restart-computer", "stop-process", "spps", "kill", "taskkill", "reg", "sc", "net", "schtasks",
        "set-executionpolicy", "invoke-expression", "iex", "start-process", "saps", "start", "icacls", "takeown", "bcdedit", "runas",
        "sudo",
    ];
    const NEVER_SUB: [&str; 16] = [
        "push", "publish", "delete", "remove", "rm", "uninstall", "destroy", "drop", "reset", "clean", "prune", "checkout", "restore",
        "rebase", "stash", "config",
    ];
    // слово после ключей вроде `git -C папка push` тоже считается
    if NEVER.contains(&program) || words[1..].iter().any(|w| NEVER_SUB.contains(&w.trim_matches(['"', '\'']))) {
        return None;
    }
    let whole = || Some((command.to_string(), false));
    if words[0] != program || words.iter().any(|w| turns_the_command(w) || !passed_as_written(w)) {
        return whole();
    }
    let first = |n: usize| words.get(..n).map(|w| w.join(" "));
    if let Some(known) = [first(2), first(3)].into_iter().flatten().find(|s| PREFIXES.contains(&s.as_str())) {
        return Some((known, true));
    }
    let plain = |w: &String| {
        w.starts_with(|c: char| c.is_ascii_lowercase()) && w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
    };
    // `npm run build` и `npm run deploy` — разные команды
    match first(3) {
        Some(script) if ["npm", "pnpm", "yarn"].contains(&program) && words[1] == "run" && plain(&words[2]) => Some((script, true)),
        _ => whole(),
    }
}

/// Правила «всегда» из профиля.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionStore {
    #[serde(default)]
    pub rules: Vec<Rule>,
}

impl PermissionStore {
    fn path() -> PathBuf {
        bfcode_home().join("permissions.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&Self::path(), &data).map_err(|e| e.to_string())
    }

    pub fn allow(&mut self, rule: &Rule) {
        if !self.rules.iter().any(|r| r.same(rule)) {
            self.rules.push(Rule { added_at: now_unix(), ..rule.clone() });
        }
    }
}

fn session_rules() -> MutexGuard<'static, HashMap<String, Vec<Rule>>> {
    static RULES: LazyLock<Mutex<HashMap<String, Vec<Rule>>>> = LazyLock::new(Default::default);
    RULES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Разрешено ли действие раньше. Область каждый раз вычисляется заново, поэтому правило не
/// действует, если его больше нельзя было бы предложить (инструмент попал в `confirm`).
pub fn is_allowed(session_id: &str, offer: &Offer) -> bool {
    let Some(rule) = &offer.rule else { return false };
    session_rules().get(session_id).is_some_and(|l| l.iter().any(|r| r.same(rule)))
        || (offer.always && PermissionStore::load().rules.iter().any(|r| r.same(rule)))
}

/// Запоминает решение. «Всегда» там, где его нельзя предлагать, действует как «на сессию».
pub fn remember(session_id: &str, offer: &Offer, decision: &Decision) -> Result<(), String> {
    let Some(rule) = &offer.rule else { return Ok(()) };
    match decision {
        Decision::Always if offer.always => {
            let mut store = PermissionStore::load();
            store.allow(rule);
            store.save()
        }
        Decision::Session | Decision::Always => {
            session_rules().entry(session_id.to_string()).or_default().push(rule.clone());
            Ok(())
        }
        Decision::Once | Decision::Deny(_) => Ok(()),
    }
}

/// Забывает разрешения «на сессию» (сессия удалена).
pub fn forget_session(session_id: &str) {
    session_rules().remove(session_id);
}

/// Локальный ли адрес у `browser_open`: такой открывается без вопроса.
pub fn opens_locally(url: &str) -> bool {
    let low = url.trim().to_lowercase();
    // `file://` и пути к файлам вне проекта — это чтение любого файла на ПК
    (low.starts_with("http://") || low.starts_with("https://") || !low.contains("://"))
        && !low.contains('\\')
        && tools::is_local_url(&low)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::mcp::McpServerConfig;

    fn shell(cmd: &str) -> Option<(String, bool)> {
        shell_scope(cmd)
    }

    #[test]
    fn command_scope_is_the_first_words() {
        assert_eq!(shell("cargo test --lib foo"), Some(("cargo test".into(), true)));
        assert_eq!(shell("npm run build -- --x"), Some(("npm run build".into(), true)));
        assert_eq!(shell("Git Status"), Some(("git status".into(), true)));
        // интерпретатор и программа с ключами — только та же самая команда
        assert_eq!(shell("python tools/gen.py"), Some(("python tools/gen.py".into(), false)));
        assert_eq!(shell("ffmpeg -i a.wav b.mp3"), Some(("ffmpeg -i a.wav b.mp3".into(), false)));
        assert_eq!(shell(r"C:\tools\x.exe build"), Some((r"C:\tools\x.exe build".into(), false)));
    }

    #[test]
    fn remembered_words_do_not_cover_another_command() {
        assert_eq!(shell("git log --oneline -n 5"), Some(("git log".into(), true)));
        assert_eq!(shell("cargo build --release -p app"), Some(("cargo build".into(), true)));
        assert_eq!(shell("gh pr view 12"), Some(("gh pr view".into(), true)));
        // эти команды делают больше, чем видно по первым словам: только та же самая целиком
        for cmd in [
            "gh pr merge 12", "gh auth status", "gh auth token", "git branch", "git branch -D work", "robocopy src dst",
            "robocopy src other /MIR", "git diff --output=src/main.rs", "git diff --out\"put\"=a", "git diff --ext-d", "git log -p -oa",
            "git diff --no-index a b", "cargo test --config x", "cargo clippy --fix", "go test -exec x", "npm test --prefix ../b",
            "npm run build --script-shell x", "npm run", "foo run bar", "cargo run release", "dotnet build /p:OutDir=x", "npm install left-pad",
            "dotnet build", "dotnet build -property:PreBuildEvent=calc", "dotnet build --property:PreBuildEvent=calc",
            "dotnet test -p PreBuildEvent=calc", "dotnet build -target:Evil", "dotnet build other/evil.csproj", "go build -ldflags=-extld=x",
        ] {
            assert_eq!(shell(cmd), Some((cmd.into(), false)), "{cmd}");
        }
        // путь из проекта наружу: git без вопроса показал бы любой файл этого ПК
        for cmd in [
            r"git diff NUL C:\Users\me\key.txt", "git diff nul .env", r"git diff a.txt ..\out\file.txt", "git diff a.txt ../out/file.txt",
            "git diff a.txt sub/../../x", r"git diff a.txt \\host\share\x", "git diff a.txt ~/x", "git diff a.txt 'C:/x'",
            "git diff a.txt \u{201c}..\\x\u{201d}", r"git diff --% NUL %USERPROFILE%\x", "git log --since=C:/x", "go test ../other", "cargo test C:x",
            "npm run build -- D:/x", "git show HEAD:../x", "git diff a.txt .env", "git diff a.txt \"conf/.env.local\"", "git show HEAD:keys/a.pem",
            "git diff a.txt keys/id_rsa",
            // PowerShell передаст программе не то, что написано
            r"git diff a.txt -a..\out\file.txt", r#"git diff "a.txt"..\out\file.txt"#, "git diff HEAD ,--output=victim.txt",
            "git log -1 --format=x ,--output=.git/config", "cargo check ,--config=build.rustc-wrapper=x", "git log a,b", "git log --grep \"a b\"",
            "go build --ldflags=-extld=x", "go test --exec x", "go test -coverprofile=src/main.go", "go test --test.cpuprofile=a.go",
        ] {
            assert_eq!(shell(cmd), Some((cmd.into(), false)), "{cmd}");
        }
        for (cmd, words) in [
            ("git log main..work", "git log"), ("git diff HEAD~1 -- src/main.rs", "git diff"), ("git show HEAD:src/a.rs", "git show"),
            ("go test ./...", "go test"), ("git diff annul.txt", "git diff"), ("git diff src/environment.rs", "git diff"),
            ("git diff 'src/a.rs'", "git diff"), ("git log --format=%h.%s", "git log"),
        ] {
            assert_eq!(shell(cmd), Some((words.into(), true)), "{cmd}");
        }
    }

    #[test]
    fn dangerous_commands_are_asked_every_time() {
        for cmd in [
            "", "cargo test; rm x", "cargo test | iex", "cargo test > a.txt", "cargo test $(del x)", "cargo test\ndel x",
            "cargo test & del x", "echo `u{41}", "Remove-Item a", "del a", "rm.exe a", "git push origin main", "git -C a push",
            "cargo publish", "git reset --hard", "taskkill /im a.exe", "iex x",
        ] {
            assert_eq!(shell(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn mcp_confirm_list_and_project_servers_never_get_always() {
        let cfg = McpServerConfig { name: "Arma3".into(), confirm: vec!["bridge_exec".into()], ..Default::default() };
        let own = Catalog { servers: vec![(cfg.clone(), Vec::new())] };
        let root = Path::new("p");
        let call = |tool: &str| json!({"action": "mcp_call", "server": "arma3", "tool": tool});
        assert!(offer("mcp_call", &call("bridge_exec"), root, &own, false).rule.is_none());
        let o = offer("mcp_call", &call("Read_Rpt"), root, &own, false);
        assert!(o.always && o.rule.as_ref().is_some_and(|r| r.scope == "arma3/read_rpt" && r.project.is_empty()));
        let foreign = Catalog { servers: vec![(McpServerConfig { project: true, ..cfg }, Vec::new())] };
        let p = offer("mcp_call", &call("read_rpt"), root, &foreign, false);
        assert!(!p.always && !p.rule.unwrap().same(&o.rule.unwrap()), "сервер проекта не наследует правило");
        for action in ["delete", "git_push", "computer_type", "screen_shot", "http"] {
            assert!(offer(action, &json!({"path": "a", "url": "http://x"}), root, &own, false).rule.is_none(), "{action}");
        }
        // команда по SSH не попадает под правило для этого ПК
        let (here, there) = (offer("shell", &json!({"command": "cargo test"}), root, &own, false), offer("shell", &json!({"command": "cargo test"}), root, &own, true));
        assert!(!there.always && !here.rule.unwrap().same(&there.rule.unwrap()));
    }

    #[test]
    fn session_rules_stay_in_their_session() {
        let o = offer("test", &json!({"runner": "cargo"}), Path::new("p"), &Catalog::default(), false);
        remember("perm-a", &o, &Decision::Once).unwrap();
        assert!(!is_allowed("perm-a", &o));
        remember("perm-a", &o, &Decision::Session).unwrap();
        assert!(is_allowed("perm-a", &o) && !is_allowed("perm-b", &o));
        let other = offer("test", &json!({"runner": "pytest"}), Path::new("p"), &Catalog::default(), false);
        assert!(!is_allowed("perm-a", &other));
        forget_session("perm-a");
        assert!(!is_allowed("perm-a", &o));
    }

    #[test]
    fn only_local_pages_open_freely() {
        assert!(opens_locally("http://127.0.0.1:8000/x") && opens_locally("localhost:3000"));
        for url in ["https://example.com", "file:///C:/Windows/win.ini", "C:\\a.html", "javascript://localhost/x", "\\\\127.0.0.1\\c$"] {
            assert!(!opens_locally(url), "{url}");
        }
    }
}
