//! Расширяемость, память и инструкции:
//! - `BFCODE.md` / `CLAUDE.md` / `AGENTS.md` и `Preferences`
//! - `Memory` (заметки по репозиторию, переживают сессию)
//! - Скиллы (встроенные + `.bfcode/skills/*/SKILL.md` + `.claude/skills/*/SKILL.md`)
//! - Субагенты (встроенные + `.bfcode/agents/*.md` + `.claude/agents/*.md`)
//! - Хуки (`.bfcode/settings.json`: `PreToolUse`, `PostToolUse`, `AfterEdit`, `SessionStart`, `TurnComplete`, `PreCommit`)
//! - Реестр MCP-серверов (`mcp.json`; клиент — `crate::mcp`)
//! - Плагины и моды (каталог локальных плагинов, темы, статус-строка, пользовательские slash-команды)

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::clip_output;
use crate::util::{atomic_write, bfcode_home, new_id, now_unix, run_cmd_env, sha256_hex};

// --- Инструкции и память ---

/// Предел одного блока инструкций в промпте: длинный файл не должен вытеснить задачу.
const GLOBAL_CHARS: usize = 2000;
const PROJECT_CHARS: usize = 6000;
const NOTE_CHARS: usize = 400;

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

    /// Убирает личные инструкции пользователя (общие для всех проектов): в них бывают сведения
    /// о нём самом, а чужому серверу нужна только задача. `true` — было что убирать.
    pub fn drop_personal(&mut self) -> bool {
        let personal = [&mut self.preferences, &mut self.global_bfcode, &mut self.global_claude];
        let mut any = false;
        for text in personal {
            any |= !std::mem::take(text).trim().is_empty();
        }
        any
    }

    pub fn render_for_prompt(&self) -> String {
        let mut out = String::new();
        for (title, text, limit) in [
            ("User Preferences", &self.preferences, GLOBAL_CHARS),
            ("Global BFCODE.md", &self.global_bfcode, GLOBAL_CHARS),
            ("Global CLAUDE.md", &self.global_claude, GLOBAL_CHARS),
            ("Project Instructions", &self.project_md, PROJECT_CHARS),
        ] {
            let text = text.trim();
            if !text.is_empty() {
                out.push_str(&format!("\n[{title}]\n{}\n", clip_output(text, limit)));
            }
        }
        if !self.memory_notes.is_empty() {
            out.push_str("\n[Repository Memory]\n");
            for n in self.memory_notes.iter().take(20) {
                out.push_str(&format!("- {}: {}\n", n.key, clip_output(&n.value, NOTE_CHARS)));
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
    /// Начала слов (в нижнем регистре), по которым скилл подбирается к задаче сам; `+слово` — контекст.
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

/// Триггер ищется с начала слова: `tar` не должен находиться в `start`, а `лаг` — в «плагин».
/// У коротких (до 4 букв) проверяется и конец: `ace` — не `aced`, `арма` — не «арматура»,
/// но русское окончание до двух букв допустимо («тест» → «тестов»).
fn trigger_hit(low: &str, trigger: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let short = trigger.chars().count() <= 4;
    low.match_indices(trigger).any(|(at, _)| {
        if trigger.starts_with(char::is_alphanumeric) && low[..at].ends_with(word) {
            return false;
        }
        let rest = &low[at + trigger.len()..];
        let tail = rest.chars().take_while(|c| word(*c)).count();
        !short || if trigger.is_ascii() { tail == 0 || (tail == 1 && rest.starts_with('s')) } else { tail <= 2 }
    })
}

/// Скиллы, подходящие к тексту задачи, по убыванию числа совпавших триггеров.
///
/// Триггер с `+` — слово-контекст. Если такие у скилла есть, он подходит только вместе с одним
/// из них: «возрождение» относится к Arma лишь рядом с «арма». Найденный контекст добавляет
/// к счёту единицу, чтобы узкая тема побеждала общий скилл с тем же числом слов.
pub fn match_skills<'a>(skills: &'a [SkillDef], text: &str) -> Vec<(usize, &'a SkillDef)> {
    let low = text.to_lowercase();
    let score = |s: &SkillDef| {
        let (context, words): (Vec<&str>, Vec<&str>) =
            s.triggers.iter().map(String::as_str).partition(|t| t.starts_with('+'));
        let found = words.iter().filter(|t| trigger_hit(&low, t)).count();
        if context.is_empty() || found == 0 {
            return found;
        }
        if context.iter().any(|t| trigger_hit(&low, &t[1..])) { found + 1 } else { 0 }
    };
    let mut hits: Vec<(usize, &SkillDef)> = skills.iter().map(|s| (score(s), s)).filter(|(n, _)| *n > 0).collect();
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

/// Встроенные скиллы: `assets/skills.md` и темы Arma 3, разделы через строку `%%%`.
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
    for line in BUILTIN_SKILLS.lines().chain(["%%%"]).chain(crate::arma::SKILLS.lines()) {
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

#[cfg(test)]
mod agent_tests {
    use serde_json::json;

    use super::*;

    fn agent(head: &str) -> SubagentDef {
        SubagentDef::parse(&format!("---\nname: a\n{head}\n---\nРоль"), "file", "test")
    }

    #[test]
    fn builtin_readers_cannot_change_anything() {
        let list = builtin_agents(BUILTIN_AGENTS);
        for a in &list {
            assert!(!a.description.is_empty() && !a.system_prompt.is_empty(), "{}", a.name);
            assert_eq!(a.read_only, matches!(a.name.as_str(), "explore" | "reviewer" | "analyst"), "{}", a.name);
            assert_eq!(a.check("write", &Value::Null, false).is_ok(), !a.read_only);
            assert!(a.check("read", &Value::Null, true).is_ok());
        }
    }

    #[test]
    fn old_agent_file_keeps_working() {
        let a = SubagentDef::parse("---\nname: old\ndescription: d\nread_only: true\n---\nРоль", "x", "s");
        assert_eq!((a.name.as_str(), a.read_only, a.system_prompt.trim()), ("old", true, "Роль"));
        assert!(a.tools.is_none() && a.mcp.is_none() && a.skills.is_empty() && a.max_steps.is_none());
        // без заголовка: имя — от файла, ограничений нет
        let b = SubagentDef::parse("Просто роль", "file", "s");
        assert_eq!(b.name, "file");
        assert!(b.check("shell", &Value::Null, false).is_ok());
    }

    #[test]
    fn tool_list_limits_the_agent() {
        let a = agent("tools: [Read, Grep, mcp__Arma3__lint]\nskills:\n  - debug\n  - review\nmax_steps: 900");
        assert_eq!((a.skills.len(), a.max_steps), (2, Some(50)));
        assert!(a.check("read", &Value::Null, true).is_ok() && a.check("grep", &Value::Null, true).is_ok());
        assert!(a.check("shell", &Value::Null, false).is_err());
        assert!(a.check("done", &Value::Null, true).is_ok());
        let call = |server: &str, tool: &str| json!({"server": server, "tool": tool});
        assert!(a.check("mcp_call", &call("arma3", "lint"), true).is_ok());
        assert!(a.check("mcp_call", &call("arma3", "bridge_exec"), true).is_err());
        assert!(a.check("mcp_call", &call("other", "lint"), true).is_err());
        assert!(!a.allows_server("other"));
        // только читающие инструменты — значит, агент только читает
        assert!(agent("tools: Read, Grep").read_only);
        assert!(!agent("tools: Read, Bash").read_only);
        assert!(!agent("tools: \"*\"").read_only && agent("tools: \"*\"").tools.is_none());
    }

    #[test]
    fn server_list_limits_mcp() {
        let a = agent("mcp: [arma3]\nread_only: true");
        assert!(a.allows_server("Arma3") && !a.allows_server("other"));
        // чтение или запись — решает сам инструмент
        let call = json!({"server": "arma3", "tool": "x"});
        assert!(a.check("mcp_call", &call, true).is_ok() && a.check("mcp_call", &call, false).is_err());
        assert!(!agent("mcp: none").allows_server("arma3"));
    }

    #[test]
    fn instruction_blocks_are_clipped() {
        let mut b = InstructionsBundle {
            global_claude: "личное ".repeat(5000),
            project_md: "проект ".repeat(9000),
            ..Default::default()
        };
        let text = b.render_for_prompt();
        assert!(text.chars().count() < GLOBAL_CHARS + PROJECT_CHARS + 500);
        assert!(b.drop_personal());
        let text = b.render_for_prompt();
        assert!(!text.contains("личное") && text.contains("проект"));
        assert!(!b.drop_personal(), "убирать больше нечего");
    }
}

// --- Субагенты ---

/// Субагент: своя роль и пределы. Те же пределы действуют, если агент выбран для всей сессии.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubagentDef {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    /// Действия, которые что-то меняют, запрещены, а не только не рекомендуются.
    pub read_only: bool,
    pub source: String,
    /// Разрешённые действия и инструменты MCP (`сервер/инструмент`, `сервер/*`); `None` — все.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    /// Доступные серверы MCP; `None` — все включённые.
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    /// Скиллы, инструкции которых агент получает сразу.
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub max_steps: Option<usize>,
}

/// Действия, без которых агент не может ни думать, ни закончить: список `tools` их не касается.
const ALWAYS_ALLOWED: [&str; 11] =
    ["done", "calc", "now", "env_info", "tool_help", "skill_list", "skill_load", "tasks", "chapter", "plan", "list_agents"];

impl SubagentDef {
    /// Разбирает файл агента: заголовок `---` и промпт. Поля `tools`, `mcp`, `skills`,
    /// `max_steps` и `read_only` необязательны; имена инструментов понимаются и в виде
    /// `Read, Grep, mcp__server__tool`.
    pub fn parse(raw: &str, fallback_name: &str, source: &str) -> Self {
        let (meta, body) = parse_frontmatter(raw);
        let list = |key: &str| {
            meta.get(key).map(|v| {
                v.split(',')
                    .map(|x| x.trim().trim_matches(['"', '\'']).to_string())
                    .filter(|x| !x.is_empty() && !x.eq_ignore_ascii_case("none"))
                    .collect::<Vec<_>>()
            })
        };
        let tools = list("tools")
            .filter(|l| !l.is_empty() && !l.iter().any(|t| t == "*" || t.eq_ignore_ascii_case("all")))
            .map(|l| l.iter().flat_map(|t| tool_names(t)).collect::<Vec<_>>());
        let flag = ["read_only", "readonly", "read-only"].iter().find_map(|k| meta.get(*k));
        let read_only = match flag {
            Some(v) => matches!(v.to_lowercase().as_str(), "true" | "yes" | "1"),
            // без явной отметки: разрешены только читающие действия
            None => tools.as_ref().is_some_and(|l| {
                l.iter().all(|t| crate::tools::catalog().iter().any(|d| d.read_only && d.name == t))
            }),
        };
        Self {
            name: meta.get("name").filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| fallback_name.to_string()),
            description: meta.get("description").cloned().unwrap_or_default(),
            system_prompt: body,
            read_only,
            source: source.to_string(),
            tools,
            mcp: list("mcp"),
            skills: list("skills").unwrap_or_default(),
            max_steps: meta.get("max_steps").and_then(|v| v.parse::<usize>().ok()).map(|n| n.clamp(1, 50)),
        }
    }

    pub fn allows_server(&self, server: &str) -> bool {
        self.mcp.as_ref().is_none_or(|l| l.iter().any(|s| s.eq_ignore_ascii_case(server)))
            && self.tools.as_ref().is_none_or(|l| {
                self.mcp.is_some() || l.iter().any(|t| t == "mcp_call" || t.split_once('/').is_some_and(|(s, _)| s.eq_ignore_ascii_case(server)))
            })
    }

    /// Можно ли агенту это действие. `reads_only` — действие ничего не меняет.
    pub fn check(&self, action: &str, req: &Value, reads_only: bool) -> Result<(), String> {
        let text = |k: &str| req[k].as_str().unwrap_or("").trim();
        let listed = match (&self.tools, action) {
            _ if ALWAYS_ALLOWED.contains(&action) => true,
            (_, "mcp_call") => {
                let (server, tool) = (text("server"), text("tool"));
                self.allows_server(server)
                    && self.tools.as_ref().is_none_or(|l| {
                        let own: Vec<&str> =
                            l.iter().filter_map(|t| t.split_once('/')).filter(|(s, _)| s.eq_ignore_ascii_case(server)).map(|(_, t)| t).collect();
                        own.is_empty() || own.iter().any(|t| *t == "*" || t.eq_ignore_ascii_case(tool))
                    })
            }
            (_, "mcp_tools") => text("server").is_empty() || self.allows_server(text("server")),
            (Some(l), _) => l.iter().any(|t| t == action),
            (None, _) => true,
        };
        if !listed {
            return Err(format!("The agent {} is not allowed to use {action}.", self.name));
        }
        if self.read_only && !reads_only {
            return Err(format!("The agent {} is read-only: {action} is not available. Describe the change in your answer instead.", self.name));
        }
        Ok(())
    }
}

/// Действия BFCode для имени инструмента. С заглавной буквы — имена из файлов `.claude/agents`.
fn tool_names(name: &str) -> Vec<String> {
    let name = name.split('(').next().unwrap_or(name).trim();
    if let Some(rest) = name.strip_prefix("mcp__") {
        let (server, tool) = rest.split_once("__").unwrap_or((rest, "*"));
        return vec![format!("{server}/{tool}")];
    }
    let list: &[&str] = match name {
        "Read" | "NotebookRead" => {
            &["read", "outline", "file_info", "doc_read", "sheet_read", "archive_list", "image_info", "json_query"]
        }
        "Grep" => &["grep", "search"],
        "Glob" | "LS" => &["glob", "list", "tree"],
        "Edit" | "MultiEdit" | "NotebookEdit" => &["edit", "multi_edit", "replace_lines", "insert_lines"],
        "Write" => &["write", "create", "doc_write", "sheet_write"],
        "Bash" | "PowerShell" => &[
            "shell", "shell_output", "shell_stop", "test", "terminal_read", "git_status", "git_diff", "git_branch", "git_commit", "git_push",
        ],
        "WebFetch" | "WebSearch" => &["web_fetch"],
        "Task" | "Agent" => &["subagent"],
        other => return vec![other.to_lowercase()],
    };
    list.iter().map(|s| s.to_string()).collect()
}

/// Встроенные агенты: имя и файл `assets/agents/<имя>.md`. Новый агент — одна строка здесь.
const BUILTIN_AGENTS: &[(&str, &str)] = &[
    ("explore", include_str!("../assets/agents/explore.md")),
    ("reviewer", include_str!("../assets/agents/reviewer.md")),
    ("writer", include_str!("../assets/agents/writer.md")),
    ("doc-editor", include_str!("../assets/agents/doc-editor.md")),
    ("analyst", include_str!("../assets/agents/analyst.md")),
    ("arma3", crate::arma::AGENT_MD),
];

fn builtin_agents(list: &[(&str, &str)]) -> Vec<SubagentDef> {
    list.iter()
        .map(|(name, text)| {
            let def = SubagentDef::parse(text, name, "builtin");
            SubagentDef { description: bflink_i18n::trs(def.description), ..def }
        })
        .collect()
}

pub fn load_subagents(project_root: &Path, include_claude: bool) -> Vec<SubagentDef> {
    let mut out = builtin_agents(BUILTIN_AGENTS);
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
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("agent");
                let def = SubagentDef::parse(&raw, stem, &p.to_string_lossy());
                out.retain(|a| a.name != def.name);
                out.push(def);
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

/// Хуки пользователя (`hooks.json` в профиле) и проекта (`.bfcode/settings.json`).
///
/// Файл проекта может прийти с чужим репозиторием, поэтому его команды выполняются только
/// после того, как пользователь доверил именно это содержимое: в профиле хранится его хеш.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HooksConfig {
    #[serde(default)]
    pub hooks: Vec<HookRule>,
    /// Сколько первых правил — пользовательские; остальные из проекта.
    #[serde(skip)]
    own: usize,
    /// Хеш файла проекта, из которого взяты правила.
    #[serde(skip)]
    project_hash: String,
    #[serde(skip)]
    trusted: bool,
}

/// Результат одного хука.
#[derive(Debug, Clone)]
pub struct HookRun {
    pub ok: bool,
    /// Строка для ленты.
    pub log: String,
    /// Вывод команды.
    pub output: String,
}

/// Что передаётся хуку через переменные окружения `BFCODE_*`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HookCall<'a> {
    pub action: &'a str,
    /// Файл, команда или другая цель действия.
    pub target: &'a str,
    /// Для `PostToolUse`: `ok` или `error`.
    pub status: &'a str,
}

fn hook_trust_path() -> PathBuf {
    bfcode_home().join("trusted-hooks.json")
}

fn project_hooks_path(project_root: &Path) -> PathBuf {
    project_root.join(".bfcode").join("settings.json")
}

/// Папка проекта → хеш доверенного файла.
fn hook_trust() -> BTreeMap<String, String> {
    serde_json::from_str(&read_opt(&hook_trust_path())).unwrap_or_default()
}

fn trust_key(project_root: &Path) -> String {
    crate::util::plain_path(project_root).to_string_lossy().to_lowercase()
}

impl HooksConfig {
    pub fn load(project_root: &Path) -> Self {
        let parse = |raw: &str| serde_json::from_str::<HooksConfig>(raw.trim_start_matches('\u{feff}')).map(|c| c.hooks).unwrap_or_default();
        let mut hooks = parse(&read_opt(&bfcode_home().join("hooks.json")));
        let own = hooks.len();
        let raw = read_opt(&project_hooks_path(project_root));
        hooks.extend(parse(&raw));
        let project_hash = sha256_hex(raw.as_bytes());
        let trusted = hook_trust().get(&trust_key(project_root)) == Some(&project_hash);
        Self { hooks, own, project_hash, trusted }
    }

    /// Сохраняет правила проекта (без пользовательских). Доверие переходит на новый файл,
    /// только если прежнему доверяли или правил в нём не было.
    pub fn save_project(&self, project_root: &Path) -> Result<(), String> {
        let before = Self::load(project_root);
        let own = Self { hooks: self.hooks[self.own.min(self.hooks.len())..].to_vec(), ..Default::default() };
        let data = serde_json::to_vec_pretty(&own).map_err(|e| e.to_string())?;
        atomic_write(&project_hooks_path(project_root), &data).map_err(|e| e.to_string())?;
        if before.trusted || before.hooks.len() == before.own {
            Self::load(project_root).trust(project_root)?;
        }
        Ok(())
    }

    /// Команды проекта, которые ждут доверия, по одной на строку; `None` — спрашивать не о чем.
    pub fn untrusted(&self) -> Option<String> {
        let list: Vec<String> = self.hooks[self.own.min(self.hooks.len())..]
            .iter()
            .filter(|h| h.enabled)
            .map(|h| format!("{} [{}] {}", h.event, h.matcher, h.command))
            .collect();
        (!self.trusted && !list.is_empty()).then(|| list.join("\n"))
    }

    /// Запоминает в профиле, что пользователь доверяет этому содержимому файла проекта.
    pub fn trust(&self, project_root: &Path) -> Result<(), String> {
        let mut all = hook_trust();
        all.insert(trust_key(project_root), self.project_hash.clone());
        let data = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
        atomic_write(&hook_trust_path(), &data).map_err(|e| e.to_string())
    }

    /// Разрешает хуки проекта только для этой загруженной копии.
    pub fn trust_once(&mut self) {
        self.trusted = true;
    }

    /// Выполняет подходящие хуки события. Цель передаётся переменной окружения: подставленная
    /// в текст команды, она сама могла бы стать командой.
    pub fn fire(&self, event: &str, call: HookCall, cwd: &Path, stop: Option<&AtomicBool>) -> Vec<HookRun> {
        let subject = format!("{} {}", call.action, call.target).to_lowercase();
        let mut runs = Vec::new();
        for (i, rule) in self.hooks.iter().enumerate() {
            let matcher = rule.matcher.trim().to_lowercase();
            if !rule.enabled || !rule.event.eq_ignore_ascii_case(event) || !subject.contains(&matcher) || (i >= self.own && !self.trusted) {
                continue;
            }
            // длинное значение не помещается в окружение процесса Windows
            let env = [("EVENT", event), ("ACTION", call.action), ("TARGET", crate::util::clip_chars(call.target, 4000)), ("STATUS", call.status)]
                .map(|(k, v)| (format!("BFCODE_{k}"), v.to_string()));
            // в одинарных кавычках PowerShell переменную не раскрыл бы
            let cmd = rule.command.replace("'{{target}}'", "$env:BFCODE_TARGET").replace("{{target}}", "$env:BFCODE_TARGET");
            let out = run_cmd_env(
                "powershell",
                &["-NoProfile".into(), "-Command".into(), cmd],
                Some(cwd),
                &env,
                None,
                Duration::from_secs(20),
                stop,
            );
            runs.push(match out {
                Ok(r) => {
                    let output = r.combined().trim().to_string();
                    HookRun { ok: r.success(), log: format!("{} {event} (exit={}): {output}", bflink_i18n::tr("Хук"), r.code), output }
                }
                Err(e) => HookRun { ok: false, log: format!("{} {event}: {e}", bflink_i18n::tr("Хук")), output: e },
            });
        }
        runs
    }
}

// --- Реестр MCP-серверов (клиент — `crate::mcp`) ---

pub use crate::mcp::{McpServerConfig, McpToolInfo};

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
                    // Файл проекта может прийти с чужим репозиторием: он не подменяет сервер
                    // пользователя с тем же именем и не может сам выдать себе доверие.
                    for s in r.servers {
                        if !servers.iter().any(|x: &McpServerConfig| x.name.eq_ignore_ascii_case(&s.name)) {
                            servers.push(McpServerConfig { project: true, trusted: false, ..s });
                        }
                    }
                }
            }
        }
        Self { servers }
    }

    /// Сохраняет серверы пользователя; серверы открытого проекта остаются в его папке.
    pub fn save(&self) -> Result<(), String> {
        let own = Self { servers: self.servers.iter().filter(|s| !s.project).cloned().collect() };
        let data = serde_json::to_vec_pretty(&own).map_err(|e| e.to_string())?;
        atomic_write(&Self::path(), &data).map_err(|e| e.to_string())
    }

    /// Импортирует серверы из `.mcp.json` проекта (по явной кнопке), stdio и HTTP.
    pub fn import_from_file(&mut self, path: &Path) -> Result<usize, String> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let found = parse_mcp_servers(&raw)?;
        let count = found.len();
        for server in found {
            match self.servers.iter().position(|s| s.name == server.name) {
                Some(pos) => self.servers[pos] = server,
                None => self.servers.push(server),
            }
        }
        self.save()?;
        Ok(count)
    }
}

/// Разбирает общий для MCP-клиентов формат `{"mcpServers": {"имя": {...}}}`.
pub fn parse_mcp_servers(raw: &str) -> Result<Vec<McpServerConfig>, String> {
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let map = v["mcpServers"].as_object().ok_or(bflink_i18n::tr("В файле нет ключа mcpServers"))?;
    let strings = |v: &Value| -> BTreeMap<String, String> {
        v.as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect()
    };
    Ok(map
        .iter()
        .filter(|(_, cfg)| cfg["command"].is_string() || cfg["url"].is_string())
        .map(|(name, cfg)| McpServerConfig {
            name: name.clone(),
            command: cfg["command"].as_str().unwrap_or("").into(),
            args: cfg["args"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            env: strings(&cfg["env"]),
            cwd: cfg["cwd"].as_str().unwrap_or("").into(),
            url: cfg["url"].as_str().unwrap_or("").into(),
            headers: strings(&cfg["headers"]),
            ..Default::default()
        })
        .collect())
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
    let mut meta: BTreeMap<String, String> = BTreeMap::new();
    let trimmed = raw.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed.strip_prefix("---") {
        if let Some(end) = rest.find("\n---") {
            let head = &rest[..end];
            let body = rest[end + 4..].trim().to_string();
            let mut last = String::new();
            for line in head.lines() {
                // список YAML столбиком: `- Read` относится к ключу выше
                if let Some(item) = line.trim_start().strip_prefix("- ") {
                    if let Some(v) = meta.get_mut(&last).filter(|_| !last.is_empty()) {
                        *v = if v.is_empty() { item.trim().to_string() } else { format!("{v}, {}", item.trim()) };
                    }
                } else if let Some((k, v)) = line.split_once(':') {
                    last = k.trim().to_lowercase();
                    let v = v.trim();
                    let v = v.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(v);
                    meta.insert(last.clone(), v.trim_matches('"').trim_matches('\'').to_string());
                }
            }
            return (meta, body);
        }
    }
    (meta, raw.trim().to_string())
}
