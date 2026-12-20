//! Расширяемость, память и инструкции:
//! - `BFCODE.md` / `CLAUDE.md` / `AGENTS.md` и `Preferences`
//! - `Memory` (заметки по репозиторию, переживают сессию)
//! - Скиллы (встроенные + `.bfcode/skills/*/SKILL.md` + `.claude/skills/*/SKILL.md`)
//! - Субагенты (встроенные + `.bfcode/agents/*.md` + `.claude/agents/*.md`)
//! - Хуки (`.bfcode/settings.json`: `PreToolUse`, `PostToolUse`, `AfterEdit`, `SessionStart`, `TurnComplete`, `PreCommit`)
//! - MCP-коннекторы (реальный stdio JSON-RPC 2.0 клиент: `initialize`, `tools/list`, `tools/call`)
//! - Плагины и моды (каталог локальных плагинов, темы, статус-строка, пользовательские slash-команды)

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::util::{atomic_write, bfcode_home, configure_no_window, new_id, now_unix, run_cmd, sha256_hex};

// --- Инструкции и память ---

#[derive(Debug, Clone, Default)]
pub struct InstructionsBundle {
    pub global_bfcode: String,
    pub global_claude: String,
    pub project_md: String,
    pub preferences: String,
    pub memory_notes: Vec<MemoryNote>,
}

impl InstructionsBundle {
    pub fn load(project_root: &Path, include_claude: bool) -> Self {
        let global_bfcode = read_opt(&bfcode_home().join("BFCODE.md"));
        let global_claude = if include_claude {
            user_home()
                .map(|h| read_opt(&h.join(".claude").join("CLAUDE.md")))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let mut project_parts = Vec::new();
        for name in ["BFCODE.md", "CLAUDE.md", "AGENTS.md"] {
            let p = project_root.join(name);
            if name == "CLAUDE.md" && !include_claude {
                continue;
            }
            let content = read_opt(&p);
            if !content.trim().is_empty() {
                project_parts.push(format!("## {name}\n{}", content.trim()));
            }
        }
        let preferences = read_opt(&bfcode_home().join("preferences.md"));
        let memory_notes = MemoryStore::load(project_root).notes;
        Self {
            global_bfcode,
            global_claude,
            project_md: project_parts.join("\n\n"),
            preferences,
            memory_notes,
        }
    }

    pub fn render_for_prompt(&self) -> String {
        let mut out = String::new();
        if !self.preferences.trim().is_empty() {
            out.push_str("\n[User Preferences]\n");
            out.push_str(self.preferences.trim());
            out.push('\n');
        }
        if !self.global_bfcode.trim().is_empty() {
            out.push_str("\n[Global BFCODE.md]\n");
            out.push_str(self.global_bfcode.trim());
            out.push('\n');
        }
        if !self.global_claude.trim().is_empty() {
            out.push_str("\n[Global CLAUDE.md]\n");
            out.push_str(self.global_claude.trim());
            out.push('\n');
        }
        if !self.project_md.trim().is_empty() {
            out.push_str("\n[Project Instructions]\n");
            out.push_str(self.project_md.trim());
            out.push('\n');
        }
        if !self.memory_notes.is_empty() {
            out.push_str("\n[Repository Memory]\n");
            for n in self.memory_notes.iter().take(20) {
                out.push_str(&format!("- {}: {}\n", n.key, n.value));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryNote {
    pub id: String,
    pub key: String,
    pub value: String,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryStore {
    #[serde(default)]
    pub notes: Vec<MemoryNote>,
}

impl MemoryStore {
    fn path_for(project_root: &Path) -> PathBuf {
        let hash = &sha256_hex(project_root.to_string_lossy().to_lowercase().as_bytes())[..16];
        bfcode_home().join("memory").join(format!("{hash}.json"))
    }

    pub fn load(project_root: &Path) -> Self {
        fs::read_to_string(Self::path_for(project_root))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, project_root: &Path) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&Self::path_for(project_root), &data).map_err(|e| e.to_string())
    }

    pub fn upsert(&mut self, key: String, value: String) {
        if let Some(n) = self.notes.iter_mut().find(|n| n.key.eq_ignore_ascii_case(&key)) {
            n.value = value;
            n.updated_at = now_unix();
        } else {
            self.notes.push(MemoryNote {
                id: new_id("mem"),
                key,
                value,
                updated_at: now_unix(),
            });
        }
    }
}

// --- Скиллы ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDef {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub source: String, // "builtin" | path
    /// Подстроки (в нижнем регистре), по которым скилл подбирается к задаче сам.
    #[serde(default)]
    pub triggers: Vec<String>,
}

fn triggers_of(meta: &BTreeMap<String, String>) -> Vec<String> {
    meta.get("triggers")
        .map(|t| {
            t.split(',')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Скиллы, подходящие к тексту задачи, по убыванию числа совпавших триггеров.
pub fn match_skills<'a>(skills: &'a [SkillDef], text: &str) -> Vec<(usize, &'a SkillDef)> {
    let low = text.to_lowercase();
    let mut hits: Vec<(usize, &SkillDef)> = skills
        .iter()
        .map(|s| (s.triggers.iter().filter(|t| low.contains(t.as_str())).count(), s))
        .filter(|(n, _)| *n > 0)
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    hits
}

pub fn load_skills(project_root: &Path, include_claude: bool) -> Vec<SkillDef> {
    let mut skills = builtin_skills();
    let mut dirs = vec![bfcode_home().join("skills")];
    // скиллы из включённых плагинов: <плагин>/skills/<имя>/SKILL.md
    dirs.extend(crate::plugins::skill_dirs(Some(project_root)));
    dirs.push(project_root.join(".bfcode").join("skills"));
    if include_claude {
        if let Some(h) = user_home() {
            dirs.push(h.join(".claude").join("skills"));
        }
        dirs.push(project_root.join(".claude").join("skills"));
    }
    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let p = entry.path().join("SKILL.md");
            if !p.is_file() {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                let (meta, body) = parse_frontmatter(&raw);
                let fallback_name = entry.file_name().to_string_lossy().into_owned();
                let name = meta.get("name").cloned().unwrap_or(fallback_name);
                let description = meta.get("description").cloned().unwrap_or_default();
                if let Some(pos) = skills.iter().position(|s| s.name == name) {
                    skills.remove(pos);
                }
                skills.push(SkillDef {
                    name,
                    description,
                    instructions: body,
                    source: p.to_string_lossy().into_owned(),
                    triggers: triggers_of(&meta),
                });
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Встроенные скиллы: `assets/skills.md`, разделы через строку `%%%`.
const BUILTIN_SKILLS: &str = include_str!("../assets/skills.md");

fn builtin_skills() -> Vec<SkillDef> {
    let mut out = Vec::new();
    let mut chunk = String::new();
    let mut flush = |chunk: &mut String| {
        let raw = std::mem::take(chunk);
        if raw.trim().is_empty() {
            return;
        }
        let (meta, body) = parse_frontmatter(raw.trim());
        if let Some(name) = meta.get("name") {
            out.push(SkillDef {
                name: name.clone(),
                description: meta.get("description").cloned().unwrap_or_default(),
                instructions: body,
                source: "builtin".into(),
                triggers: triggers_of(&meta),
            });
        }
    };
    for line in BUILTIN_SKILLS.lines() {
        if line.trim_end() == "%%%" {
            flush(&mut chunk);
        } else {
            chunk.push_str(line.trim_end_matches('\r'));
            chunk.push('\n');
        }
    }
    flush(&mut chunk);
    out
}

#[cfg(test)]
mod skill_tests {
    use super::*;

    #[test]
    fn builtin_skills_parse_with_triggers() {
        let s = builtin_skills();
        assert!(s.len() >= 30, "скиллов {}", s.len());
        assert!(s.iter().all(|k| !k.description.is_empty() && !k.instructions.is_empty()));
        let debug = s.iter().find(|k| k.name == "debug").unwrap();
        assert!(debug.triggers.iter().any(|t| t == "traceback"));
        let hits = match_skills(&s, "Почему падает с panic в main.rs?");
        assert_eq!(hits.first().map(|h| h.1.name.as_str()), Some("debug"));
    }
}

// --- Субагенты ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentDef {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub read_only: bool,
    pub source: String,
}

pub fn load_subagents(project_root: &Path, include_claude: bool) -> Vec<SubagentDef> {
    let mut out = vec![
        SubagentDef {
            name: "explore".into(),
            description: bflink_i18n::tr("Быстрый исследователь кода и документов (только чтение)").into(),
            system_prompt: "You are a read-only research subagent. Find exact files, symbols, and facts concisely.".into(),
            read_only: true,
            source: "builtin".into(),
        },
        SubagentDef {
            name: "reviewer".into(),
            description: bflink_i18n::tr("Ревьюер кода и безопасности").into(),
            system_prompt: "You are a strict code and security reviewer. Focus on real bugs, edge cases, and regressions.".into(),
            read_only: true,
            source: "builtin".into(),
        },
        SubagentDef {
            name: "writer".into(),
            description: bflink_i18n::tr("Редактор и автор текстов/документации").into(),
            system_prompt: "You are a skilled editor and technical writer. Produce clear, engaging, well-structured prose.".into(),
            read_only: false,
            source: "builtin".into(),
        },
        SubagentDef {
            name: "doc-editor".into(),
            description: bflink_i18n::tr("Специалист по DOCX/XLSX/PDF/PPTX и таблицам").into(),
            system_prompt: "You specialize in documents, spreadsheets, PDFs, presentations, and archives.".into(),
            read_only: false,
            source: "builtin".into(),
        },
        SubagentDef {
            name: "analyst".into(),
            description: bflink_i18n::tr("Аналитик данных, CSV/XLSX и отчётов").into(),
            system_prompt: "Analyze structured data carefully, verify totals and anomalies, and summarize concisely.".into(),
            read_only: true,
            source: "builtin".into(),
        },
    ];
    let mut dirs = vec![
        bfcode_home().join("agents"),
        project_root.join(".bfcode").join("agents"),
    ];
    if include_claude {
        if let Some(h) = user_home() {
            dirs.push(h.join(".claude").join("agents"));
        }
        dirs.push(project_root.join(".claude").join("agents"));
    }
    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                let (meta, body) = parse_frontmatter(&raw);
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("agent").to_string();
                let name = meta.get("name").cloned().unwrap_or(stem);
                let description = meta.get("description").cloned().unwrap_or_default();
                let read_only = meta
                    .get("tools")
                    .is_some_and(|t| !t.contains("Write") && !t.contains("Edit") && !t.contains("Bash"));
                if let Some(pos) = out.iter().position(|a| a.name == name) {
                    out.remove(pos);
                }
                out.push(SubagentDef {
                    name,
                    description,
                    system_prompt: body,
                    read_only,
                    source: p.to_string_lossy().into_owned(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

// --- Хуки ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookEvent {
    SessionStart,
    PreToolUse,
    PostToolUse,
    AfterEdit,
    TurnComplete,
    PreCommit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookRule {
    pub event: String, // "SessionStart" | "PreToolUse" | "PostToolUse" | "AfterEdit" | "TurnComplete" | "PreCommit"
    #[serde(default)]
    pub matcher: String, // пусто или подстрока имени действия/файла
    pub command: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HooksConfig {
    #[serde(default)]
    pub hooks: Vec<HookRule>,
}

impl HooksConfig {
    pub fn load(project_root: &Path) -> Self {
        let proj = project_root.join(".bfcode").join("settings.json");
        let glob = bfcode_home().join("hooks.json");
        let mut all = Vec::new();
        for p in [glob, proj] {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(cfg) = serde_json::from_str::<HooksConfig>(&raw) {
                    all.extend(cfg.hooks);
                }
            }
        }
        Self { hooks: all }
    }

    pub fn save_project(&self, project_root: &Path) -> Result<(), String> {
        let p = project_root.join(".bfcode").join("settings.json");
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&p, &data).map_err(|e| e.to_string())
    }

    /// Выполняет все подходящие хуки события. Возвращает лог вывода.
    pub fn fire(&self, event: &str, target: &str, cwd: &Path) -> Vec<String> {
        let mut logs = Vec::new();
        for rule in &self.hooks {
            if !rule.enabled || !rule.event.eq_ignore_ascii_case(event) {
                continue;
            }
            if !rule.matcher.trim().is_empty()
                && !target.to_lowercase().contains(&rule.matcher.to_lowercase())
            {
                continue;
            }
            let cmd = rule.command.replace("{{target}}", target);
            let out = run_cmd(
                "powershell",
                &["-NoProfile".into(), "-Command".into(), cmd],
                Some(cwd),
                None,
                Duration::from_secs(20),
                None,
            );
            match out {
                Ok(r) => logs.push(bflink_i18n::trs(format!("Хук {event} (exit={}): {}", r.code, r.combined().trim()))),
                Err(e) => logs.push(bflink_i18n::trs(format!("Хук {event}: ошибка {e}"))),
            }
        }
        logs
    }
}

// --- MCP-коннекторы (реальный stdio JSON-RPC 2.0 клиент) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub server: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpRegistry {
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
}

impl McpRegistry {
    fn path() -> PathBuf {
        bfcode_home().join("mcp.json")
    }

    pub fn load(project_root: Option<&Path>) -> Self {
        let mut servers = Vec::new();
        if let Ok(raw) = fs::read_to_string(Self::path()) {
            if let Ok(r) = serde_json::from_str::<McpRegistry>(&raw) {
                servers.extend(r.servers);
            }
        }
        if let Some(root) = project_root {
            let local = root.join(".bfcode").join("mcp.json");
            if let Ok(raw) = fs::read_to_string(local) {
                if let Ok(r) = serde_json::from_str::<McpRegistry>(&raw) {
                    for s in r.servers {
                        if let Some(pos) = servers.iter().position(|x| x.name == s.name) {
                            servers[pos] = s;
                        } else {
                            servers.push(s);
                        }
                    }
                }
            }
        }
        Self { servers }
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&Self::path(), &data).map_err(|e| e.to_string())
    }

    /// Импортирует список stdio MCP-серверов из `.mcp.json` проекта (по явной кнопке).
    pub fn import_from_file(&mut self, path: &Path) -> Result<usize, String> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let Some(map) = v["mcpServers"].as_object() else {
            return Err(bflink_i18n::tr("В файле нет ключа mcpServers").into());
        };
        let mut count = 0;
        for (name, cfg) in map {
            let Some(command) = cfg["command"].as_str() else { continue };
            let args = cfg["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let env = cfg["env"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let server = McpServerConfig {
                name: name.clone(),
                command: command.into(),
                args,
                env,
                enabled: true,
            };
            if let Some(pos) = self.servers.iter().position(|s| s.name == *name) {
                self.servers[pos] = server;
            } else {
                self.servers.push(server);
            }
            count += 1;
        }
        let _ = self.save();
        Ok(count)
    }
}

/// Однократный вызов stdio MCP сервера (`tools/list` или `tools/call`).
pub fn mcp_stdio_request(
    server: &McpServerConfig,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let mut cmd = Command::new(&server.command);
    cmd.args(&server.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in &server.env {
        cmd.env(k, v);
    }
    configure_no_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| bflink_i18n::trs(format!("MCP {}: не удалось запустить {}: {e}", server.name, server.command)))?;
    let res = mcp_exchange(&mut child, method, params);
    let _ = child.kill();
    let _ = child.wait();
    res
}

fn mcp_exchange(child: &mut Child, method: &str, params: Value) -> Result<Value, String> {
    let mut stdin = child.stdin.take().ok_or(bflink_i18n::tr("MCP stdin недоступен"))?;
    let stdout = child.stdout.take().ok_or(bflink_i18n::tr("MCP stdout недоступен"))?;
    let mut reader = BufReader::new(stdout);
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "bfcode", "version": "0.2.0" }
        }
    });
    writeln!(stdin, "{init}").map_err(|e| e.to_string())?;
    stdin.flush().map_err(|e| e.to_string())?;
    let _ = read_jsonrpc_id(&mut reader, 1)?;
    let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    writeln!(stdin, "{notif}").map_err(|e| e.to_string())?;
    let req = json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params });
    writeln!(stdin, "{req}").map_err(|e| e.to_string())?;
    stdin.flush().map_err(|e| e.to_string())?;
    read_jsonrpc_id(&mut reader, 2)
}

fn read_jsonrpc_id(reader: &mut BufReader<std::process::ChildStdout>, id: u64) -> Result<Value, String> {
    let mut line = String::new();
    for _ in 0..100 {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(bflink_i18n::tr("MCP-сервер закрыл соединение").into());
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if v["id"].as_u64() == Some(id) {
            if let Some(err) = v.get("error") {
                return Err(format!("MCP error: {err}"));
            }
            return Ok(v["result"].clone());
        }
    }
    Err(bflink_i18n::tr("MCP не ответил на запрос").into())
}

pub fn mcp_list_tools(server: &McpServerConfig) -> Result<Vec<McpToolInfo>, String> {
    let res = mcp_stdio_request(server, "tools/list", json!({}))?;
    let tools = res["tools"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    Some(McpToolInfo {
                        server: server.name.clone(),
                        name: t["name"].as_str()?.to_string(),
                        description: t["description"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(tools)
}

// --- Плагины и моды: см. `crate::plugins` (скрипты, команды, скиллы, доверие) ---

pub use crate::plugins::{load_plugins, PluginDef};

// --- Вспомогательные функции ---

fn read_opt(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn parse_frontmatter(raw: &str) -> (BTreeMap<String, String>, String) {
    let mut meta = BTreeMap::new();
    let trimmed = raw.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed.strip_prefix("---") {
        if let Some(end) = rest.find("\n---") {
            let head = &rest[..end];
            let body = rest[end + 4..].trim().to_string();
            for line in head.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    meta.insert(
                        k.trim().to_lowercase(),
                        v.trim().trim_matches('"').trim_matches('\'').to_string(),
                    );
                }
            }
            return (meta, body);
        }
    }
    (meta, raw.trim().to_string())
}
