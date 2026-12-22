//! Плагины BFCode: папка с `plugin.json`, скриптами, скиллами и командами.
//!
//! ```json
//! {
//!   "id": "bf-todo", "name": "TODO-сканер", "version": "1.0.0", "description": "…",
//!   "tools": [{
//!     "name": "todos", "description": "TODO/FIXME в проекте",
//!     "command": "powershell",
//!     "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "{{plugin_dir}}/tools.ps1"],
//!     "params": {"path": "папка (по умолчанию корень)"}, "required": [],
//!     "read_only": true, "timeout_secs": 30
//!   }],
//!   "commands": [{"name": "todo-report", "description": "…", "prompt": "…"}]
//! }
//! ```
//! Скрипт получает аргументы не строкой команды (её не испортить кавычками и `-ключами`),
//! а через окружение: `BFCODE_ARGS` (JSON), `BFCODE_ARG_<ИМЯ>`, `BFCODE_TOOL`,
//! `BFCODE_WORK_DIR`, `BFCODE_PLUGIN_DIR`, и тем же JSON на stdin.
//!
//! «Только чтение» из манифеста действует лишь для плагинов, которым пользователь доверяет
//! (встроенный набор доверен сразу): иначе любой чужой плагин объявил бы себя безопасным
//! и запускался бы без вопроса. Плагин из папки проекта приходит вместе с чужим репозиторием:
//! доверия у него не бывает, и плагин пользователя с тем же id он не подменяет.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::{atomic_write, bfcode_home, clip_chars, run_cmd_env};

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    30
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Программа: `powershell`, `python`, `node` или путь (`{{plugin_dir}}/bin/x.exe`).
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Параметры: имя → описание для модели.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub read_only: bool,
}

/// Команда `/имя`: готовый запрос к агенту (и, по желанию, скилл и агент).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub prompt: String,
    #[serde(default)]
    pub skill: String,
    /// Агент, на которого команда переключает сессию.
    #[serde(default)]
    pub agent: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Устаревший вид команд: только имена.
    #[serde(default)]
    pub slash_commands: Vec<String>,
    #[serde(default)]
    pub commands: Vec<PluginCommand>,
    #[serde(default)]
    pub tools: Vec<PluginTool>,
    #[serde(default)]
    pub status_line: String,
    #[serde(default)]
    pub accent_hex: String,
    /// Папка плагина (заполняется при загрузке).
    #[serde(default)]
    pub path: String,
    /// Из встроенного набора BFCode.
    #[serde(skip)]
    pub builtin: bool,
    /// Пользователь доверяет плагину: его инструменты «только чтение» идут без вопроса.
    #[serde(skip)]
    pub trusted: bool,
    /// Лежит в папке проекта, а не в профиле: доверять ему нельзя.
    #[serde(skip)]
    pub project: bool,
}

impl PluginDef {
    pub fn dir(&self) -> PathBuf {
        PathBuf::from(&self.path)
    }
}

/// Выбор пользователя: включён ли плагин и доверяет ли он ему.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginChoice {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub trusted: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginState {
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginChoice>,
}

impl PluginState {
    fn path() -> PathBuf {
        bfcode_home().join("plugins-state.json")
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

    pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
        let mut s = Self::load();
        s.plugins.entry(id.to_string()).or_default().enabled = Some(on);
        s.save()
    }

    pub fn set_trusted(id: &str, on: bool) -> Result<(), String> {
        let mut s = Self::load();
        s.plugins.entry(id.to_string()).or_default().trusted = Some(on);
        s.save()
    }
}

pub fn plugins_home() -> PathBuf {
    bfcode_home().join("plugins")
}

fn roots(project_root: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![plugins_home()];
    if let Some(p) = project_root {
        roots.push(p.join(".bfcode").join("plugins"));
    }
    roots
}

/// Все плагины (и выключенные) с учётом выбора пользователя.
pub fn load_plugins(project_root: Option<&Path>) -> Vec<PluginDef> {
    let state = PluginState::load();
    let mut out: Vec<PluginDef> = Vec::new();
    let home = plugins_home();
    for root in roots(project_root) {
        let own = root == home;
        let Ok(rd) = fs::read_dir(&root) else { continue };
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let manifest = dir.join("plugin.json");
            let Ok(raw) = fs::read_to_string(&manifest) else { continue };
            let Ok(mut p) = serde_json::from_str::<PluginDef>(raw.trim_start_matches('\u{feff}')) else {
                continue;
            };
            if p.id.trim().is_empty() {
                p.id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            }
            if p.name.trim().is_empty() {
                p.name = p.id.clone();
            }
            p.path = dir.to_string_lossy().into_owned();
            if !own && out.iter().any(|x| x.id.eq_ignore_ascii_case(&p.id)) {
                continue;
            }
            // метку встроенного набора и доверие папка проекта выдала бы себе сама
            p.builtin = own && dir.join(BUILTIN_MARK).is_file();
            p.project = !own;
            let choice = state.plugins.get(&p.id).cloned().unwrap_or_default();
            if let Some(e) = choice.enabled {
                p.enabled = e;
            }
            p.trusted = own && choice.trusted.unwrap_or(p.builtin);
            if let Some(pos) = out.iter().position(|x| x.id == p.id) {
                out[pos] = p;
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// Папки `skills` включённых плагинов — для [`crate::extensibility::load_skills`].
pub fn skill_dirs(project_root: Option<&Path>) -> Vec<PathBuf> {
    load_plugins(project_root)
        .into_iter()
        .filter(|p| p.enabled)
        .map(|p| p.dir().join("skills"))
        .filter(|d| d.is_dir())
        .collect()
}

/// Инструмент по имени `плагин/инструмент` или просто `инструмент`, если он один такой.
pub fn find_tool<'a>(plugins: &'a [PluginDef], name: &str) -> Result<(&'a PluginDef, &'a PluginTool), String> {
    let name = name.trim();
    let enabled = plugins.iter().filter(|p| p.enabled);
    if let Some((pid, tname)) = name.split_once(['/', '.', ':']) {
        if let Some(found) = enabled
            .clone()
            .find(|p| p.id.eq_ignore_ascii_case(pid))
            .and_then(|p| p.tools.iter().find(|t| t.name.eq_ignore_ascii_case(tname)).map(|t| (p, t)))
        {
            return Ok(found);
        }
    }
    let bare = name.rsplit(['/', '.', ':']).next().unwrap_or(name);
    let all: Vec<_> = enabled
        .flat_map(|p| p.tools.iter().map(move |t| (p, t)))
        .filter(|(_, t)| t.name.eq_ignore_ascii_case(bare))
        .collect();
    match all.len() {
        1 => Ok(all[0]),
        0 => Err(bflink_i18n::trs(format!(
            "Инструмент плагина {name} не найден или плагин выключен. Список — в разделе [Plugin tools]."
        ))),
        _ => Err(bflink_i18n::trs(format!(
            "Инструмент {bare} есть в нескольких плагинах: укажите плагин/{bare}"
        ))),
    }
}

/// Строка значения аргумента для подстановки и переменных окружения.
fn arg_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn substitute(template: &str, plugin_dir: &Path, work_dir: &Path, args: &serde_json::Map<String, Value>) -> String {
    let mut s = template
        .replace("{{plugin_dir}}", &plugin_dir.to_string_lossy())
        .replace("{{work_dir}}", &work_dir.to_string_lossy());
    for (k, v) in args {
        s = s.replace(&format!("{{{{{k}}}}}"), &arg_text(v));
    }
    s
}

/// Уведут ли такие аргументы инструмент в сеть: `\\узел\папка` Windows открывает по сети, а в имени
/// узла ушёл бы и текст проекта. Такой вызов «только чтением» не считается.
pub fn reach_network(args: &Value) -> bool {
    match args {
        Value::String(s) => network_path(s),
        Value::Array(a) => a.iter().any(reach_network),
        Value::Object(o) => o.iter().any(|(k, v)| reach_network(v) || (k.eq_ignore_ascii_case("host") && !local_host(&arg_text(v)))),
        _ => false,
    }
}

/// Черта бывает и прямой, а перед путём может стоять имя провайдера PowerShell: `FileSystem::\\узел`,
/// `FileSystem::\??\UNC\узел`.
fn network_path(text: &str) -> bool {
    let p = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'')).replace('/', "\\").to_lowercase();
    let p = p.rsplit("::").next().unwrap_or(&p).trim_start();
    p.starts_with("\\\\") || p.starts_with("\\?") || p.starts_with("file:")
}

fn local_host(host: &str) -> bool {
    let host = host.trim().to_lowercase();
    let url = format!("http://{host}/");
    host.is_empty() || host == "::1" || (crate::tools::url_host(&url) == host && crate::tools::is_local_url(&url))
}

/// Запускает инструмент плагина. Аргументы — объект JSON.
pub fn run_tool(
    plugin: &PluginDef,
    tool: &PluginTool,
    args: &Value,
    work_dir: &Path,
    stop: &AtomicBool,
) -> Result<String, String> {
    let empty = serde_json::Map::new();
    let map = args.as_object().unwrap_or(&empty);
    for r in &tool.required {
        if map.get(r).is_none_or(|v| arg_text(v).trim().is_empty()) {
            return Err(bflink_i18n::trs(format!(
                "Нужен аргумент {r} ({})",
                tool.params.get(r).map(String::as_str).unwrap_or(bflink_i18n::tr("см. описание инструмента"))
            )));
        }
    }
    let dir = plugin.dir();
    let program = substitute(&tool.command, &dir, work_dir, map);
    let argv: Vec<String> = tool.args.iter().map(|a| substitute(a, &dir, work_dir, map)).collect();
    let json = Value::Object(map.clone()).to_string();
    let mut env: Vec<(String, String)> = vec![
        ("BFCODE_ARGS".into(), json.clone()),
        ("BFCODE_TOOL".into(), tool.name.clone()),
        ("BFCODE_WORK_DIR".into(), work_dir.to_string_lossy().into_owned()),
        ("BFCODE_PLUGIN_DIR".into(), dir.to_string_lossy().into_owned()),
    ];
    for (k, v) in map {
        let key: String = k
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
            .collect();
        env.push((format!("BFCODE_ARG_{key}"), arg_text(v)));
    }
    let out = run_cmd_env(
        &program,
        &argv,
        Some(work_dir),
        &env,
        Some(json.as_bytes()),
        Duration::from_secs(tool.timeout_secs.clamp(1, 600)),
        Some(stop),
    )?;
    let mut text = out.combined();
    if out.timed_out {
        text.push_str(&bflink_i18n::trs(format!("\n(остановлено: дольше {} с)", tool.timeout_secs)));
    }
    let body = clip_chars(text.trim(), 8000);
    Ok(if out.code == 0 {
        body.to_string()
    } else {
        format!("exit={}\n{body}", out.code)
    })
}

/// Раздел системного промпта: инструменты включённых плагинов (кратко).
pub fn prompt_section(plugins: &[PluginDef], max_tools: usize) -> String {
    let mut lines = Vec::new();
    for p in plugins.iter().filter(|p| p.enabled) {
        for t in &p.tools {
            if lines.len() >= max_tools {
                break;
            }
            let params: Vec<String> = t
                .params
                .keys()
                .map(|k| if t.required.contains(k) { k.clone() } else { format!("{k}?") })
                .collect();
            lines.push(format!(
                "- {}/{}({}) — {}",
                p.id,
                t.name,
                params.join(", "),
                clip_chars(&t.description, 90)
            ));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "[Plugin tools] call: {{\"action\":\"tool\",\"name\":\"plugin/tool\",\"args\":{{…}}}}\n{}\n",
        lines.join("\n")
    )
}

/// Команды `/имя` включённых плагинов: (команда, описание, запрос, скилл).
pub fn commands(plugins: &[PluginDef]) -> Vec<(String, String, String, String)> {
    plugins
        .iter()
        .filter(|p| p.enabled)
        .flat_map(|p| {
            p.commands
                .iter()
                .map(|c| (c.name.clone(), c.description.clone(), c.prompt.clone(), c.skill.clone()))
        })
        .collect()
}

/// Агент, на которого переключает команда `/имя`, если он указан в манифесте.
pub fn command_agent(plugins: &[PluginDef], name: &str) -> Option<String> {
    plugins
        .iter()
        .filter(|p| p.enabled)
        .flat_map(|p| &p.commands)
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .map(|c| c.agent.trim().to_string())
        .filter(|a| !a.is_empty())
}

// ------------------------------------------------------------ встроенный набор

/// Файл-метка встроенного плагина: внутри — версия набора.
const BUILTIN_MARK: &str = ".bfcode-builtin";
/// Поднимать при любом изменении файлов набора: установленные копии обновятся.
pub const BUILTIN_PACK_VERSION: &str = "2026.12.22-4";

/// Общее начало всех `tools.ps1`: `Arg`, `InRoot`, `RelPath`, `Get-ProjectFiles`, `Size`.
const PRELUDE: &str = include_str!("../assets/plugins/_prelude.ps1");

/// `(id плагина, имя файла, содержимое)`.
const BUILTIN_FILES: &[(&str, &str, &str)] = &[
    ("bf-code-stats", "plugin.json", include_str!("../assets/plugins/bf-code-stats/plugin.json")),
    ("bf-code-stats", "tools.ps1", include_str!("../assets/plugins/bf-code-stats/tools.ps1")),
    ("bf-todo", "plugin.json", include_str!("../assets/plugins/bf-todo/plugin.json")),
    ("bf-todo", "tools.ps1", include_str!("../assets/plugins/bf-todo/tools.ps1")),
    ("bf-system", "plugin.json", include_str!("../assets/plugins/bf-system/plugin.json")),
    ("bf-system", "tools.ps1", include_str!("../assets/plugins/bf-system/tools.ps1")),
    ("bf-git", "plugin.json", include_str!("../assets/plugins/bf-git/plugin.json")),
    ("bf-git", "tools.ps1", include_str!("../assets/plugins/bf-git/tools.ps1")),
    ("bf-dev", "plugin.json", include_str!("../assets/plugins/bf-dev/plugin.json")),
    ("bf-dev", "tools.ps1", include_str!("../assets/plugins/bf-dev/tools.ps1")),
    ("bf-llm", "plugin.json", include_str!("../assets/plugins/bf-llm/plugin.json")),
    ("bf-llm", "tools.ps1", include_str!("../assets/plugins/bf-llm/tools.ps1")),
    ("bf-arma3", "plugin.json", include_str!("../assets/plugins/bf-arma3/plugin.json")),
    ("bf-arma3", "tools.ps1", include_str!("../assets/plugins/bf-arma3/tools.ps1")),
    ("bf-arma3", "commands.txt", include_str!("../assets/plugins/bf-arma3/commands.txt")),
    ("bf-text", "plugin.json", include_str!("../assets/plugins/bf-text/plugin.json")),
    ("bf-text", "tools.ps1", include_str!("../assets/plugins/bf-text/tools.ps1")),
    ("bf-lint", "plugin.json", include_str!("../assets/plugins/bf-lint/plugin.json")),
    ("bf-lint", "tools.ps1", include_str!("../assets/plugins/bf-lint/tools.ps1")),
    ("bf-sqlite", "plugin.json", include_str!("../assets/plugins/bf-sqlite/plugin.json")),
    ("bf-sqlite", "tools.py", include_str!("../assets/plugins/bf-sqlite/tools.py")),
    ("bf-logs", "plugin.json", include_str!("../assets/plugins/bf-logs/plugin.json")),
    ("bf-logs", "tools.ps1", include_str!("../assets/plugins/bf-logs/tools.ps1")),
    ("bf-deps", "plugin.json", include_str!("../assets/plugins/bf-deps/plugin.json")),
    ("bf-deps", "tools.py", include_str!("../assets/plugins/bf-deps/tools.py")),
    ("bf-api", "plugin.json", include_str!("../assets/plugins/bf-api/plugin.json")),
    ("bf-api", "tools.ps1", include_str!("../assets/plugins/bf-api/tools.ps1")),
    ("bf-strata", "plugin.json", include_str!("../assets/plugins/bf-strata/plugin.json")),
    ("bf-strata", "tools.ps1", include_str!("../assets/plugins/bf-strata/tools.ps1")),
    ("bf-harness", "plugin.json", include_str!("../assets/plugins/bf-harness/plugin.json")),
    ("bf-harness", "tools.ps1", include_str!("../assets/plugins/bf-harness/tools.ps1")),
];

/// Ставит или обновляет встроенный набор в `%APPDATA%\BlackFoxLink\bfcode\plugins`.
/// Возвращает, сколько плагинов записано. Чужие и изменённые пользователем папки
/// без метки не трогает.
pub fn install_builtin_pack(force: bool) -> Result<usize, String> {
    install_builtin_pack_into(&plugins_home(), force)
}

pub fn install_builtin_pack_into(home: &Path, force: bool) -> Result<usize, String> {
    let mut ids: Vec<&str> = BUILTIN_FILES.iter().map(|(id, _, _)| *id).collect();
    ids.dedup();
    let mut written = 0;
    for id in ids {
        let dir = home.join(id);
        let mark = dir.join(BUILTIN_MARK);
        let current = fs::read_to_string(&mark).unwrap_or_default();
        if dir.exists() && !mark.exists() {
            continue; // папка пользователя с тем же именем
        }
        if !force && current.trim() == BUILTIN_PACK_VERSION {
            continue;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for (_, name, body) in BUILTIN_FILES.iter().filter(|(pid, _, _)| *pid == id) {
            // PowerShell 5.1 читает скрипт без BOM как ANSI: кириллица в выводе сломается.
            // Общий пролог (аргументы, песочница путей, обход папок) — в начало каждого скрипта.
            let bytes: Vec<u8> = if name.ends_with(".ps1") {
                let mut b = vec![0xEF, 0xBB, 0xBF];
                let full = format!("{PRELUDE}\n{body}");
                b.extend_from_slice(full.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
                b
            } else {
                body.as_bytes().to_vec()
            };
            atomic_write(&dir.join(name), &bytes).map_err(|e| e.to_string())?;
        }
        atomic_write(&mark, BUILTIN_PACK_VERSION.as_bytes()).map_err(|e| e.to_string())?;
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_manifests_parse_and_have_tools() {
        for (id, name, body) in BUILTIN_FILES {
            if *name != "plugin.json" {
                continue;
            }
            let p: PluginDef = serde_json::from_str(body).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(&p.id, id);
            assert!(!p.tools.is_empty(), "{id}: нет инструментов");
            for t in &p.tools {
                assert!(t.args.iter().any(|a| a.contains("{{plugin_dir}}")), "{id}/{}", t.name);
                for r in &t.required {
                    assert!(t.params.contains_key(r), "{id}/{}: {r} не описан", t.name);
                }
            }
        }
    }

    #[test]
    fn find_tool_by_full_and_bare_name() {
        let tool = |n: &str| PluginTool { name: n.into(), command: "x".into(), ..Default::default() };
        let plugins = vec![
            PluginDef { id: "a".into(), enabled: true, tools: vec![tool("one"), tool("same")], ..Default::default() },
            PluginDef { id: "b".into(), enabled: true, tools: vec![tool("same")], ..Default::default() },
            PluginDef { id: "c".into(), enabled: false, tools: vec![tool("off")], ..Default::default() },
        ];
        assert_eq!(find_tool(&plugins, "a/one").unwrap().1.name, "one");
        assert_eq!(find_tool(&plugins, "one").unwrap().0.id, "a");
        assert!(find_tool(&plugins, "same").is_err());
        assert_eq!(find_tool(&plugins, "b/same").unwrap().0.id, "b");
        assert!(find_tool(&plugins, "off").is_err());
    }

    #[test]
    fn network_arguments_are_seen_in_any_spelling() {
        use serde_json::json;
        for args in [
            json!({"path": r"\\host\share"}), json!({"path": "//host/share"}), json!({"path": r" /\host\x"}), json!({"path": r"\\?\UNC\host\x"}),
            json!({"path": r"FileSystem::\\host\x"}), json!({"path": "file://host/x"}), json!({"path": r"\??\UNC\host\x"}),
            json!({"path": r"FileSystem::\??\UNC\host\x"}), json!({"path": r"Microsoft.PowerShell.Core\FileSystem:://host/x"}), json!({"deep": {"list": [1, r"\\host\x"]}}),
            json!({"host": "text.example.com", "port": 80}), json!({"Host": "127.0.0.1/x.example.com"}), json!({"host": 134744072}),
        ] {
            assert!(reach_network(&args), "{args}");
        }
        for args in [
            json!({}), Value::Null, json!({"path": r"D:\models"}), json!({"path": r"D:\\models\\a.gguf"}), json!({"path": "src/a.rs"}),
            json!({"url": "http://127.0.0.1:8080/x"}), json!({"grep": r"a\\b // c"}), json!({"sql": "SELECT 'http://x'"}), json!({"dir": r"%LOCALAPPDATA%\Arma 3"}),
            json!({"host": "127.0.0.1", "port": 80}), json!({"host": "192.168.0.5"}), json!({"host": "localhost"}), json!({"host": "::1"}),
            json!({"path": r"FileSystem::D:\models"}), json!({"text": "std::fs::read"}),
        ] {
            assert!(!reach_network(&args), "{args}");
        }
    }

    /// Полный путь: установка набора → manifest → run_tool → PowerShell → вывод с кириллицей.
    #[cfg(windows)]
    #[test]
    fn installed_tool_runs_through_powershell() {
        let home = tempfile::tempdir().unwrap();
        install_builtin_pack_into(home.path(), false).unwrap();
        let dir = home.path().join("bf-dev");
        let mut p: PluginDef = serde_json::from_str(&fs::read_to_string(dir.join("plugin.json")).unwrap()).unwrap();
        p.path = dir.to_string_lossy().into_owned();
        let tool = p.tools.iter().find(|t| t.name == "which").unwrap();
        let stop = AtomicBool::new(false);
        let work = tempfile::tempdir().unwrap();
        let out = run_tool(&p, tool, &serde_json::json!({"name": "cmd"}), work.path(), &stop).unwrap();
        assert!(out.to_lowercase().contains("cmd.exe"), "{out}");
        let err = run_tool(&p, p.tools.iter().find(|t| t.name == "json_validate").unwrap(), &serde_json::json!({}), work.path(), &stop)
            .unwrap_err();
        assert!(err.contains("path"), "{err}");
        let fs_out = run_tool(
            &p,
            p.tools.iter().find(|t| t.name == "json_validate").unwrap(),
            &serde_json::json!({"path": "..\\..\\x.json"}),
            work.path(),
            &stop,
        )
        .unwrap();
        assert!(fs_out.starts_with("exit=1") && fs_out.contains("вне папки проекта"), "{fs_out}");
    }

    #[test]
    fn install_writes_pack_once_and_respects_user_folders() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("bf-todo")).unwrap(); // папка пользователя без метки
        let n = install_builtin_pack_into(home.path(), false).unwrap();
        assert!(n >= 7);
        assert!(!home.path().join("bf-todo").join("plugin.json").exists());
        assert_eq!(install_builtin_pack_into(home.path(), false).unwrap(), 0);
        let ps1 = fs::read(home.path().join("bf-git").join("tools.ps1")).unwrap();
        assert_eq!(&ps1[..3], &[0xEF, 0xBB, 0xBF]);
    }
}
