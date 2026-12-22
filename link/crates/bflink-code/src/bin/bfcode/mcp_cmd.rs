//! `bfcode mcp …`: MCP-серверы пользователя в `bfcode/mcp.json`.
//!
//! Значения переменных и заголовков не печатаются никогда, адреса — только узел с портом:
//! токен бывает и в пути, и в аргументах команды.

use bflink_code::extensibility::McpRegistry;
use bflink_code::mcp::{disconnect, list_tools, redact_url, Access, Catalog, McpServerConfig};
use bflink_code::util::{bfcode_home, clip_chars};
use bflink_i18n::{tr, trs};
use serde_json::{json, Value};

use super::args::value;
use super::say;

pub const USAGE: &str = "bfcode mcp list [--json]\n\
    bfcode mcp get ИМЯ [--json]\n\
    bfcode mcp test ИМЯ          подключиться и показать инструменты\n\
    bfcode mcp remove ИМЯ\n\
    bfcode mcp add ИМЯ [ключи] --url АДРЕС\n\
    bfcode mcp add ИМЯ [ключи] -- КОМАНДА [АРГУМЕНТЫ]\n\n\
    --env ИМЯ=ЗНАЧЕНИЕ     переменная для процесса; ${env:ИМЯ} возьмёт значение из окружения\n\
    --header ИМЯ=ЗНАЧЕНИЕ  заголовок HTTP; ключ лучше не хранить в файле: Bearer ${env:ИМЯ}\n\
    --trust                доверять: инструменты «только чтение» идут без вопроса\n\
    --read-only А,Б        инструменты, которые только читают, если сервер их не помечает\n\
    --featured А,Б         инструменты, которые модель видит сразу\n\
    --confirm А,Б          инструменты, которые спрашивают всегда, в любом режиме\n\
    --timeout СЕКУНДЫ      срок одного вызова (по умолчанию 60)";

/// Серверы пользователя. Нечитаемый файл — ошибка, а не пустой список: иначе `add`
/// записал бы поверх него один новый сервер.
pub fn load_user() -> Result<McpRegistry, String> {
    let path = bfcode_home().join("mcp.json");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(McpRegistry::default()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("{} ({e}): {}", tr("mcp.json не читается, исправьте его вручную"), path.display()))
}

fn secret_name(s: &str) -> bool {
    let s = s.to_lowercase();
    ["key", "token", "secret", "passw", "auth", "credential", "bearer", "header"].iter().any(|w| s.contains(w))
}

/// Похоже на сам ключ: длинная смесь букв и цифр без точек и разделителей пути.
fn looks_like_token(s: &str) -> bool {
    s.len() >= 20
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && s.bytes().any(|b| b.is_ascii_digit())
        && s.bytes().any(|b| b.is_ascii_alphabetic())
}

/// Команда или адрес для показа: без токенов в адресах и без значений секретных ключей.
pub fn target(cfg: &McpServerConfig) -> String {
    if cfg.is_http() {
        return cfg.target();
    }
    let mut out = vec![cfg.command.clone()];
    let mut hide_next = false;
    for a in &cfg.args {
        let shown = if std::mem::replace(&mut hide_next, false) || looks_like_token(a) {
            "…".to_string()
        } else if a.contains("://") {
            redact_url(a)
        } else if let Some((name, _)) = a.split_once('=').filter(|(n, _)| secret_name(n)) {
            format!("{name}=…")
        } else {
            hide_next = a.starts_with('-') && secret_name(a);
            a.clone()
        };
        out.push(shown);
    }
    out.join(" ").trim().to_string()
}

fn describe(cfg: &McpServerConfig) -> Value {
    json!({
        "name": cfg.name,
        "transport": if cfg.is_http() { "http" } else { "stdio" },
        "target": target(cfg),
        "enabled": cfg.enabled,
        "trusted": cfg.trusted,
        "read_only": cfg.read_only,
        "featured": cfg.featured,
        "confirm": cfg.confirm,
        "env": cfg.env.keys().collect::<Vec<_>>(),
        "headers": cfg.headers.keys().collect::<Vec<_>>(),
        "timeout_secs": cfg.timeout_secs,
    })
}

fn show(cfg: &McpServerConfig) {
    let mut marks = Vec::new();
    if !cfg.enabled {
        marks.push(tr("выключен"));
    }
    if cfg.trusted {
        marks.push(tr("доверенный"));
    }
    let marks = if marks.is_empty() { String::new() } else { format!(" [{}]", marks.join(", ")) };
    say(&format!("{}{marks} — {}", cfg.name, target(cfg)));
}

fn find<'a>(reg: &'a McpRegistry, name: &str) -> Result<&'a McpServerConfig, String> {
    reg.servers
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("{}: {name}", tr("нет такого MCP-сервера")))
}

fn list_of(s: String) -> impl Iterator<Item = String> {
    s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect::<Vec<_>>().into_iter()
}

/// `ИМЯ=ЗНАЧЕНИЕ`; для заголовка принимается и привычное `Имя: значение`.
fn pair(s: &str, key: &str) -> Result<(String, String), String> {
    let cut = if key == "--header" { s.find([':', '=']) } else { s.find('=') };
    let (name, val) = cut.map_or((s, ""), |i| (&s[..i], &s[i + 1..]));
    if cut.is_none() || name.trim().is_empty() {
        return Err(format!("{key}: {}", tr("нужно ИМЯ=ЗНАЧЕНИЕ")));
    }
    Ok((name.trim().into(), val.trim().into()))
}

fn parse_add(args: &[String]) -> Result<McpServerConfig, String> {
    let mut cfg = McpServerConfig::default();
    let mut it = args.iter().cloned();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--" => {
                cfg.command = it.next().unwrap_or_default();
                cfg.args = it.by_ref().collect();
            }
            "--url" => cfg.url = value(&mut it, "--url")?,
            "--env" => {
                let (k, v) = pair(&value(&mut it, "--env")?, "--env")?;
                cfg.env.insert(k, v);
            }
            "--header" => {
                let (k, v) = pair(&value(&mut it, "--header")?, "--header")?;
                cfg.headers.insert(k, v);
            }
            "--trust" => cfg.trusted = true,
            "--read-only" => cfg.read_only.extend(list_of(value(&mut it, "--read-only")?)),
            "--featured" => cfg.featured.extend(list_of(value(&mut it, "--featured")?)),
            "--confirm" => cfg.confirm.extend(list_of(value(&mut it, "--confirm")?)),
            "--timeout" => {
                cfg.timeout_secs = value(&mut it, "--timeout")?
                    .parse()
                    .ok()
                    .filter(|n| (1..=1800).contains(n))
                    .ok_or_else(|| tr("--timeout: нужно число секунд от 1 до 1800").to_string())?
            }
            s if s.starts_with("--") => return Err(trs(format!("неизвестный ключ {s}"))),
            _ if cfg.name.is_empty() => cfg.name = a.trim().to_string(),
            _ => return Err(tr("команда сервера пишется после «--»").into()),
        }
    }
    if cfg.name.is_empty() {
        return Err(tr("не указано имя сервера").into());
    }
    match (cfg.is_http(), !cfg.command.trim().is_empty()) {
        (true, true) => return Err(tr("укажите либо --url, либо команду после «--»").into()),
        (false, false) => return Err(tr("не указаны ни --url, ни команда после «--»").into()),
        _ => {}
    }
    if cfg.is_http() && !(cfg.url.starts_with("http://") || cfg.url.starts_with("https://")) {
        return Err(tr("--url должен начинаться с http:// или https://").into());
    }
    Ok(cfg)
}

pub fn run(args: &[String]) -> Result<u8, String> {
    let (cmd, rest) = match args.split_first() {
        Some((c, r)) => (c.as_str(), r),
        None => ("--help", args),
    };
    let own: Vec<&String> = rest.iter().take_while(|a| *a != "--").collect();
    if matches!(cmd, "-h" | "--help") || own.iter().any(|a| *a == "--help" || *a == "-h") {
        say(tr(USAGE));
        return Ok(0);
    }
    if cmd == "add" {
        let cfg = parse_add(rest)?;
        let mut reg = load_user()?;
        if find(&reg, &cfg.name).is_ok() {
            return Err(format!("{}: {}", tr("сервер с таким именем уже есть, сначала удалите его"), cfg.name));
        }
        show(&cfg);
        reg.servers.push(cfg);
        reg.save()?;
        return Ok(0);
    }
    let as_json = rest.iter().any(|a| a == "--json");
    let names: Vec<&String> = rest.iter().filter(|a| *a != "--json").collect();
    let name = match (cmd, names.as_slice()) {
        ("list", []) => "",
        ("get" | "remove" | "test", [n]) if !n.starts_with("--") => n.as_str(),
        _ => return Err(format!("{}\n\n{}", tr("не понял команду mcp"), tr(USAGE))),
    };
    let mut reg = load_user()?;
    match cmd {
        "list" if as_json => say(&serde_json::to_string_pretty(&reg.servers.iter().map(describe).collect::<Vec<_>>()).unwrap_or_default()),
        "list" => {
            if reg.servers.is_empty() {
                say(tr("MCP-серверов нет."));
            }
            reg.servers.iter().for_each(show);
        }
        "get" => {
            let v = describe(find(&reg, name)?);
            if as_json {
                say(&serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                for (k, v) in v.as_object().into_iter().flatten() {
                    let text = match v {
                        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
                        Value::String(s) => s.clone(),
                        v => v.to_string(),
                    };
                    say(&format!("{k}: {text}"));
                }
            }
        }
        "remove" => {
            let name = find(&reg, name)?.name.clone();
            reg.servers.retain(|s| s.name != name);
            reg.save()?;
            say(&format!("{}: {name}", tr("Удалён")));
        }
        _ => {
            let cfg = find(&reg, name)?.clone();
            let tools = list_tools(&cfg, None)?;
            disconnect(&cfg);
            let catalog = Catalog { servers: vec![(cfg.clone(), tools.clone())] };
            if as_json {
                let list: Vec<Value> = tools
                    .iter()
                    .map(|t| json!({"name": t.name, "description": t.description, "read_only": t.read_only, "asks": catalog.access(&cfg.name, &t.name) != Access::Read}))
                    .collect();
                say(&serde_json::to_string_pretty(&list).unwrap_or_default());
                return Ok(0);
            }
            say(&format!("{}: {}, {}: {}", cfg.name, tr("работает"), tr("инструментов"), tools.len()));
            for t in &tools {
                let mark = match catalog.access(&cfg.name, &t.name) {
                    Access::Read => tr("без вопроса"),
                    Access::Ask => tr("по режиму разрешений"),
                    Access::Confirm => tr("всегда с вопросом"),
                };
                let about = t.description.lines().next().unwrap_or("");
                say(&format!("  {} [{mark}] {}", t.signature(), clip_chars(about, 80)));
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(line: &[&str]) -> Result<McpServerConfig, String> {
        parse_add(&line.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn add_reads_both_transports() {
        let c = add(&["docs", "--trust", "--read-only", "a, b", "--confirm", "c", "--env", "A=1=2", "--", "npx", "-y", "--url"]).unwrap();
        assert_eq!((c.command.as_str(), c.args.as_slice()), ("npx", &["-y".to_string(), "--url".to_string()][..]));
        assert!(c.trusted && !c.is_http());
        assert_eq!(c.read_only, ["a", "b"]);
        assert_eq!(c.env["A"], "1=2");
        let c = add(&["bus", "--url", "http://127.0.0.1:1/x", "--header", "Authorization: Bearer ${env:K}", "--header", "X-A=b:c"]).unwrap();
        assert_eq!(c.headers["Authorization"], "Bearer ${env:K}");
        assert_eq!(c.headers["X-A"], "b:c");
        for bad in [&["x"][..], &["--url", "http://a"], &["x", "--url", "ftp://a"], &["x", "npx"], &["x", "--url", "http://a", "--", "npx"], &["x", "--env", "A", "--", "b"]] {
            assert!(add(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn secrets_are_not_shown() {
        let c = add(&["x", "--env", "K=S1", "--", "npx", "mcp-remote", "https://h/mcp/S2?k=S3", "--api-key", "S4", "--token=S5", "--header", "Authorization: Bearer S6", "sk-S7abcdefghij0123456789", "--port", "80"]).unwrap();
        let shown = format!("{} {}", target(&c), describe(&c));
        for s in ["S1", "S2", "S3", "S4", "S5", "S6", "S7"] {
            assert!(!shown.contains(s), "{s}: {shown}");
        }
        assert!(shown.contains("https://h/…") && shown.contains("--port 80"), "{shown}");
    }
}
