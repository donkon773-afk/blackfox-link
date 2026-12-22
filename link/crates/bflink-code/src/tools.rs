//! Инструменты для локальных моделей.
//!
//! Маленькие модели (3–14B) путают имена действий и полей, плохо считают и не знают
//! сегодняшней даты. Здесь:
//! - [`normalize_request`] — приводит «диалекты» к действиям BFCode: `read_file`,
//!   `{"tool":"read","arguments":{…}}`, `{"function":{"name":…}}`, `file_path`, `old_str`…;
//! - инструменты по папке проекта: `glob`, `grep`, `tree`, `outline`, `file_info`
//!   (только чтение, через песочницу путей [`Project`]);
//! - общие: `calc`, `now`, `env_info`, `json_query`, `web_fetch`/`http` (сеть — через
//!   подтверждение в агенте), справочник [`catalog`] для `tool_help` и для окна.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};

use crate::util::{clip_chars, format_ts, run_cmd};
use crate::{allowed, bad, linked, read_file, Project, Result};

/// Сколько файлов обходят `glob`/`grep`/`tree`, прежде чем остановиться.
const WALK_FILES: usize = 20_000;
const GLOB_HITS: usize = 200;
const GREP_HITS: usize = 80;
const TREE_ROWS: usize = 400;

// ------------------------------------------------------------ нормализация

/// Синонимы действий, которые локальные модели выдают вместо имён BFCode.
fn alias(action: &str) -> &str {
    match action {
        "read_file" | "cat" | "open" | "view" | "open_file" | "view_file" | "get_file"
        | "read_text" | "show_file" => "read",
        "ls" | "dir" | "list_dir" | "list_files" | "list_directory" | "listdir" => "list",
        "write_file" | "save" | "save_file" | "overwrite" | "put_file" | "write_text" => "write",
        "create_file" | "new_file" | "touch" => "create",
        "edit_file" | "str_replace" | "replace" | "replace_in_file" | "modify" | "update_file"
        | "str_replace_editor" | "patch" => "edit",
        "edits" | "multi_replace" | "batch_edit" => "multi_edit",
        "find" | "find_files" | "glob_files" | "file_search" | "search_files" => "glob",
        "grep_search" | "rg" | "ripgrep" | "search_code" | "code_search" | "regex_search" => "grep",
        "search_text" | "find_text" => "search",
        "run" | "bash" | "exec" | "execute" | "powershell" | "cmd" | "terminal" | "run_command"
        | "shell_command" | "command" => "shell",
        "finish" | "final" | "final_answer" | "answer" | "respond" | "reply" | "complete" | "end" => {
            "done"
        }
        "fetch" | "web" | "http_get" | "curl" | "wget" | "browse" | "open_url" | "fetch_url"
        | "web_search_fetch" => "web_fetch",
        "http_request" | "request" | "api_request" => "http",
        "calculate" | "calculator" | "math" | "eval" | "compute" => "calc",
        "time" | "date" | "datetime" | "clock" | "today" | "current_time" => "now",
        "help" | "tools" | "list_tools" | "describe_tool" => "tool_help",
        "skill" | "use_skill" | "load_skill" | "get_skill" => "skill_load",
        "skills" | "list_skills" => "skill_list",
        "symbols" | "structure" | "document_symbols" | "list_symbols" => "outline",
        "stat" | "info" | "fileinfo" | "file_stat" => "file_info",
        "remove" | "rm" | "delete_file" | "unlink" => "delete",
        "tests" | "run_tests" => "test",
        "bash_output" | "read_output" | "background_output" => "shell_output",
        "kill_shell" | "kill_bash" | "stop_shell" => "shell_stop",
        "plugin" | "run_plugin" | "plugin_tool" | "call_tool" => "tool",
        "connector" | "call_connector" | "api_call" => "connector",
        "mcp" | "call_mcp" | "mcp_tool" => "mcp_call",
        "mcp_list" | "list_mcp" | "mcp_help" | "mcp_search" => "mcp_tools",
        "memory" | "remember" | "save_memory" => "memory_write",
        "environment" | "system_info" | "sysinfo" => "env_info",
        "jq" | "json" | "json_get" => "json_query",
        other => other,
    }
}

/// Переименовать первое найденное поле из `from` в `to`, если `to` ещё нет.
fn rename(obj: &mut Map<String, Value>, from: &[&str], to: &str) {
    if obj.contains_key(to) {
        return;
    }
    for k in from {
        if let Some(v) = obj.remove(*k) {
            obj.insert(to.to_string(), v);
            return;
        }
    }
}

/// Приводит запрос модели к виду, который понимает BFCode. Неизвестное не трогает.
pub fn normalize_request(v: Value) -> Value {
    let Value::Object(mut obj) = v else {
        return v;
    };
    // форма вызова инструмента: {"tool":"read","arguments":{…}} и подобные
    if !obj.get("action").is_some_and(Value::is_string) {
        let has_args = ["args", "arguments", "parameters", "params", "input"]
            .iter()
            .any(|k| obj.contains_key(*k));
        let mut name: Option<String> = None;
        let mut args: Option<Value> = None;
        if let Some(f) = obj.get("function").and_then(Value::as_object) {
            name = f.get("name").and_then(Value::as_str).map(str::to_string);
            args = f.get("arguments").cloned();
        }
        for k in ["tool", "tool_name", "name", "type"] {
            if name.is_some() {
                break;
            }
            // "name" и "type" — имя действия только рядом с аргументами
            if matches!(k, "name" | "type") && !has_args {
                continue;
            }
            if let Some(s) = obj.get(k).and_then(Value::as_str) {
                name = Some(s.to_string());
                obj.remove(k);
            }
        }
        if args.is_none() {
            for k in ["args", "arguments", "parameters", "params", "input"] {
                if let Some(a) = obj.remove(k) {
                    args = Some(a);
                    break;
                }
            }
        }
        if let Some(n) = name {
            obj.remove("function");
            let args = match args {
                Some(Value::String(s)) => serde_json::from_str(&s).unwrap_or(Value::Null),
                Some(v) => v,
                None => Value::Null,
            };
            if let Value::Object(a) = args {
                for (k, v) in a {
                    obj.entry(k).or_insert(v);
                }
            }
            obj.insert("action".into(), Value::String(n));
        }
    }
    let Some(raw) = obj.get("action").and_then(Value::as_str) else {
        return Value::Object(obj);
    };
    let low = raw.trim().to_lowercase().replace(['-', ' '], "_");
    let action = alias(&low).to_string();
    obj.insert("action".into(), Value::String(action.clone()));

    rename(
        &mut obj,
        &["file", "filename", "file_path", "filepath", "target_file", "dir", "directory", "folder"],
        "path",
    );
    match action.as_str() {
        "shell" => rename(&mut obj, &["cmd", "script", "commandline", "command_line"], "command"),
        "edit" => {
            rename(&mut obj, &["old_str", "old_string", "old_text", "search", "find", "from"], "old");
            rename(&mut obj, &["new_str", "new_string", "new_text", "replacement", "replace", "to"], "new");
        }
        "create" | "write" | "insert_lines" | "replace_lines" | "doc_write" | "artifact_save" => {
            rename(&mut obj, &["contents", "text", "body", "code", "data", "file_text"], "content");
        }
        "grep" | "glob" => rename(&mut obj, &["query", "regex", "q", "glob_pattern", "text"], "pattern"),
        "search" => rename(&mut obj, &["pattern", "q", "text", "keyword"], "query"),
        "done" => rename(
            &mut obj,
            &["final_answer", "answer", "response", "result", "text", "content", "summary"],
            "message",
        ),
        "calc" => rename(&mut obj, &["expression", "expr", "formula", "query", "input"], "expr"),
        "web_fetch" | "http" => rename(&mut obj, &["link", "href", "uri", "address"], "url"),
        "skill_load" | "tool_help" => rename(&mut obj, &["skill", "tool", "topic", "id"], "name"),
        "json_query" => rename(&mut obj, &["jq", "expression", "selector", "key"], "query"),
        _ => {}
    }
    Value::Object(obj)
}

// ------------------------------------------------------------ обход папок

/// Обходит папку сверху вниз (файлы, потом вложенные папки) без скрытых, секретных и
/// служебных имён и без ссылок. `visit(путь, это_папка, глубина)` → `false` — стоп.
fn walk(dir: &Path, depth: usize, max_depth: usize, seen: &mut usize, visit: &mut dyn FnMut(&Path, bool, usize) -> bool) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return true;
    };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        if !allowed(&name) || linked(&meta) {
            continue;
        }
        if meta.is_dir() {
            dirs.push(name);
        } else {
            files.push(name);
        }
    }
    files.sort_by_key(|s| s.to_lowercase());
    dirs.sort_by_key(|s| s.to_lowercase());
    for f in files {
        *seen += 1;
        if *seen > WALK_FILES || !visit(&dir.join(f), false, depth) {
            return false;
        }
    }
    for d in dirs {
        let p = dir.join(&d);
        if !visit(&p, true, depth) {
            return false;
        }
        if depth < max_depth && !walk(&p, depth + 1, max_depth, seen, visit) {
            return false;
        }
    }
    true
}

/// Шаблон вида `src/**/*.rs`, `*.{rs,toml}` → регулярное выражение по пути с `/`.
pub fn glob_regex(pattern: &str) -> std::result::Result<Regex, String> {
    let chars: Vec<char> = pattern.replace('\\', "/").chars().collect();
    let mut re = String::from("^");
    let mut i = 0;
    let mut braces = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                i += 1;
                if chars.get(i + 1) == Some(&'/') {
                    i += 1;
                    re.push_str("(?:.*/)?");
                } else {
                    re.push_str(".*");
                }
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            '{' => {
                braces += 1;
                re.push_str("(?:");
            }
            '}' if braces > 0 => {
                braces -= 1;
                re.push(')');
            }
            ',' if braces > 0 => re.push('|'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    re.push('$');
    RegexBuilder::new(&re)
        .case_insensitive(true)
        .build()
        .map_err(|e| bflink_i18n::trs(format!("Неверный шаблон: {e}")))
}

fn bool_arg(req: &Value, key: &str) -> bool {
    match &req[key] {
        Value::Bool(b) => *b,
        Value::String(s) => matches!(s.to_lowercase().as_str(), "true" | "1" | "yes" | "да"),
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

fn str_arg<'a>(req: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| req[*k].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Инструменты по папке проекта (только чтение). `base` — уже проверенный путь `path`.
pub(crate) fn project_tool(p: &Project, action: &str, req: &Value, base: &Path) -> Result<String> {
    match action {
        "glob" => glob(p, req, base),
        "grep" => grep(p, req, base),
        "tree" => tree(p, req, base),
        "outline" => outline(p, base),
        "file_info" => file_info(p, base),
        _ => Err(bad(bflink_i18n::tr("Неизвестное действие"))),
    }
}

fn glob(p: &Project, req: &Value, base: &Path) -> Result<String> {
    let pattern = str_arg(req, &["pattern"]).ok_or_else(|| bad(bflink_i18n::tr("Нужен pattern, например \"**/*.rs\"")))?;
    let re = glob_regex(pattern).map_err(bad)?;
    // без «/» — по имени файла в любой папке: "*.rs" находит и src/a.rs
    let by_name = !pattern.contains('/') && !pattern.contains('\\');
    let dirs_too = bool_arg(req, "dirs");
    let mut hits = Vec::new();
    let mut total = 0usize;
    let mut seen = 0;
    if !base.is_dir() {
        return Err(bad(bflink_i18n::tr("path должен быть папкой")));
    }
    walk(base, 0, 64, &mut seen, &mut |path, is_dir, _| {
        if is_dir && !dirs_too {
            return true;
        }
        let rel = p.relative(path);
        let subject = if by_name {
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            rel.clone()
        };
        if re.is_match(&subject) {
            total += 1;
            if hits.len() < GLOB_HITS {
                hits.push(if is_dir { format!("{rel}/") } else { rel });
            }
        }
        true
    });
    if hits.is_empty() {
        return Ok(bflink_i18n::trs(format!("Нет файлов по шаблону {pattern}")));
    }
    let more = if total > hits.len() {
        bflink_i18n::trs(format!("\n… и ещё {} (уточните шаблон)", total - hits.len()))
    } else {
        String::new()
    };
    // имена файлов и строки уходят модели как есть: перевод сломал бы путь и точную замену
    Ok(format!("{}\n{}{more}", bflink_i18n::trs(format!("{total} совпадений:")), hits.join("\n")))
}

fn grep(p: &Project, req: &Value, base: &Path) -> Result<String> {
    let pattern = str_arg(req, &["pattern"]).ok_or_else(|| bad(bflink_i18n::tr("Нужен pattern (регулярное выражение)")))?;
    let literal = bool_arg(req, "literal");
    // «умный регистр»: шаблон без заглавных — без учёта регистра
    let ignore_case = match &req["ignore_case"] {
        Value::Null => !pattern.chars().any(char::is_uppercase),
        _ => bool_arg(req, "ignore_case"),
    };
    let source = if literal { regex::escape(pattern) } else { pattern.to_string() };
    let re = RegexBuilder::new(&source)
        .case_insensitive(ignore_case)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| bad(bflink_i18n::trs(format!("Неверное регулярное выражение: {e}. Для обычного текста добавьте \"literal\":true"))))?;
    let filter = match str_arg(req, &["glob", "include", "files"]) {
        Some(g) => Some(glob_regex(g).map_err(bad)?),
        None => None,
    };
    let context = crate::number_arg(req, "context", 0)?.clamp(0, 5) as usize;
    let mut out: Vec<String> = Vec::new();
    let mut hits = 0usize;
    let mut files_hit = 0usize;
    let mut scan = |path: &Path| -> bool {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if filter.as_ref().is_some_and(|f| !f.is_match(&name) && !f.is_match(&p.relative(path))) {
            return true;
        }
        let Ok(text) = read_file(path) else {
            return true;
        };
        let lines: Vec<&str> = text.lines().collect();
        let rel = p.relative(path);
        let mut last_shown: Option<usize> = None;
        let mut any = false;
        for (i, line) in lines.iter().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            any = true;
            hits += 1;
            let from = i.saturating_sub(context);
            let to = (i + context).min(lines.len().saturating_sub(1));
            if context > 0 && last_shown.is_some_and(|l| from > l + 1) {
                out.push("--".into());
            }
            for (j, l) in lines.iter().enumerate().take(to + 1).skip(from) {
                if last_shown.is_some_and(|ls| j <= ls) {
                    continue;
                }
                let sep = if j == i { ':' } else { '-' };
                out.push(format!("{rel}{sep}{}{sep} {}", j + 1, clip_chars(l.trim_end(), 300)));
                last_shown = Some(j);
            }
            if hits >= GREP_HITS {
                return false;
            }
        }
        if any {
            files_hit += 1;
        }
        true
    };
    if base.is_file() {
        scan(base);
    } else {
        let mut seen = 0;
        walk(base, 0, 64, &mut seen, &mut |path, is_dir, _| is_dir || scan(path));
    }
    if hits == 0 {
        return Ok(bflink_i18n::trs(format!("Нет совпадений для /{pattern}/")));
    }
    let tail = if hits >= GREP_HITS {
        bflink_i18n::trs(format!("\n… показаны первые {GREP_HITS} совпадений, уточните pattern или glob"))
    } else {
        String::new()
    };
    Ok(format!(
        "{}\n{}{tail}",
        bflink_i18n::trs(format!("{hits} совпадений в {files_hit} файлах:")),
        clip_chars(&out.join("\n"), 9000)
    ))
}

fn tree(p: &Project, req: &Value, base: &Path) -> Result<String> {
    if !base.is_dir() {
        return Err(bad(bflink_i18n::tr("path должен быть папкой")));
    }
    let depth = crate::number_arg(req, "depth", 3)?.clamp(1, 8) as usize;
    let mut rows = vec![format!("{}/", if p.relative(base).is_empty() { ".".into() } else { p.relative(base) })];
    let (mut files, mut dirs, mut bytes) = (0usize, 0usize, 0u64);
    let mut seen = 0;
    let complete = walk(base, 0, depth - 1, &mut seen, &mut |path, is_dir, d| {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let indent = "  ".repeat(d + 1);
        if is_dir {
            dirs += 1;
            rows.push(format!("{indent}{name}/"));
        } else {
            files += 1;
            let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            bytes += len;
            rows.push(format!("{indent}{name}  ({})", human(len)));
        }
        rows.len() < TREE_ROWS
    });
    if !complete {
        rows.push(bflink_i18n::tr("… (дерево обрезано: уменьшите depth или укажите вложенную папку)").into());
    }
    rows.push(bflink_i18n::trs(format!("Итого: папок {dirs}, файлов {files}, {}", human(bytes))));
    Ok(rows.join("\n"))
}

fn human(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => bflink_i18n::trs(format!("{b} Б")),
        b if b < 1024 * 1024 => bflink_i18n::trs(format!("{:.1} КБ", b as f64 / 1024.0)),
        b => bflink_i18n::trs(format!("{:.1} МБ", b as f64 / 1_048_576.0)),
    }
}

/// Регулярные выражения «заголовков» (функций, классов, разделов) по расширению.
fn outline_rules(ext: &str) -> Option<Vec<&'static str>> {
    Some(match ext {
        "rs" => vec![r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe|default)\s+)*(?:extern\s+"[^"]*"\s+)?(?:fn|struct|enum|trait|impl|mod|type|union|macro_rules!)\b"#],
        "py" | "pyw" => vec![r"^\s*(?:async\s+)?(?:def|class)\s+\w+"],
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => vec![
            r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:function\*?\s+\w+|class\s+\w+|interface\s+\w+|enum\s+\w+|type\s+\w+\s*=)",
            r"^\s*(?:export\s+)?(?:const|let|var)\s+\w+\s*=\s*(?:async\s*)?(?:\([^)]*\)|\w+)\s*=>",
        ],
        "go" => vec![r"^\s*(?:func|type)\s+"],
        "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "cs" | "java" | "kt" | "swift" => vec![
            r"^\s*(?:(?:public|private|protected|internal|static|virtual|override|abstract|final|inline|extern|async|sealed|partial|export)\s+)*(?:class|struct|interface|enum|namespace|record|union)\s+\w+",
            r"^[\w:<>,\*&\s]*?\b(?:[A-Za-z_]\w*(?:::\w+)*)\s*\([^;{}]*\)\s*(?:const\s*)?(?:override\s*)?\{?\s*$",
        ],
        "sqf" | "sqs" => vec![
            r"^\s*\w+\s*=\s*(?:compile(?:Final)?\s*)?\{",
            r"^\s*private\s+\w+\s*=\s*\{",
            r"^\s*class\s+\w+",
        ],
        "ext" => vec![r"^\s*class\s+\w+"],
        "md" | "markdown" => vec![r"^#{1,6}\s+\S"],
        "ps1" | "psm1" => vec![r"^\s*function\s+[\w-]+"],
        "lua" => vec![r"^\s*(?:local\s+)?function\s+[\w.:]+"],
        "sh" | "bash" => vec![r"^\s*(?:function\s+)?[\w-]+\s*\(\)\s*\{?"],
        "toml" | "ini" | "cfg" => vec![r"^\s*\[[^\]]+\]"],
        "yaml" | "yml" => vec![r"^[A-Za-z_][\w-]*\s*:"],
        "sql" => vec![r"(?i)^\s*create\s+(?:or\s+replace\s+)?(?:table|view|function|procedure|index|trigger)\b"],
        _ => return None,
    })
}

fn outline(p: &Project, base: &Path) -> Result<String> {
    if !base.is_file() {
        return Err(bad(bflink_i18n::tr("outline работает с файлом: укажите path к файлу")));
    }
    let ext = base
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let rules = outline_rules(&ext).ok_or_else(|| {
        bad(bflink_i18n::trs(format!("Для .{ext} оглавления нет — используйте grep или read")))
    })?;
    let res: Vec<Regex> = rules.iter().filter_map(|r| Regex::new(r).ok()).collect();
    let skip = Regex::new(r"^\s*(?:if|for|while|switch|return|else|catch|do|using|new|delete|throw)\b").ok();
    let text = read_file(base)?;
    let mut rows = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if skip.as_ref().is_some_and(|s| s.is_match(line)) {
            continue;
        }
        if res.iter().any(|r| r.is_match(line)) {
            rows.push(format!("{:>5}: {}", i + 1, clip_chars(line.trim(), 160)));
            if rows.len() >= 300 {
                rows.push(bflink_i18n::tr("… (обрезано)").into());
                break;
            }
        }
    }
    let total = text.lines().count();
    if rows.is_empty() {
        return Ok(bflink_i18n::trs(format!("{}: {total} строк, заголовков не найдено", p.relative(base))));
    }
    Ok(format!(
        "{} — {}\n{}",
        p.relative(base),
        bflink_i18n::trs(format!("{total} строк, {} заголовков:", rows.len())),
        rows.join("\n")
    ))
}

fn file_info(p: &Project, base: &Path) -> Result<String> {
    let meta = fs::metadata(base)?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| format_ts(d.as_secs()) + " UTC")
        .unwrap_or_default();
    let rel = if p.relative(base).is_empty() { ".".to_string() } else { p.relative(base) };
    if meta.is_dir() {
        let (mut files, mut bytes) = (0usize, 0u64);
        let mut seen = 0;
        let complete = walk(base, 0, 64, &mut seen, &mut |path, is_dir, _| {
            if !is_dir {
                files += 1;
                bytes += fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            }
            true
        });
        return Ok(bflink_i18n::trs(format!(
            "{rel}/ — папка: файлов {files}{}, {}; изменена {modified}",
            if complete { "" } else { bflink_i18n::tr("+ (подсчёт остановлен)") },
            human(bytes)
        )));
    }
    let mut out = bflink_i18n::trs(format!("{rel} — {} ({} байт); изменён {modified}", human(meta.len()), meta.len()));
    match read_file(base) {
        Ok(text) => {
            let eol = if text.contains("\r\n") { "CRLF" } else { "LF" };
            out.push_str(&bflink_i18n::trs(format!(
                "\nтекст UTF-8, строк {}, слов {}, символов {}, переводы строк {eol}",
                text.lines().count(),
                text.split_whitespace().count(),
                text.chars().count()
            )));
        }
        Err(e) => out.push_str(&bflink_i18n::trs(format!("\nне текст: {e}"))),
    }
    Ok(out)
}

// ------------------------------------------------------------ калькулятор

/// Вычисляет выражение: `+ - * / % ^`, скобки, `sqrt abs ln log log2 log10 exp sin cos tan
/// asin acos atan floor ceil round min max pow hypot`, константы `pi e`.
/// Локальные модели ошибаются в арифметике — пусть считает программа.
pub fn calc(expr: &str) -> std::result::Result<String, String> {
    let src: Vec<char> = expr
        .replace('×', "*")
        .replace('÷', "/")
        .replace(',', ".")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    // запятая — разделитель аргументов, если она внутри скобок функции; в остальном десятичная
    let mut p = Calc { s: &src, i: 0 };
    let v = p.expr()?;
    if p.i != src.len() {
        return Err(bflink_i18n::trs(format!("Непонятно с позиции {}: «{}»", p.i + 1, src[p.i..].iter().collect::<String>())));
    }
    if !v.is_finite() {
        return Err(bflink_i18n::tr("Результат не число (деление на ноль или вне области определения)").into());
    }
    Ok(fmt_number(v))
}

fn fmt_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.12}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

struct Calc<'a> {
    s: &'a [char],
    i: usize,
}

impl Calc<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }
    fn expr(&mut self) -> std::result::Result<f64, String> {
        let mut v = self.term()?;
        while let Some(c) = self.peek() {
            match c {
                '+' => {
                    self.i += 1;
                    v += self.term()?;
                }
                '-' => {
                    self.i += 1;
                    v -= self.term()?;
                }
                _ => break,
            }
        }
        Ok(v)
    }
    fn term(&mut self) -> std::result::Result<f64, String> {
        let mut v = self.unary()?;
        while let Some(c) = self.peek() {
            match c {
                '*' => {
                    self.i += 1;
                    v *= self.unary()?;
                }
                '/' => {
                    self.i += 1;
                    v /= self.unary()?;
                }
                '%' => {
                    self.i += 1;
                    v %= self.unary()?;
                }
                _ => break,
            }
        }
        Ok(v)
    }
    /// `^` сильнее унарного минуса: -2^2 = -4, а показатель может быть отрицательным: 2^-1.
    fn power(&mut self) -> std::result::Result<f64, String> {
        let base = self.atom()?;
        if self.peek() == Some('^') || (self.peek() == Some('*') && self.s.get(self.i + 1) == Some(&'*')) {
            self.i += if self.peek() == Some('^') { 1 } else { 2 };
            let exp = self.unary()?; // правоассоциативно: unary → power
            return Ok(base.powf(exp));
        }
        Ok(base)
    }
    fn unary(&mut self) -> std::result::Result<f64, String> {
        match self.peek() {
            Some('-') => {
                self.i += 1;
                Ok(-self.unary()?)
            }
            Some('+') => {
                self.i += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }
    fn atom(&mut self) -> std::result::Result<f64, String> {
        match self.peek() {
            Some('(') => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek() != Some(')') {
                    return Err(bflink_i18n::tr("Не хватает «)»").into());
                }
                self.i += 1;
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() || c == '.' => {
                let start = self.i;
                while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    self.i += 1;
                }
                // 1e-3
                if matches!(self.peek(), Some('e' | 'E'))
                    && self.s.get(self.i + 1).is_some_and(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
                {
                    self.i += 2;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.i += 1;
                    }
                }
                let text: String = self.s[start..self.i].iter().collect();
                text.parse::<f64>().map_err(|_| bflink_i18n::trs(format!("Не число: {text}")))
            }
            Some(c) if c.is_alphabetic() => {
                let start = self.i;
                while self.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    self.i += 1;
                }
                let name: String = self.s[start..self.i].iter().collect::<String>().to_lowercase();
                match name.as_str() {
                    "pi" | "π" => return Ok(std::f64::consts::PI),
                    "e" => return Ok(std::f64::consts::E),
                    _ => {}
                }
                if self.peek() != Some('(') {
                    return Err(bflink_i18n::trs(format!("Неизвестное имя {name}")));
                }
                self.i += 1;
                let mut args = vec![self.expr()?];
                while self.peek() == Some(';') {
                    self.i += 1;
                    args.push(self.expr()?);
                }
                if self.peek() != Some(')') {
                    return Err(bflink_i18n::trs(format!("{name}(: не хватает «)» (аргументы разделяйте «;»)")));
                }
                self.i += 1;
                let a = args[0];
                let b = args.get(1).copied();
                Ok(match (name.as_str(), b) {
                    ("sqrt", None) => a.sqrt(),
                    ("abs", None) => a.abs(),
                    ("ln", None) => a.ln(),
                    ("log" | "log10" | "lg", None) => a.log10(),
                    ("log2", None) => a.log2(),
                    ("log", Some(base)) => a.ln() / base.ln(),
                    ("exp", None) => a.exp(),
                    ("sin", None) => a.sin(),
                    ("cos", None) => a.cos(),
                    ("tan" | "tg", None) => a.tan(),
                    ("asin", None) => a.asin(),
                    ("acos", None) => a.acos(),
                    ("atan", None) => a.atan(),
                    ("floor", None) => a.floor(),
                    ("ceil", None) => a.ceil(),
                    ("round", None) => a.round(),
                    ("round", Some(d)) => {
                        let k = 10f64.powi(d as i32);
                        (a * k).round() / k
                    }
                    ("min", Some(b)) => args.iter().copied().fold(a.min(b), f64::min),
                    ("max", Some(b)) => args.iter().copied().fold(a.max(b), f64::max),
                    ("pow", Some(b)) => a.powf(b),
                    ("hypot", Some(b)) => a.hypot(b),
                    _ => return Err(bflink_i18n::trs(format!("Неизвестная функция {name} с {} аргументами", args.len()))),
                })
            }
            Some(c) => Err(bflink_i18n::trs(format!("Неожиданный символ «{c}»"))),
            None => Err(bflink_i18n::tr("Выражение оборвалось").into()),
        }
    }
}

// ------------------------------------------------------------ время и среда

/// Местные дата, время и день недели: модель сама их не знает.
pub fn now() -> String {
    const DAYS: [&str; 7] = [
        "воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота",
    ];
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        // SAFETY: SYSTEMTIME — простая структура из чисел; GetLocalTime только заполняет её.
        let t: SYSTEMTIME = unsafe {
            let mut t: SYSTEMTIME = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        let utc = format_ts(crate::util::now_unix());
        return bflink_i18n::trs(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}, {} (местное время; UTC {utc})",
            t.wYear,
            t.wMonth,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
            DAYS[usize::from(t.wDayOfWeek) % 7]
        ));
    }
    #[allow(unreachable_code)]
    {
        let secs = crate::util::now_unix();
        // 1970-01-01 — четверг
        let dow = ((secs / 86_400 + 4) % 7) as usize;
        format!("{} UTC, {}", format_ts(secs), DAYS[dow])
    }
}

/// Какие программы есть на этом ПК и их версии. Считается один раз за запуск.
pub fn env_info(work_dir: &Path) -> String {
    static CACHE: OnceLock<String> = OnceLock::new();
    let tools = CACHE.get_or_init(|| {
        let probes: [(&str, &str); 12] = [
            ("git", "--version"),
            ("cargo", "--version"),
            ("rustc", "--version"),
            ("python", "--version"),
            ("node", "--version"),
            ("npm", "--version"),
            ("dotnet", "--version"),
            ("go", "version"),
            ("java", "-version"),
            ("gh", "--version"),
            ("nvidia-smi", "--query-gpu=name,memory.total,driver_version --format=csv,noheader"),
            ("ffmpeg", "-version"),
        ];
        let handles: Vec<_> = probes
            .iter()
            .map(|(name, arg)| {
                let (name, arg) = (name.to_string(), arg.to_string());
                std::thread::spawn(move || {
                    // через cmd: так находятся и npm.cmd, и *.bat
                    let line = format!("{name} {arg}");
                    let out = run_cmd("cmd", &["/C".into(), line], None, None, Duration::from_secs(5), None);
                    let text = match out {
                        Ok(o) if o.success() => {
                            o.combined().lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
                        }
                        _ => bflink_i18n::tr("нет").to_string(),
                    };
                    format!("{name}: {}", clip_chars(&text, 120))
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect::<Vec<_>>()
            .join("\n")
    });
    let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    bflink_i18n::trs(format!(
        "ОС: {} {}, логических ЦП: {cpus}\nПапка работы: {}\nОболочка команд: PowerShell (действие shell)\n{tools}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        work_dir.display()
    ))
}

// ------------------------------------------------------------ JSON

/// Значение из JSON по пути вида `a.b[0].c`, `items[*].name`, `*.id`.
pub fn json_query(doc: &Value, query: &str) -> std::result::Result<Value, String> {
    let mut current = vec![doc.clone()];
    let q = query.trim().trim_start_matches('$').trim_start_matches('.');
    if q.is_empty() {
        return Ok(doc.clone());
    }
    let mut tokens: Vec<String> = Vec::new();
    for part in q.split('.') {
        let mut rest = part;
        if let Some(i) = rest.find('[') {
            if i > 0 {
                tokens.push(rest[..i].to_string());
            }
            rest = &rest[i..];
            while let Some(stripped) = rest.strip_prefix('[') {
                let end = stripped.find(']').ok_or(bflink_i18n::tr("Не хватает «]»"))?;
                tokens.push(format!("[{}]", &stripped[..end]));
                rest = &stripped[end + 1..];
            }
        } else if !rest.is_empty() {
            tokens.push(rest.to_string());
        }
    }
    for t in tokens {
        let mut next = Vec::new();
        for v in current {
            if let Some(idx) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                match (idx, &v) {
                    ("*", Value::Array(a)) => next.extend(a.iter().cloned()),
                    (n, Value::Array(a)) => {
                        let n: i64 = n.trim().parse().map_err(|_| bflink_i18n::trs(format!("Индекс не число: {n}")))?;
                        let i = if n < 0 { a.len() as i64 + n } else { n };
                        if let Some(x) = usize::try_from(i).ok().and_then(|i| a.get(i)) {
                            next.push(x.clone());
                        }
                    }
                    (k, Value::Object(o)) => {
                        if let Some(x) = o.get(k.trim_matches(['"', '\''])) {
                            next.push(x.clone());
                        }
                    }
                    _ => {}
                }
            } else if t == "*" {
                match v {
                    Value::Array(a) => next.extend(a),
                    Value::Object(o) => next.extend(o.into_iter().map(|(_, x)| x)),
                    _ => {}
                }
            } else if let Value::Object(o) = &v {
                if let Some(x) = o.get(&t) {
                    next.push(x.clone());
                }
            }
        }
        current = next;
    }
    Ok(match current.len() {
        0 => Value::Null,
        1 => current.remove(0),
        _ => Value::Array(current),
    })
}

/// Ключи верхнего уровня и типы — чтобы модель знала, что спрашивать дальше.
pub fn json_shape(v: &Value) -> String {
    match v {
        Value::Object(o) => o
            .iter()
            .take(60)
            .map(|(k, x)| format!("{k}: {}", type_name(x)))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Array(a) => bflink_i18n::trs(format!(
            "массив из {} элементов; первый: {}",
            a.len(),
            a.first().map(type_name).unwrap_or_default()
        )),
        other => type_name(other),
    }
}

fn type_name(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Number(_) => "number".into(),
        Value::String(s) => format!("string({})", s.chars().count()),
        Value::Array(a) => format!("array[{}]", a.len()),
        Value::Object(o) => format!("object{{{}}}", o.len()),
    }
}

// ------------------------------------------------------------ сеть

/// Имя или адрес узла из URL: без порта, имени пользователя и скобок IPv6, строчными буквами.
pub(crate) fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.rsplit_once('@').map_or(host_port, |(_, h)| h);
    match host.strip_prefix('[') {
        Some(h) => h.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    }
    .to_lowercase()
}

/// Адрес этого ПК или локальной сети: такие запросы не уходят в интернет.
pub fn is_local_url(url: &str) -> bool {
    let host = url_host(url);
    if host == "localhost" || host.ends_with(".localhost") || host == "::1" {
        return true;
    }
    host.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback() || ip.is_private() || ip.is_link_local())
}

/// Ответ HTTP: код, тип содержимого и текст (не больше `limit` байт).
pub struct HttpReply {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

pub fn http_call(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    limit: u64,
    timeout: Duration,
) -> std::result::Result<HttpReply, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(bflink_i18n::tr("Нужен адрес http:// или https://").into());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(5)
        .build()
        .into();
    let ua = ("User-Agent".to_string(), "BFCode/0.2 (local agent)".to_string());
    let method = method.to_uppercase();
    let sent = match method.as_str() {
        "GET" | "DELETE" | "HEAD" => {
            let mut rq = match method.as_str() {
                "DELETE" => agent.delete(url),
                "HEAD" => agent.head(url),
                _ => agent.get(url),
            };
            for (k, v) in headers.iter().chain(std::iter::once(&ua)) {
                rq = rq.header(k.as_str(), v.as_str());
            }
            rq.call()
        }
        "POST" | "PUT" | "PATCH" => {
            let mut rq = match method.as_str() {
                "PUT" => agent.put(url),
                "PATCH" => agent.patch(url),
                _ => agent.post(url),
            };
            let mut has_ct = false;
            for (k, v) in headers.iter().chain(std::iter::once(&ua)) {
                has_ct |= k.eq_ignore_ascii_case("content-type");
                rq = rq.header(k.as_str(), v.as_str());
            }
            if !has_ct {
                rq = rq.header("Content-Type", "application/json");
            }
            rq.send(body.unwrap_or("").to_string())
        }
        other => return Err(bflink_i18n::trs(format!("Метод {other} не поддерживается"))),
    };
    let mut resp = sent.map_err(|e| bflink_i18n::trs(format!("Запрос не удался: {e}")))?;
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = resp
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .unwrap_or_else(|e| bflink_i18n::trs(format!("(тело не прочитано: {e})")));
    Ok(HttpReply { status, content_type, body })
}

/// Текст страницы без разметки, скриптов и стилей; заголовок — первой строкой.
pub fn html_to_text(html: &str) -> String {
    static RES: OnceLock<[Regex; 5]> = OnceLock::new();
    let [drop, title, block, tag, spaces] = RES.get_or_init(|| {
        [
            // в regex нет обратных ссылок: каждый тег отдельно
            Regex::new(r"(?is)<script\b.*?</script\s*>|<style\b.*?</style\s*>|<noscript\b.*?</noscript\s*>|<svg\b.*?</svg\s*>|<head\b.*?</head\s*>|<!--.*?-->").unwrap(),
            Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap(),
            Regex::new(r"(?i)<\s*(br|/p|/div|/li|/tr|/h[1-6]|/section|/article|/pre|/blockquote|li|tr)\b[^>]*>").unwrap(),
            Regex::new(r"(?s)<[^>]+>").unwrap(),
            Regex::new(r"[ \t\u{a0}]+").unwrap(),
        ]
    });
    let page_title = title
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| decode_entities(m.as_str().trim()))
        .unwrap_or_default();
    let body = drop.replace_all(html, " ");
    let body = block.replace_all(&body, "\n");
    let body = tag.replace_all(&body, " ");
    let body = decode_entities(&body);
    let body = spaces.replace_all(&body, " ");
    let mut lines: Vec<&str> = Vec::new();
    for l in body.lines().map(str::trim) {
        if l.is_empty() && lines.last().is_some_and(|x| x.is_empty()) {
            continue;
        }
        lines.push(l);
    }
    let text = lines.join("\n").trim().to_string();
    if page_title.is_empty() {
        text
    } else {
        format!("# {page_title}\n\n{text}")
    }
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "laquo" => Some('«'),
            "raquo" => Some('»'),
            "hellip" => Some('…'),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Ответ HTTP для модели: JSON — красиво и коротко, HTML — текстом.
pub fn render_reply(r: &HttpReply, max_chars: usize) -> String {
    let body = if r.content_type.contains("json") {
        serde_json::from_str::<Value>(&r.body)
            .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
            .unwrap_or_else(|_| r.body.clone())
    } else if r.content_type.contains("html") || r.body.trim_start().starts_with('<') {
        html_to_text(&r.body)
    } else {
        r.body.clone()
    };
    let clipped = clip_chars(&body, max_chars);
    let more = if clipped.len() < body.len() {
        bflink_i18n::trs(format!("\n… (обрезано: показано {max_chars} из {} символов)", body.chars().count()))
    } else {
        String::new()
    };
    format!("HTTP {} {}\n{clipped}{more}", r.status, r.content_type)
}

// ------------------------------------------------------------ справочник

/// Описание встроенного действия для `tool_help` и для окна «Инструменты».
#[derive(Debug, Clone, Copy)]
pub struct ToolDoc {
    pub name: &'static str,
    pub group: &'static str,
    /// Только читает: выполняется без вопроса во всех режимах, кроме «Спрашивать».
    pub read_only: bool,
    pub summary: &'static str,
    pub example: &'static str,
}

const fn doc(name: &'static str, group: &'static str, read_only: bool, summary: &'static str, example: &'static str) -> ToolDoc {
    ToolDoc { name, group, read_only, summary, example }
}

static CATALOG: [ToolDoc; 49] = [
    doc("list", "Файлы", true, "Содержимое папки", r#"{"action":"list","path":"src"}"#),
    doc("tree", "Файлы", true, "Дерево папки с размерами (depth 1–8)", r#"{"action":"tree","path":".","depth":2}"#),
    doc("glob", "Файлы", true, "Файлы по шаблону: *.rs, src/**/*.py, *.{md,txt}", r#"{"action":"glob","pattern":"**/*.rs"}"#),
    doc("search", "Файлы", true, "Точный текст во всех файлах", r#"{"action":"search","query":"fn main"}"#),
    doc("grep", "Файлы", true, "Регулярное выражение с контекстом и фильтром файлов", r#"{"action":"grep","pattern":"TODO|FIXME","glob":"*.rs","context":1}"#),
    doc("read", "Файлы", true, "Строки файла: start — с какой, limit — сколько (до 400)", r#"{"action":"read","path":"src/main.rs","start":1,"limit":200}"#),
    doc("outline", "Файлы", true, "Оглавление файла: функции, классы, разделы с номерами строк", r#"{"action":"outline","path":"src/lib.rs"}"#),
    doc("file_info", "Файлы", true, "Размер, строки, кодировка, дата изменения", r#"{"action":"file_info","path":"data.csv"}"#),
    doc("edit", "Правка", false, "Заменить точный фрагмент (old встречается один раз)", r#"{"action":"edit","path":"a.py","old":"x = 1","new":"x = 2"}"#),
    doc("multi_edit", "Правка", false, "Несколько замен в одном файле за раз", r#"{"action":"multi_edit","path":"a.py","edits":[{"old":"a","new":"b"},{"old":"c","new":"d"}]}"#),
    doc("replace_lines", "Правка", false, "Заменить строки start..end (номера из read); пустой content — удалить", r#"{"action":"replace_lines","path":"a.py","start":10,"end":12,"content":"new lines"}"#),
    doc("insert_lines", "Правка", false, "Вставить после строки line (0 — в начало)", r#"{"action":"insert_lines","path":"a.py","line":5,"content":"import os"}"#),
    doc("write", "Правка", false, "Записать файл целиком (существующий — после read)", r##"{"action":"write","path":"notes.md","content":"# Заметки"}"##),
    doc("create", "Правка", false, "Создать новый файл", r#"{"action":"create","path":"new.py","content":"print(1)"}"#),
    doc("delete", "Правка", false, "Удалить файл", r#"{"action":"delete","path":"old.txt"}"#),
    doc("test", "Запуск", false, "Тесты: cargo, pytest, unittest", r#"{"action":"test","runner":"cargo"}"#),
    doc("shell", "Запуск", false, "Команда PowerShell в папке проекта", r#"{"action":"shell","command":"Get-ChildItem"}"#),
    doc("shell_output", "Запуск", true, "Новый вывод фоновой команды (shell с \"background\":true)", r#"{"action":"shell_output","id":"b1"}"#),
    doc("shell_stop", "Запуск", false, "Остановить фоновую команду", r#"{"action":"shell_stop","id":"b1"}"#),
    doc("terminal_read", "Запуск", true, "Последний вывод терминала BFCode", r#"{"action":"terminal_read"}"#),
    doc("calc", "Расчёты", true, "Точный расчёт: + - * / % ^, sqrt, log, round(x;2), min(a;b)", r#"{"action":"calc","expr":"(1024*0.85)^2/3"}"#),
    doc("now", "Расчёты", true, "Сегодняшние дата, время и день недели", r#"{"action":"now"}"#),
    doc("json_query", "Данные", true, "Значение из JSON-файла по пути a.b[0].c, items[*].id", r#"{"action":"json_query","path":"package.json","query":"dependencies"}"#),
    doc("doc_read", "Документы", true, "Текст DOCX/PDF/PPTX/ODT/RTF", r#"{"action":"doc_read","path":"a.docx"}"#),
    doc("doc_write", "Документы", false, "Создать DOCX/PDF/PPTX/MD/HTML", r##"{"action":"doc_write","path":"out.docx","title":"Отчёт","content":"# Раздел"}"##),
    doc("sheet_read", "Документы", true, "Таблица XLSX/CSV/TSV", r#"{"action":"sheet_read","path":"a.xlsx"}"#),
    doc("sheet_write", "Документы", false, "Записать таблицу", r#"{"action":"sheet_write","path":"out.xlsx","rows":[["A","B"],["1","2"]]}"#),
    doc("archive_list", "Документы", true, "Содержимое ZIP/TAR", r#"{"action":"archive_list","path":"a.zip"}"#),
    doc("archive_extract", "Документы", false, "Распаковать архив", r#"{"action":"archive_extract","path":"a.zip","dest":"out"}"#),
    doc("image_info", "Документы", true, "Размер картинки", r#"{"action":"image_info","path":"a.png"}"#),
    doc("image_edit", "Документы", false, "Уменьшить, повернуть, ч/б", r#"{"action":"image_edit","path":"a.png","out":"b.png","max_side":1024}"#),
    doc("git_status", "Git", true, "Ветка и изменённые файлы", r#"{"action":"git_status"}"#),
    doc("git_diff", "Git", true, "Незакоммиченные изменения", r#"{"action":"git_diff"}"#),
    doc("git_commit", "Git", false, "Коммит всех изменений", r#"{"action":"git_commit","message":"fix: …"}"#),
    doc("web_fetch", "Сеть", false, "Страница или API по адресу (текстом); локальные адреса — без вопроса", r#"{"action":"web_fetch","url":"http://127.0.0.1:8080/health"}"#),
    doc("http", "Сеть", false, "HTTP-запрос с методом и JSON-телом к API", r#"{"action":"http","method":"POST","url":"http://127.0.0.1:8080/tokenize","json":{"content":"hi"}}"#),
    doc("connector", "Расширения", false, "Вызов коннектора (HTTP API из connectors.json)", r#"{"action":"connector","name":"llama","endpoint":"health"}"#),
    doc("tool", "Расширения", false, "Инструмент плагина (скрипт)", r#"{"action":"tool","name":"bf-todo/todos","args":{"path":"."}}"#),
    doc("mcp_call", "Расширения", false, "Инструмент MCP-сервера", r#"{"action":"mcp_call","server":"fs","tool":"read_file","args":{}}"#),
    doc("mcp_tools", "Расширения", true, "Найти инструмент MCP и его параметры", r#"{"action":"mcp_tools","server":"arma3","query":"class"}"#),
    doc("skill_list", "Расширения", true, "Список скиллов", r#"{"action":"skill_list"}"#),
    doc("skill_load", "Расширения", true, "Подробные инструкции скилла", r#"{"action":"skill_load","name":"debug"}"#),
    doc("tool_help", "Расширения", true, "Подробности и пример действия", r#"{"action":"tool_help","name":"grep"}"#),
    doc("env_info", "Расширения", true, "ОС и установленные программы (git, cargo, python…)", r#"{"action":"env_info"}"#),
    doc("memory_write", "Память", false, "Заметка в память проекта", r#"{"action":"memory_write","key":"build","value":"cargo build --release"}"#),
    doc("tasks", "План", true, "Закреплённый список задач", r#"{"action":"tasks","items":[{"title":"…","status":"in_progress"}]}"#),
    doc("plan", "План", true, "План в Markdown (в режиме «План» — на утверждение)", r#"{"action":"plan","markdown":"1. …"}"#),
    doc("subagent", "План", true, "Поручить подзадачу субагенту", r#"{"action":"subagent","name":"explore","prompt":"…"}"#),
    doc("done", "План", true, "Закончить ход с ответом", r#"{"action":"done","message":"…"}"#),
];

pub fn catalog() -> &'static [ToolDoc] {
    &CATALOG
}

/// Действия движка, которых нет в справочнике: они нужны интерфейсу или редки.
const EXTRA_ACTIONS: [&str; 14] = [
    "archive_create", "git_branch", "git_push", "browser_open", "windows_list", "screen_shot", "computer_click",
    "computer_type", "artifact_save", "chapter", "side_session", "handoff", "list_agents", "send_message",
];

/// Знает ли движок такое действие (иначе это может быть имя инструмента MCP).
pub fn known_action(action: &str) -> bool {
    CATALOG.iter().any(|d| d.name == action) || EXTRA_ACTIONS.contains(&action)
}

/// Имена всех действий движка.
pub fn action_names() -> impl Iterator<Item = &'static str> {
    CATALOG.iter().map(|d| d.name).chain(EXTRA_ACTIONS)
}

/// Справка по действию или их краткий список.
pub fn tool_help(name: Option<&str>) -> String {
    if let Some(n) = name.map(|n| alias(&n.trim().to_lowercase()).to_string()) {
        if let Some(d) = CATALOG.iter().find(|d| d.name == n) {
            return bflink_i18n::trs(format!(
                "{} ({}{}): {}\nПример: {}",
                d.name,
                d.group,
                if d.read_only { bflink_i18n::tr(", только чтение") } else { bflink_i18n::tr(", с подтверждением") },
                d.summary,
                d.example
            ));
        }
    }
    let mut out = String::from(bflink_i18n::tr("Действия BFCode (tool_help name=… — подробно):\n"));
    let mut group = "";
    for d in CATALOG.iter() {
        if d.group != group {
            group = d.group;
            out.push_str(&format!("\n[{group}] "));
        } else {
            out.push_str(", ");
        }
        out.push_str(d.name);
    }
    out
}

/// Действия, которые только читают: в режимах кроме «Спрашивать» — без вопроса.
pub fn read_only_action(action: &str) -> bool {
    matches!(
        action,
        "glob" | "grep" | "tree" | "outline" | "file_info" | "calc" | "now" | "env_info" | "json_query"
            | "tool_help" | "skill_list" | "skill_load"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dialects_become_bfcode_actions() {
        let v = normalize_request(json!({"tool": "read_file", "arguments": {"file_path": "a.rs"}}));
        assert_eq!(v["action"], "read");
        assert_eq!(v["path"], "a.rs");
        let v = normalize_request(json!({"function": {"name": "str_replace", "arguments": "{\"path\":\"x\",\"old_str\":\"a\",\"new_str\":\"b\"}"}}));
        assert_eq!((v["action"].as_str(), v["old"].as_str(), v["new"].as_str()), (Some("edit"), Some("a"), Some("b")));
        let v = normalize_request(json!({"action": "Final-Answer", "answer": "ok"}));
        assert_eq!((v["action"].as_str(), v["message"].as_str()), (Some("done"), Some("ok")));
        // "name" без аргументов — поле действия, а не его имя
        let v = normalize_request(json!({"action": "git_branch", "name": "bfcode/x"}));
        assert_eq!((v["action"].as_str(), v["name"].as_str()), (Some("git_branch"), Some("bfcode/x")));
    }

    #[test]
    fn calculator_is_exact_enough() {
        assert_eq!(calc("2+2*2").unwrap(), "6");
        assert_eq!(calc("(1+2)^2^2").unwrap(), "81");
        assert_eq!(calc("round(10/3; 2)").unwrap(), "3.33");
        assert_eq!(calc("sqrt(16) + max(1; 7; 3)").unwrap(), "11");
        assert_eq!(calc("-2^2").unwrap(), "-4");
        assert_eq!(calc("1,5 * 2").unwrap(), "3");
        assert!(calc("1/0").is_err());
        assert!(calc("2 +").is_err());
    }

    #[test]
    fn globs_match_like_shells() {
        let r = glob_regex("src/**/*.rs").unwrap();
        assert!(r.is_match("src/a.rs") && r.is_match("src/x/y/b.rs") && !r.is_match("tests/a.rs"));
        let r = glob_regex("*.{md,txt}").unwrap();
        assert!(r.is_match("README.md") && r.is_match("a.TXT") && !r.is_match("a.rs"));
    }

    #[test]
    fn json_paths() {
        let d = json!({"a": {"b": [{"c": 1}, {"c": 2}]}});
        assert_eq!(json_query(&d, "a.b[1].c").unwrap(), json!(2));
        assert_eq!(json_query(&d, "a.b[*].c").unwrap(), json!([1, 2]));
        assert_eq!(json_query(&d, "a.b[-1]").unwrap(), json!({"c": 2}));
    }

    #[test]
    fn local_urls_are_recognised() {
        assert!(is_local_url("http://127.0.0.1:8080/health"));
        assert!(is_local_url("http://localhost/x"));
        assert!(is_local_url("http://192.168.0.84:50052"));
        assert!(!is_local_url("https://example.com/"));
        assert!(!is_local_url("http://127.0.0.1.evil.com/"));
    }

    #[test]
    fn html_becomes_text() {
        let t = html_to_text("<html><head><title>T &amp; S</title><style>x{}</style></head><body><p>Hello&nbsp;<b>world</b></p><script>1</script><li>a</li></body></html>");
        assert!(t.starts_with("# T & S"));
        assert!(t.contains("Hello world"));
        assert!(!t.contains("x{}") && !t.contains("<b>"));
    }
}
