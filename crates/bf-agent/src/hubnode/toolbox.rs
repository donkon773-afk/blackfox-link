//! Пакет «Инструменты» на узле: `toolbox_catalog`, `toolbox_run` (node_agent.py стр. ~4345–4500) и
//! контракт `hub_toolbox.core` (`allowed`, `validate`, `describe`, пределы).
//!
//! Каталог — снимок хаба `hub/defaults/toolbox.json` (86 инструментов), вшитый в bf-agent. Исполнение:
//! часть простых инструментов — на Rust прямо в агенте (`NATIVE`); остальные — прежним рабочим процессом
//! `python -m hub_toolbox.runner`, если рядом с агентом лежит папка `hub_toolbox` (как у Python-агента) и
//! есть Python; иначе — понятный отказ.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::Digest;

use super::{HubNode, py_str};

pub const NOT_INSTALLED: &str = "на узле нет пакета инструментов (папки hub_toolbox рядом с агентом) — обновите агента";
pub const MAX_FILES_BYTES: usize = 512 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_STR: usize = 4_000;
const MAX_TEXT: usize = 2_000_000;
const MAX_FILE: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 20;

/// Инструменты, исполняемые bf-agent без Python.
pub const NATIVE: [&str; 6] = ["text.stats", "text.uuid", "text.case", "text.hash", "net.dns", "net.tcp_check"];

pub fn snapshot() -> &'static Value {
    static S: OnceLock<Value> = OnceLock::new();
    S.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("../../../../hub/defaults/toolbox.json")).expect("hub/defaults/toolbox.json");
        v["value"].clone()
    })
}

fn tools() -> &'static [Value] {
    snapshot()["tools"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// `core.allowed`: роль видит уровни не выше своего.
pub fn allowed(tool: &Value, role: &str) -> bool {
    let risk = tool["risk"].as_str().unwrap_or("");
    match role {
        "user" => risk == "safe",
        "admin" => risk == "safe" || risk == "net",
        "super_admin" | "dev_admin" => true,
        _ => false,
    }
}

fn python(node: &HubNode) -> Option<PathBuf> {
    node.host.which("python").or_else(|| node.host.which("python3")).or_else(|| node.host.which("py"))
}

fn runner_available(node: &HubNode) -> bool {
    node.cfg.dir.join("hub_toolbox").join("runner.py").is_file() && python(node).is_some()
}

/// Работает ли инструмент на этом узле: свой код или рабочий процесс Python; программы из `needs` — в PATH.
fn available(node: &HubNode, tool: &Value) -> bool {
    let id = tool["id"].as_str().unwrap_or("");
    if NATIVE.contains(&id) {
        return true;
    }
    let needs: Vec<&str> = tool["needs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    runner_available(node) && (needs.is_empty() || needs.iter().any(|n| node.host.which(n).is_some()))
}

/// `toolbox_catalog`.
pub fn catalog(node: &HubNode, args: &Value) -> Value {
    let role = Some(py_str(args.get("role").unwrap_or(&Value::Null))).filter(|s| !s.is_empty()).unwrap_or("user".into());
    let list: Vec<Value> = tools()
        .iter()
        .filter(|t| allowed(t, &role))
        .map(|t| {
            let mut d = t.clone();
            d["available"] = json!(available(node, t));
            d
        })
        .collect();
    json!({"ok": true, "output": {"tools": list, "categories": snapshot()["categories"]}})
}

/// Значение аргумента (`core._value`).
fn value(p: &Value, raw: &Value) -> Result<Value, String> {
    let label = format!("«{}»", p["label"].as_str().unwrap_or(""));
    let ty = p["type"].as_str().unwrap_or("str");
    match ty {
        "file" | "files" => Ok(raw.clone()),
        "bool" => {
            if let Some(b) = raw.as_bool() {
                return Ok(json!(b));
            }
            let s = py_str(raw).to_lowercase();
            match s.as_str() {
                "true" | "1" | "да" | "on" => Ok(json!(true)),
                "false" | "0" | "нет" | "off" | "" => Ok(json!(false)),
                _ => Err(bflink_i18n::trs(format!("{label}: нужно да или нет"))),
            }
        }
        "int" | "float" => {
            let s = py_str(raw).trim().to_string();
            let n: Option<f64> = if raw.is_boolean() {
                None
            } else if ty == "int" {
                s.parse::<i64>().ok().map(|x| x as f64)
            } else {
                s.replace(',', ".").parse::<f64>().ok()
            };
            let Some(n) = n else {
                return Err(bflink_i18n::trs(format!("{label}: нужно {}", if ty == "int" { bflink_i18n::tr("целое число") } else { bflink_i18n::tr("число") })));
            };
            let (lo, hi) = (p["min"].as_f64(), p["max"].as_f64());
            if !n.is_finite() || lo.is_some_and(|l| n < l) || hi.is_some_and(|h| n > h) {
                let f = |v: Option<f64>| v.map(|x| if x.fract() == 0.0 { format!("{}", x as i64) } else { x.to_string() }).unwrap_or("None".into());
                return Err(bflink_i18n::trs(format!("{label}: допустимо от {} до {}", f(lo), f(hi))));
            }
            Ok(if ty == "int" { json!(n as i64) } else { json!(n) })
        }
        _ => {
            let Some(s) = raw.as_str() else {
                return Err(bflink_i18n::trs(format!("{label}: нужен текст")));
            };
            if ty == "choice" {
                let vals: Vec<String> = p["choices"].as_array().into_iter().flatten().map(|c| py_str(&c[0])).collect();
                if !vals.iter().any(|v| v == s) {
                    return Err(bflink_i18n::trs(format!("{label}: допустимые значения — {}", vals.join(", "))));
                }
                return Ok(json!(s));
            }
            let limit = if ty == "text" { MAX_TEXT } else { MAX_STR };
            if s.chars().count() > limit {
                return Err(bflink_i18n::trs(format!("{label}: не длиннее {limit} символов")));
            }
            if ty == "path" && s.contains('\0') {
                return Err(bflink_i18n::trs(format!("{label}: неверный путь")));
            }
            Ok(json!(s))
        }
    }
}

/// `core.validate`: проверенные аргументы со значениями по умолчанию.
fn validate(tool: &Value, args: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for p in tool["params"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().unwrap_or("");
        let ty = p["type"].as_str().unwrap_or("str");
        let required = p["required"].as_bool().unwrap_or(false);
        let raw = args.get(name).cloned().unwrap_or(Value::Null);
        let empty = raw == json!("");
        if raw.is_null() || (empty && ty != "text" && ty != "str") || (empty && required) {
            if required {
                return Err(bflink_i18n::trs(format!("Заполните поле «{}»", p["label"].as_str().unwrap_or(""))));
            }
            out.insert(name.into(), p.get("default").cloned().unwrap_or(Value::Null));
            continue;
        }
        out.insert(name.into(), value(p, &raw)?);
    }
    Ok(out)
}

fn clean_name(raw: &Value) -> Result<String, String> {
    let s = py_str(raw).replace('\\', "/");
    let name: String = s.rsplit('/').next().unwrap_or("").trim().chars().take(120).collect();
    if name.is_empty() || name.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
        return Err(bflink_i18n::tr("некорректное имя файла").into());
    }
    Ok(name)
}

/// `_toolbox_file_arg`: `{"name", "b64"}`, общий предел сырых байт — под предел тела /exec.
fn file_arg(spec: &Value, budget: &mut usize) -> Result<(String, Vec<u8>), String> {
    let o = spec.as_object().filter(|o| o.keys().all(|k| k == "name" || k == "b64") && o.get("b64").is_some_and(Value::is_string));
    let Some(o) = o else {
        return Err(bflink_i18n::tr("файл задаётся объектом {\"name\", \"b64\"}").into());
    };
    let b64 = o["b64"].as_str().unwrap();
    let limit_kb = MAX_FILES_BYTES / 1024;
    if b64.len() > (*budget * 4) / 3 + 64 {
        return Err(bflink_i18n::trs(format!("общий размер файлов превышает {limit_kb} КБ (предел тела запроса /exec)")));
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| bflink_i18n::tr("содержимое файла не является корректным base64").to_string())?;
    if raw.len() > *budget {
        return Err(bflink_i18n::trs(format!("общий размер файлов превышает {limit_kb} КБ (предел тела запроса /exec)")));
    }
    *budget -= raw.len();
    Ok((clean_name(o.get("name").unwrap_or(&Value::Null))?, raw))
}

fn result(text: String, table: Option<(Vec<&str>, Vec<Vec<Value>>)>, data: Value) -> Value {
    let mut a = json!({"ok": true, "text": text, "data": data, "files": []});
    if let Some((cols, rows)) = table {
        a["table"] = json!({"columns": cols, "rows": rows});
    }
    a
}

fn native(id: &str, a: &Map<String, Value>) -> Result<Value, String> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match id {
        "text.stats" => {
            let t = s("text");
            let no_space = t.chars().filter(|c| !c.is_whitespace()).count();
            let letters = t.chars().filter(|c| c.is_alphabetic()).count();
            let digits = t.chars().filter(|c| c.is_numeric()).count();
            let words = t.split_whitespace().count();
            let lines = t.lines().count();
            let paras = Regex::new(r"\n\s*\n").unwrap().split(&t).filter(|b| !b.trim().is_empty()).count();
            let rows = vec![(bflink_i18n::tr("Символов всего"), t.chars().count()), (bflink_i18n::tr("Символов без пробелов"), no_space), (bflink_i18n::tr("Букв"), letters),
                            (bflink_i18n::tr("Цифр"), digits), (bflink_i18n::tr("Слов"), words), (bflink_i18n::tr("Строк"), lines), (bflink_i18n::tr("Абзацев"), paras)];
            Ok(result(
                rows.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n"),
                Some((vec![bflink_i18n::tr("Показатель"), bflink_i18n::tr("Значение")], rows.iter().map(|(k, v)| vec![json!(k), json!(v)]).collect())),
                json!({"chars": t.chars().count(), "chars_no_spaces": no_space, "letters": letters, "digits": digits,
                       "words": words, "lines": lines, "paragraphs": paras}),
            ))
        }
        "text.uuid" => {
            let n = a.get("count").and_then(Value::as_i64).unwrap_or(1).clamp(1, 100);
            let ids: Vec<String> = (0..n)
                .map(|_| {
                    let mut b = [0u8; 16];
                    let _ = getrandom::fill(&mut b);
                    b[6] = (b[6] & 0x0f) | 0x40;
                    b[8] = (b[8] & 0x3f) | 0x80;
                    let h = hex::encode(b);
                    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
                })
                .collect();
            Ok(result(ids.join("\n"), Some((vec!["UUID"], ids.iter().map(|u| vec![json!(u)]).collect())), json!({"uuids": ids})))
        }
        "text.case" => {
            let (t, mode) = (s("text"), s("mode"));
            let word = Regex::new(r"[^\W\d_]+").unwrap();
            let cap = |w: &str| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
            };
            let out = match mode.as_str() {
                "upper" => t.to_uppercase(),
                "lower" => t.to_lowercase(),
                "title" => word.replace_all(&t, |m: &regex::Captures| cap(&m[0])).into_owned(),
                _ => {
                    // граница «строчная/цифра → заглавная» (camelCase) — пробел
                    let mut spaced = String::new();
                    let mut prev: Option<char> = None;
                    for c in t.chars() {
                        if let Some(p) = prev
                            && (p.is_lowercase() || p.is_ascii_digit())
                            && c.is_uppercase()
                        {
                            spaced.push(' ');
                        }
                        spaced.push(c);
                        prev = Some(c);
                    }
                    let words: Vec<String> = word.find_iter(&spaced).map(|m| m.as_str().to_string()).collect();
                    if words.is_empty() {
                        return Err(bflink_i18n::tr("В тексте нет слов из букв — не к чему применять регистр").into());
                    }
                    match mode.as_str() {
                        "camel" => words[0].to_lowercase() + &words[1..].iter().map(|w| cap(w)).collect::<String>(),
                        "snake" => words.iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("_"),
                        _ => words.iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("-"),
                    }
                }
            };
            Ok(result(out.clone(), None, json!({"text": out, "mode": mode})))
        }
        "text.hash" => {
            let (text, alg) = (s("text"), s("algorithm"));
            let file = a.get("file").filter(|f| !f.is_null());
            if file.is_some() && !text.is_empty() {
                return Err(bflink_i18n::tr("Укажите что-то одно: текст или файл").into());
            }
            let (data, source) = match file {
                Some(f) => {
                    let b = base64::engine::general_purpose::STANDARD.decode(f["b64"].as_str().unwrap_or("")).unwrap_or_default();
                    (b, bflink_i18n::trs(format!("файл «{}»", f["__file__"].as_str().unwrap_or(""))))
                }
                None if !text.is_empty() => (text.into_bytes(), bflink_i18n::tr("переданный текст").to_string()),
                None => return Err(bflink_i18n::tr("Нужен текст или файл, чтобы посчитать хеш").into()),
            };
            let digest = match alg.as_str() {
                "sha256" => hex::encode(sha2::Sha256::digest(&data)),
                "sha512" => hex::encode(sha2::Sha512::digest(&data)),
                _ => return Err(format!("FALLBACK:{alg}")),
            };
            let expected = s("expected");
            let matched = (!expected.is_empty()).then(|| digest == expected.trim().to_lowercase());
            let mut rows = vec![vec![json!("Алгоритм"), json!(alg)], vec![json!("Источник"), json!(source)], vec![json!("Хеш"), json!(digest)]];
            let mut text_out = bflink_i18n::trs(format!("Хеш ({alg}): {digest}"));
            if let Some(m) = matched {
                rows.push(vec![json!("Сверка с ожидаемым хешем"), json!(if m { "совпадает" } else { "НЕ совпадает" })]);
                text_out += if m { bflink_i18n::tr("\nСверка с ожидаемым: совпадает — данные не менялись.") } else { bflink_i18n::tr("\nСверка с ожидаемым: НЕ совпадает — содержимое другое.") };
            }
            Ok(result(text_out, Some((vec![bflink_i18n::tr("Поле"), bflink_i18n::tr("Значение")], rows)), json!({"algorithm": alg, "hexdigest": digest, "match": matched})))
        }
        "net.dns" => {
            use std::net::ToSocketAddrs;
            let host = net_host(&s("host"))?;
            let answers = (host.as_str(), 0)
                .to_socket_addrs()
                .map_err(|e| bflink_i18n::trs(format!("DNS не смог разрешить «{host}»: {}", e.to_string().chars().take(240).collect::<String>())))?;
            let mut found: Vec<(String, &str)> = vec![];
            for a in answers {
                let item = (a.ip().to_string(), if a.is_ipv4() { "IPv4" } else { "IPv6" });
                if !found.contains(&item) {
                    found.push(item);
                }
            }
            if found.is_empty() {
                return Err(bflink_i18n::trs(format!("DNS не вернул адресов IPv4 или IPv6 для «{host}»")));
            }
            let list = found.iter().map(|f| f.0.clone()).collect::<Vec<_>>().join(", ");
            Ok(result(
                bflink_i18n::trs(format!("DNS для «{host}»: {list}")),
                Some((vec![bflink_i18n::tr("Адрес"), bflink_i18n::tr("Семейство")], found.iter().map(|(a, f)| vec![json!(a), json!(f)]).collect())),
                json!({"host": host, "addresses": found.iter().map(|(a, f)| json!({"address": a, "family": f})).collect::<Vec<_>>()}),
            ))
        }
        "net.tcp_check" => {
            use std::net::ToSocketAddrs;
            let host = net_host(&s("host"))?;
            let port = a.get("port").and_then(Value::as_i64).unwrap_or(0) as u16;
            let timeout = Duration::from_secs_f64(a.get("timeout").and_then(Value::as_f64).unwrap_or(5.0));
            let t0 = Instant::now();
            // socket.create_connection: адреса по очереди, до первого успешного
            let r = (host.as_str(), port).to_socket_addrs().and_then(|addrs| {
                let mut last = std::io::Error::other(bflink_i18n::tr("нет адресов"));
                for addr in addrs {
                    match std::net::TcpStream::connect_timeout(&addr, timeout) {
                        Ok(c) => return Ok(c),
                        Err(e) => last = e,
                    }
                }
                Err(last)
            });
            let ms = (t0.elapsed().as_secs_f64() * 10_000.0).round() / 10.0;
            Ok(match r {
                Ok(_) => result(bflink_i18n::trs(format!("Порт {port} на «{host}» доступен. Подключение заняло {ms:.1} мс.")), None,
                                json!({"host": host, "port": port, "reachable": true, "elapsed_ms": ms})),
                Err(e) => {
                    let reason: String = e.to_string().chars().take(240).collect();
                    result(bflink_i18n::trs(format!("Порт {port} на «{host}» недоступен: {reason}. Время: {ms:.1} мс.")), None,
                           json!({"host": host, "port": port, "reachable": false, "elapsed_ms": ms, "error": reason}))
                }
            })
        }
        _ => Err(format!("FALLBACK:{id}")),
    }
}

/// `tools_net._host`: IP как есть, иначе имя в IDNA (здесь — только ASCII) с проверкой меток.
fn net_host(raw: &str) -> Result<String, String> {
    let v = raw.trim();
    if v.is_empty() || v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || (c as u32) < 32) {
        return Err(bflink_i18n::tr("Имя узла пустое или содержит недопустимые символы").into());
    }
    if let Ok(ip) = v.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    let v = v.strip_suffix('.').unwrap_or(v);
    if !v.is_ascii() {
        return Err(bflink_i18n::tr("Имя узла не удалось преобразовать в IDNA").into());
    }
    let label = Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$").unwrap();
    if v.len() > 253 || v.split('.').any(|l| !label.is_match(l)) {
        return Err(bflink_i18n::tr("Неверное имя узла: проверьте длину и метки домена").into());
    }
    Ok(v.to_string())
}

/// Рабочий процесс `python -m hub_toolbox.runner` (папка hub_toolbox рядом с агентом).
fn via_runner(node: &HubNode, tool: &Value, values: &Map<String, Value>) -> Value {
    let Some(py) = python(node) else {
        return json!({"ok": false, "error": NOT_INSTALLED});
    };
    let args: Map<String, Value> = values.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
    let req = serde_json::to_vec(&json!({"tool": tool["id"], "args": args})).unwrap();
    let env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| !["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "AUTH"].iter().any(|m| k.to_uppercase().contains(m)))
        .chain([("PYTHONIOENCODING".to_string(), "utf-8".to_string())])
        .collect();
    let timeout = tool["timeout"].as_u64().unwrap_or(60);
    let argv = vec![py.to_string_lossy().into_owned(), "-m".into(), "hub_toolbox.runner".into()];
    let o = node.host.run(&argv, Duration::from_secs(timeout), Some(&node.cfg.dir), Some(env), Some(&req));
    if o.timed_out {
        return json!({"ok": false, "error": format!("Инструмент не уложился в {timeout} с и остановлен")});
    }
    if o.code != 0 || o.stdout.is_empty() || o.stdout.len() > 96 * 1024 * 1024 {
        let e = String::from_utf8_lossy(&o.stderr).trim().lines().last().map(|l| l.chars().take(300).collect::<String>());
        return json!({"ok": false, "error": format!("Инструмент завершился с ошибкой{}", e.map(|t| format!(": {t}")).unwrap_or_default())});
    }
    serde_json::from_slice(&o.stdout).unwrap_or_else(|_| json!({"ok": false, "error": "Инструмент вернул неверный ответ"}))
}

/// `toolbox_run`.
pub fn run(node: &HubNode, args: &Value) -> Value {
    let id = py_str(args.get("tool").unwrap_or(&Value::Null)).trim().to_string();
    let Some(tool) = tools().iter().find(|t| t["id"] == id.as_str()) else {
        return json!({"ok": false, "error": format!("Неизвестный инструмент: {id}")});
    };
    let role = Some(py_str(args.get("role").unwrap_or(&Value::Null))).filter(|s| !s.is_empty()).unwrap_or("user".into());
    if !allowed(tool, &role) {
        return json!({"ok": false, "error": format!("инструмент «{id}» недоступен роли «{role}» на узле")});
    }
    let raw_args = match args.get("args") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => return json!({"ok": false, "error": "args должен быть объектом"}),
    };
    let raw_files = match args.get("files") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => return json!({"ok": false, "error": "files должен быть объектом {имя параметра: список файлов}"}),
    };
    let params: Vec<&Value> = tool["params"].as_array().into_iter().flatten().collect();
    let known: Vec<&str> = params.iter().filter_map(|p| p["name"].as_str()).collect();
    let mut unknown: Vec<&String> = raw_args.keys().chain(raw_files.keys()).filter(|k| !known.contains(&k.as_str())).collect();
    if !unknown.is_empty() {
        unknown.sort();
        unknown.dedup();
        return json!({"ok": false, "error": format!("Лишние поля: {}", unknown.iter().take(5).map(|s| s.as_str()).collect::<Vec<_>>().join(", "))});
    }
    let mut budget = MAX_FILES_BYTES;
    let mut resolved = Map::new();
    for p in &params {
        let name = p["name"].as_str().unwrap_or("");
        if let Some(specs) = raw_files.get(name) {
            let label = p["label"].as_str().unwrap_or("");
            let Some(list) = specs.as_array().filter(|l| (1..=MAX_FILES).contains(&l.len())) else {
                return json!({"ok": false, "error": format!("«{label}»: приложите от 1 до {MAX_FILES} файлов")});
            };
            let mut items = vec![];
            for s in list {
                match file_arg(s, &mut budget) {
                    Ok((n, data)) => {
                        if data.len() > MAX_FILE {
                            return json!({"ok": false, "error": format!("«{label}»: файл «{n}» больше {} МБ", MAX_FILE / 1048576)});
                        }
                        items.push(json!({"__file__": n, "b64": base64::engine::general_purpose::STANDARD.encode(data)}));
                    }
                    Err(e) => return json!({"ok": false, "error": e}),
                }
            }
            resolved.insert(name.into(), if p["type"] == "file" { items[0].clone() } else { Value::Array(items) });
        } else if let Some(v) = raw_args.get(name) {
            resolved.insert(name.into(), v.clone());
        }
    }
    let values = match validate(tool, &resolved) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    let t0 = Instant::now();
    let answer = match native(&id, &values) {
        Ok(a) => a,
        Err(e) if e.starts_with("FALLBACK:") => {
            if !runner_available(node) {
                return json!({"ok": false, "error": format!("{NOT_INSTALLED} (в bf-agent встроены только: {})", NATIVE.join(", "))});
            }
            via_runner(node, tool, &values)
        }
        Err(e) => json!({"ok": false, "error": e}),
    };
    let ms = t0.elapsed().as_millis() as u64;
    if answer["ok"] != true {
        let e = Some(py_str(&answer["error"])).filter(|s| !s.is_empty()).unwrap_or(bflink_i18n::tr("инструмент завершился с ошибкой").into());
        return json!({"ok": false, "error": e, "tool": id, "duration_ms": ms});
    }
    let files: Vec<(String, Vec<u8>)> = answer["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| (py_str(&f["name"]), base64::engine::general_purpose::STANDARD.decode(f["b64"].as_str().unwrap_or("")).unwrap_or_default()))
        .collect();
    if files.iter().map(|f| f.1.len()).sum::<usize>() > MAX_OUTPUT_BYTES {
        return json!({"ok": false, "error": format!("выходные файлы превышают предел {} МБ", MAX_OUTPUT_BYTES / 1048576), "tool": id});
    }
    let mut out = json!({"tool": id, "text": answer.get("text").cloned().unwrap_or(json!("")), "data": answer.get("data").cloned().unwrap_or(Value::Null),
        "duration_ms": ms, "files": files.iter().map(|(n, d)| json!({"name": n, "size": d.len(), "b64": base64::engine::general_purpose::STANDARD.encode(d)})).collect::<Vec<_>>()});
    if answer.get("table").is_some_and(super::truthy) {
        out["table"] = answer["table"].clone();
    }
    json!({"ok": true, "output": out})
}
