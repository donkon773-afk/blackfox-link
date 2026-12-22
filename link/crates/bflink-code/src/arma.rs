//! Arma 3: карточка агента, темы-скиллы и готовые настройки MCP-сервера arma3.
//!
//! Карточка ([`AGENT_MD`]) короткая и всегда в промпте агента `arma3`; подробности лежат в темах
//! ([`SKILLS`]) и загружаются по одной — так всё помещается и в модель с контекстом 8k.
//!
//! Сервер сам себя не подключает: [`preset`] только описывает его, а записывает в реестр
//! [`register`] — по явному действию человека.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::extensibility::McpRegistry;
use crate::mcp::{self, McpServerConfig};
use crate::plugins::{self, PluginTool};
use crate::util::{atomic_write, bfcode_home, clip_chars, plain_path, python_bin};

/// Карточка агента `arma3`: frontmatter и системный промпт.
pub const AGENT_MD: &str = include_str!("../assets/agents/arma3.md");

/// Карточка и темы в формате `skills.md`: разделы через строку `%%%`.
pub const SKILLS: &str = concat!(
    include_str!("../assets/agents/arma3.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/sqf.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-ai.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-antistasi.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-cba-ace.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-config.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-data.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-eden.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-functions.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-gui.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-headless.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-locality.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-mission.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-modules.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-remoteexec.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-respawn.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-rpt.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-war-architect.md"),
    "\n%%%\n",
    include_str!("../assets/arma3/arma-workflow.md"),
);

/// Имя сервера в реестре MCP.
pub const SERVER: &str = "arma3";
/// Папка сервера или путь к `run_server.py`: важнее сохранённой настройки.
pub const ENV_DIR: &str = "BLACKFOX_ARMA3_MCP";
/// Указатель модов строится десятки секунд, а `bridge_exec` ждёт игру до 120 с.
const TIMEOUT_SECS: u64 = 150;

/// Только читают: журналы, указатель классов, рабочие копии, рецепты.
const READ_ONLY: &[&str] = &[
    "read_rpt",
    "lookup_command",
    "lookup_function",
    "lookup_class",
    "find_classes",
    "class_info",
    "class_tree",
    "patch_info",
    "index_status",
    "preset_list",
    "preset_mods",
    "list_missions",
    "workspace_list",
    "workspace_read",
    "lint",
    "check_mission",
    "check_config",
    "recipe",
    "snippet",
    "eden_attributes",
    "bridge_status",
    "pending_list",
    "installs_list",
    "changelog",
];

/// Действуют на игру, открытый редактор или файлы игры: спрашивают человека в любом режиме.
const CONFIRM: &[&str] = &[
    "bridge_exec",
    "bridge_build",
    "bridge_dump_commands",
    "eden_create",
    "eden_set",
    "eden_delete",
    "eden_connect",
    "eden_save",
    "war_orders",
    "apply_approved",
    "propose_install",
    "propose_uninstall",
];

/// С подписью в промпте. Порядок важен: у маленькой модели поместятся только первые.
const FEATURED: &[&str] = &[
    "read_rpt",
    "lookup_command",
    "find_classes",
    "class_info",
    "recipe",
    "lint",
    "workspace_read",
    "propose_edit",
    "apply_approved",
    "lookup_function",
    "workspace_copy",
    "workspace_list",
    "check_mission",
    "check_config",
    "snippet",
    "scaffold",
    "pbo_pack",
    "propose_install",
    "pending_list",
    "eden_state",
    "eden_create",
    "bridge_status",
    "bridge_exec",
    "war_status",
    "war_sitrep",
    "war_orders",
];

#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    mcp_dir: String,
}

fn settings_path() -> PathBuf {
    bfcode_home().join("arma.json")
}

/// Папка сервера: рядом лежат `run_server.py` и пакет `arma_mcp`.
fn is_server_dir(dir: &Path) -> bool {
    dir.join("run_server.py").is_file() && dir.join("arma_mcp").is_dir()
}

/// Человек может указать и саму папку, и файл `run_server.py` в ней.
fn server_dir(path: &Path) -> Option<PathBuf> {
    let dir = if path.is_file() { path.parent()? } else { path };
    is_server_dir(dir).then(|| fs::canonicalize(dir).map(|p| plain_path(&p)).unwrap_or_else(|_| dir.to_path_buf()))
}

/// Обычные места в папках пользователя и глубина поиска в каждом.
fn search_roots() -> Vec<(PathBuf, usize)> {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    for base in [home.clone(), home.join("OneDrive")] {
        for name in ["Desktop", "Documents"] {
            roots.push((base.join(name), 2));
        }
    }
    roots.push((home, 1));
    roots
}

/// Папка сервера: переменная окружения → сохранённая настройка → обычные места.
pub fn locate() -> Option<PathBuf> {
    let env = std::env::var_os(ENV_DIR).map(PathBuf::from);
    let saved = fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .map(|s| s.mcp_dir)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    locate_in([env, saved].into_iter().flatten(), &search_roots())
}

fn locate_in(known: impl IntoIterator<Item = PathBuf>, roots: &[(PathBuf, usize)]) -> Option<PathBuf> {
    // папок на рабочем столе может быть очень много: поиск не должен заметно задерживать экран
    const MAX_DIRS: usize = 3000;
    if let Some(dir) = known.into_iter().find_map(|p| server_dir(&p)) {
        return Some(dir);
    }
    let mut seen = 0;
    for (root, depth) in roots {
        let mut queue = VecDeque::from([(root.clone(), *depth)]);
        while let Some((dir, left)) = queue.pop_front() {
            if let Some(found) = server_dir(&dir) {
                return Some(found);
            }
            seen += 1;
            if left == 0 || seen > MAX_DIRS {
                continue;
            }
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                // Папки рабочего стола часто переносят, а на старом месте оставляют ссылку.
                // Кругами поиск не ходит: его глубина ограничена.
                if entry.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink() && entry.path().is_dir())
                    && !name.starts_with('.')
                    && !matches!(name.as_str(), "appdata" | "node_modules" | "target" | "downloads")
                {
                    queue.push_back((entry.path(), left - 1));
                }
            }
        }
    }
    None
}

/// Запоминает папку сервера, выбранную человеком.
pub fn save_dir(path: &Path) -> Result<PathBuf, String> {
    let dir = server_dir(path).ok_or_else(|| {
        bflink_i18n::tr("В этой папке нет сервера Arma 3: нужны run_server.py и папка arma_mcp").to_string()
    })?;
    let data = serde_json::to_vec_pretty(&Settings { mcp_dir: dir.to_string_lossy().into_owned() })
        .map_err(|e| e.to_string())?;
    atomic_write(&settings_path(), &data).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Настройки сервера из найденной папки. Ничего не записывает и не запускает.
pub fn preset() -> Result<McpServerConfig, String> {
    let dir = locate().ok_or_else(|| {
        bflink_i18n::tr("Сервер Arma 3 не найден: укажите папку, где лежат run_server.py и arma_mcp").to_string()
    })?;
    Ok(preset_for(&dir))
}

pub fn preset_for(dir: &Path) -> McpServerConfig {
    McpServerConfig {
        name: SERVER.into(),
        command: python_bin(),
        args: vec![dir.join("run_server.py").to_string_lossy().into_owned()],
        description: bflink_i18n::tr("Arma 3: журналы RPT, команды SQF, классы модов, правка миссий, мост к игре").into(),
        trusted: true,
        read_only: names(READ_ONLY),
        featured: names(FEATURED),
        confirm: names(CONFIRM),
        timeout_secs: TIMEOUT_SECS,
        ..Default::default()
    }
}

/// Сервер Arma уже в реестре, возможно, под другим именем.
fn is_arma(cfg: &McpServerConfig) -> bool {
    cfg.name.eq_ignore_ascii_case(SERVER)
        || cfg.args.iter().any(|a| {
            let p = Path::new(a);
            p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("run_server.py"))
                && p.parent().is_some_and(is_server_dir)
        })
}

/// Записывает сервер в реестр пользователя. `Ok(false)` — он уже там, настройки не тронуты.
pub fn register() -> Result<bool, String> {
    let mut reg = McpRegistry::load(None);
    if reg.servers.iter().any(is_arma) {
        return Ok(false);
    }
    reg.servers.push(preset()?);
    reg.save()?;
    Ok(true)
}

/// Встроенный плагин и его проверка SQF и конфигов.
const CHECKER: (&str, &str) = ("bf-arma3", "sqf_check");
/// Проверка идёт после каждой правки, поэтому долгой быть не должна.
const CHECK_SECS: u64 = 12;

/// Скрипт или конфиг Arma. `.hpp` и `.cpp` бывают и у обычного C++, поэтому для них рядом (в
/// папке файла или выше, до корня проекта) должны быть признаки миссии или мода.
fn is_arma_source(root: &Path, file: &Path) -> bool {
    let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "sqf" | "ext" => return true,
        "hpp" | "cpp" => {}
        _ => return false,
    }
    let scripts = |dir: &Path| {
        fs::read_dir(dir).into_iter().flatten().flatten().take(2000).any(|e| {
            Path::new(&e.file_name()).extension().is_some_and(|x| x.eq_ignore_ascii_case("sqf"))
        })
    };
    file.ancestors().skip(1).take_while(|dir| dir.starts_with(root)).any(|dir| {
        dir.join("description.ext").is_file()
            || dir.join("mission.sqm").is_file()
            || crate::read_file(&dir.join("config.cpp")).is_ok_and(|t| t.to_lowercase().contains("cfgpatches"))
            || scripts(dir)
    })
}

/// Замечания статической проверки к только что изменённому файлу: маленькая модель иначе
/// объявляет непроверенный код рабочим. `None` — файл не от Arma или плагин выключен; сбой самой
/// проверки правку не портит.
pub fn check_edited(root: &Path, file: &Path, stop: &AtomicBool) -> Option<String> {
    let (root, file) = (plain_path(root), plain_path(file));
    if !is_arma_source(&root, &file) {
        return None;
    }
    let list = plugins::load_plugins(None);
    // без доверия пользователя плагин сам не запускается
    let plugin = list.iter().find(|p| p.id == CHECKER.0 && p.enabled && p.builtin && p.trusted)?;
    let tool = plugin.tools.iter().find(|t| t.name == CHECKER.1)?;
    let tool = PluginTool { timeout_secs: CHECK_SECS, ..tool.clone() };
    let rel = file.strip_prefix(&root).ok()?.to_string_lossy().replace('\\', "/");
    let res = plugins::run_tool(plugin, &tool, &serde_json::json!({"path": rel}), &root, stop);
    Some(check_note(res))
}

/// Ответ проверки для модели. Первая строка вывода — «Проверено файлов: N, замечаний: M», дальше
/// по замечанию на строку, последняя — оговорка.
fn check_note(res: Result<String, String>) -> String {
    let failed = "[static check] The checker did not finish, so this code is not checked.";
    let Ok(out) = res else { return failed.into() };
    let (head, rest) = out.split_once('\n').unwrap_or((&out, ""));
    let count = head.trim().strip_prefix("Проверено файлов:").and_then(|h| h.rsplit_once(": ")).and_then(|(_, n)| n.trim().parse::<usize>().ok());
    match count {
        None => failed.into(),
        Some(0) => "[static check] Nothing found. This is not a run in the game.".into(),
        Some(n) => format!(
            "[static check] Findings: {n}. Some may be false: compare each with the code and fix the real ones before you finish.\n{}",
            clip_chars(rest.trim(), 2500)
        ),
    }
}

/// Что с сервером Arma 3 на этом компьютере.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// Папка сервера.
    pub found: Option<PathBuf>,
    /// Есть в реестре MCP пользователя.
    pub registered: bool,
    /// Ответ сервера: число инструментов или причина отказа. `None` — не спрашивали.
    pub reachable: Option<Result<usize, String>>,
}

/// `probe` запускает сервер, но только включённый в реестре: подключает его человек.
pub fn status(probe: bool) -> Status {
    let cfg = McpRegistry::load(None).servers.into_iter().find(is_arma);
    let reachable = cfg
        .as_ref()
        .filter(|c| probe && c.enabled)
        .map(|c| mcp::list_tools(c, None).map(|t| t.len()));
    Status { found: locate(), registered: cfg.is_some(), reachable }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Ответ `tools/list` настоящего сервера (53 инструмента).
    const SERVER_TOOLS: &str = "list_missions read_rpt lint workspace_copy pbo_unpack pbo_pack workspace_list \
        workspace_read index_mods lookup_class lookup_command propose_edit propose_install propose_uninstall \
        apply_approved pending_list installs_list changelog find_classes class_info class_tree patch_info \
        lookup_function index_status import_commands preset_list preset_mods check_config check_mission \
        hemtt_check recipe scaffold snippet bridge_status bridge_build bridge_exec bridge_snapshot \
        bridge_dump_commands eden_state eden_create eden_set eden_get eden_delete eden_connect eden_select \
        eden_camera eden_list eden_groups eden_save eden_attributes war_status war_sitrep war_orders";

    #[test]
    fn only_arma_sources_are_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let put = |rel: &str, text: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
            p
        };
        assert!(is_arma_source(root, &put("a/x.SQF", "")));
        assert!(is_arma_source(root, &put("d/description.ext", "")));
        // обычный C++, в том числе со своим config.cpp
        assert!(!is_arma_source(root, &put("cpp/src/main.cpp", "")));
        put("cpp/config.cpp", "int main() {}");
        assert!(!is_arma_source(root, &put("cpp/src/main.hpp", "")));
        assert!(!is_arma_source(root, &put("d/readme.md", "")));
        // мод: config.cpp с CfgPatches выше по дереву; скрипт рядом
        put("mod/config.cpp", "class cfgPatches {};");
        assert!(is_arma_source(root, &put("mod/ui/dialog.hpp", "")));
        put("fn/fn_a.sqf", "");
        assert!(is_arma_source(root, &put("fn/macros.hpp", "")));
    }

    #[test]
    fn checker_output_becomes_a_short_note() {
        let ok = |s: &str| check_note(Ok(s.into()));
        assert!(ok("Проверено файлов: 1, замечаний: 0\nоговорка").contains("Nothing found"));
        let bad = ok("Проверено файлов: 1, замечаний: 2\na.sqf:3: [скобки] x\na.sqf:5: [=] y\nоговорка");
        assert!(bad.starts_with("[static check] Findings: 2.") && bad.contains("a.sqf:3: [скобки] x"), "{bad}");
        for broken in [ok("exit=1\nОшибка: нет"), ok(""), ok("(остановлено: дольше 12 с)"), check_note(Err("нет powershell".into()))] {
            assert!(broken.contains("not checked"), "{broken}");
        }
    }

    fn fake_server(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir.join("arma_mcp")).unwrap();
        fs::write(dir.join("run_server.py"), "").unwrap();
        plain_path(&fs::canonicalize(dir).unwrap())
    }

    #[test]
    fn tool_lists_match_the_server_and_do_not_overlap() {
        let real: BTreeSet<&str> = SERVER_TOOLS.split_whitespace().collect();
        assert_eq!(real.len(), 53);
        for list in [READ_ONLY, CONFIRM, FEATURED] {
            let unique: BTreeSet<&str> = list.iter().copied().collect();
            assert_eq!(unique.len(), list.len(), "повтор в списке");
            assert!(unique.is_subset(&real), "нет на сервере: {:?}", unique.difference(&real));
        }
        assert!(READ_ONLY.iter().all(|t| !CONFIRM.contains(t)), "чтение не может требовать подтверждения");
        // меняющее игру никогда не должно попасть в «только чтение»
        for t in &real {
            let acts = ["propose", "apply", "eden_create", "eden_set", "eden_delete", "war_orders", "bridge_exec"]
                .iter()
                .any(|p| t.starts_with(p));
            assert!(!(acts && READ_ONLY.contains(t)), "{t}");
        }
    }

    #[test]
    fn preset_runs_the_script_by_absolute_path_and_keeps_confirmations() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fake_server(&tmp.path().join("srv"));
        let cfg = preset_for(&dir);
        assert!(Path::new(&cfg.args[0]).is_absolute() && Path::new(&cfg.args[0]).is_file());
        assert!(cfg.trusted && cfg.enabled && cfg.timeout_secs == 150);
        assert!(is_arma(&McpServerConfig { name: "моя арма".into(), ..cfg.clone() }));
        assert!(cfg.description.chars().count() <= 100, "промпт обрежет описание");
        // то, что меняет игру, спрашивает человека и у доверенного сервера
        let tool = |n: &str| mcp::McpToolInfo {
            server: SERVER.into(),
            name: n.into(),
            description: String::new(),
            schema: serde_json::json!({}),
            read_only: READ_ONLY.contains(&n),
        };
        let tools = SERVER_TOOLS.split_whitespace().map(tool).collect();
        let cat = mcp::Catalog { servers: vec![(cfg, tools)], ..Default::default() };
        assert_eq!(cat.access(SERVER, "read_rpt"), mcp::Access::Read);
        assert_eq!(cat.access(SERVER, "propose_edit"), mcp::Access::Ask);
        assert_eq!(cat.access(SERVER, "bridge_exec"), mcp::Access::Confirm);
        assert_eq!(cat.access(SERVER, "war_orders"), mcp::Access::Confirm);
    }

    #[test]
    fn search_prefers_the_known_folder_and_stays_shallow() {
        let tmp = tempfile::tempdir().unwrap();
        let desktop = tmp.path().join("Desktop");
        let near = fake_server(&desktop.join("ai").join("srv"));
        fake_server(&desktop.join("a").join("b").join("c").join("deep"));
        let roots = [(desktop.clone(), 2)];
        assert_eq!(locate_in([], &roots), Some(near.clone()));
        assert_eq!(locate_in([], &[(desktop.join("a"), 2)]), None, "глубже двух уровней не ищем");
        let chosen = fake_server(&tmp.path().join("chosen"));
        assert_eq!(locate_in([chosen.join("run_server.py")], &roots), Some(chosen));
        assert_eq!(locate_in([tmp.path().join("нет")], &roots), Some(near), "устаревшая настройка не мешает поиску");
    }

    #[cfg(windows)]
    #[test]
    fn moved_folder_is_found_through_the_link_left_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let desktop = tmp.path().join("Desktop");
        let moved = desktop.join("work").join("projects").join("ai");
        let server = fake_server(&moved.join("srv"));
        for (link, to) in [("ai", &moved), ("loop", &desktop)] {
            let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(desktop.join(link)).arg(to).output();
            assert!(made.unwrap().status.success());
        }
        assert_eq!(locate_in([], &[(desktop, 2)]), Some(server));
    }

    /// Живая сверка имён: `BLACKFOX_ARMA3_MCP` указывает на сервер.
    #[test]
    fn live_server_has_every_listed_tool() {
        let Some(dir) = std::env::var_os(ENV_DIR).and_then(|p| server_dir(Path::new(&p))) else { return };
        let cfg = preset_for(&dir);
        let tools = mcp::list_tools(&cfg, None).unwrap();
        mcp::disconnect(&cfg);
        for name in READ_ONLY.iter().chain(CONFIRM).chain(FEATURED) {
            assert!(tools.iter().any(|t| t.name == *name), "{name}");
        }
        assert_eq!(tools.len(), SERVER_TOOLS.split_whitespace().count(), "список инструментов сервера изменился");
    }
}
