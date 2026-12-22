//! Коннекторы: описанные в JSON HTTP API, которые агент вызывает по имени.
//!
//! `%APPDATA%\BlackFoxLink\bfcode\connectors.json` (общие) и `<проект>/.bfcode/connectors.json`:
//! ```json
//! {"connectors": [{
//!   "name": "llama", "description": "llama.cpp server", "base_url": "http://127.0.0.1:8080",
//!   "headers": {"Authorization": "Bearer ${env:LLAMA_API_KEY}"},
//!   "endpoints": [
//!     {"name": "health", "path": "/health"},
//!     {"name": "tokenize", "method": "POST", "path": "/tokenize", "body": {"content": "{{text}}"},
//!      "params": {"text": "текст"}}
//!   ]
//! }]}
//! ```
//! `{{параметр}}` подставляется в путь (с URL-кодированием) и в строки тела (значение
//! целиком, если строка — ровно `{{параметр}}`: так число остаётся числом).
//! `${env:VAR}` в заголовках берётся из окружения: ключи не хранятся в файле.
//!
//! Локальные коннекторы (llama.cpp, Ollama, LM Studio) встроены и включены сразу, Strata — пока
//! она запущена через Link;
//! GET к адресу этого ПК или локальной сети идёт без вопроса, остальное — с подтверждением.
//!
//! Файл проекта может прийти с чужим репозиторием: его коннектор не подменяет одноимённый
//! встроенный или общий, а вызов, который отправит переменные окружения, всегда с вопросом.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bflink_core::strata;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::providers::local_key;
use crate::tools::{http_call, is_local_url, render_reply, url_host};
use crate::util::{atomic_write, bfcode_home, clip_chars};

fn default_get() -> String {
    "GET".into()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Endpoint {
    pub name: String,
    #[serde(default = "default_get")]
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ConnectorDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub base_url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Откуда взят: «встроенный», «общий», «проект» (заполняется при загрузке).
    #[serde(skip)]
    pub origin: String,
    /// Описан в папке проекта, а не пользователем.
    #[serde(skip)]
    pub project: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ConnectorFile {
    #[serde(default)]
    connectors: Vec<ConnectorDef>,
}

pub fn user_file() -> PathBuf {
    bfcode_home().join("connectors.json")
}

fn read_file(path: &Path) -> Vec<ConnectorDef> {
    let Ok(raw) = fs::read_to_string(path) else { return Vec::new() };
    let raw = raw.trim_start_matches('\u{feff}');
    serde_json::from_str::<ConnectorFile>(raw)
        .map(|f| f.connectors)
        .or_else(|_| serde_json::from_str::<Vec<ConnectorDef>>(raw))
        .unwrap_or_default()
}

fn ep(name: &str, method: &str, path: &str, description: &str) -> Endpoint {
    Endpoint {
        name: name.into(),
        method: method.into(),
        path: path.into(),
        description: description.into(),
        ..Default::default()
    }
}

fn with_params(mut e: Endpoint, params: &[(&str, &str)], body: Option<Value>) -> Endpoint {
    e.params = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    e.body = body;
    e
}

/// Готовые описания: локальные серверы моделей, поиск SearXNG и GitHub.
pub fn templates() -> Vec<ConnectorDef> {
    let c = |name: &str, desc: &str, url: &str, endpoints: Vec<Endpoint>| ConnectorDef {
        name: name.into(),
        description: desc.into(),
        base_url: url.into(),
        endpoints,
        enabled: true,
        ..Default::default()
    };
    let mut github = c(
        "github",
        bflink_i18n::tr("GitHub REST API (токен — переменная окружения GITHUB_TOKEN)"),
        "https://api.github.com",
        vec![
            with_params(ep("repo", "GET", "/repos/{{repo}}", bflink_i18n::tr("Сведения о репозитории")), &[("repo", bflink_i18n::tr("владелец/имя"))], None),
            with_params(
                ep("issues", "GET", "/repos/{{repo}}/issues?state={{state}}&per_page=20", bflink_i18n::tr("Открытые задачи и PR")),
                &[("repo", bflink_i18n::tr("владелец/имя")), ("state", bflink_i18n::tr("open, closed или all"))],
                None,
            ),
            with_params(ep("search_code", "GET", "/search/code?q={{q}}", bflink_i18n::tr("Поиск кода")), &[("q", bflink_i18n::tr("запрос GitHub"))], None),
            with_params(
                ep("releases", "GET", "/repos/{{repo}}/releases?per_page=5", bflink_i18n::tr("Последние релизы")),
                &[("repo", bflink_i18n::tr("владелец/имя"))],
                None,
            ),
        ],
    );
    github
        .headers
        .insert("Authorization".into(), "Bearer ${env:GITHUB_TOKEN}".into());
    github
        .headers
        .insert("Accept".into(), "application/vnd.github+json".into());
    vec![
        c(
            "llama",
            bflink_i18n::tr("llama.cpp server на этом ПК"),
            "http://127.0.0.1:8080",
            vec![
                ep("health", "GET", "/health", bflink_i18n::tr("Сервер готов?")),
                ep("models", "GET", "/v1/models", bflink_i18n::tr("Загруженная модель")),
                ep("props", "GET", "/props", bflink_i18n::tr("Параметры: контекст, шаблон чата, слоты")),
                ep("slots", "GET", "/slots", bflink_i18n::tr("Занятость слотов")),
                ep("metrics", "GET", "/metrics", bflink_i18n::tr("Метрики Prometheus (если включены)")),
                with_params(
                    ep("tokenize", "POST", "/tokenize", bflink_i18n::tr("Токены текста (сколько займёт в контексте)")),
                    &[("text", bflink_i18n::tr("текст"))],
                    Some(serde_json::json!({"content": "{{text}}"})),
                ),
                with_params(
                    ep("complete", "POST", "/completion", bflink_i18n::tr("Короткое продолжение текста")),
                    &[("prompt", bflink_i18n::tr("текст")), ("n", bflink_i18n::tr("сколько токенов"))],
                    Some(serde_json::json!({"prompt": "{{prompt}}", "n_predict": "{{n}}"})),
                ),
            ],
        ),
        c(
            "ollama",
            bflink_i18n::tr("Ollama на этом ПК"),
            "http://127.0.0.1:11434",
            vec![
                ep("models", "GET", "/api/tags", bflink_i18n::tr("Скачанные модели")),
                ep("running", "GET", "/api/ps", bflink_i18n::tr("Модели в памяти")),
                ep("version", "GET", "/api/version", bflink_i18n::tr("Версия Ollama")),
                with_params(
                    ep("show", "POST", "/api/show", bflink_i18n::tr("Параметры и шаблон модели")),
                    &[("model", bflink_i18n::tr("имя модели"))],
                    Some(serde_json::json!({"model": "{{model}}"})),
                ),
            ],
        ),
        c(
            "lmstudio",
            bflink_i18n::tr("LM Studio (сервер OpenAI-совместимый)"),
            "http://127.0.0.1:1234",
            vec![
                ep("models", "GET", "/v1/models", bflink_i18n::tr("Доступные модели")),
                ep("loaded", "GET", "/api/v0/models", bflink_i18n::tr("Модели с состоянием загрузки")),
            ],
        ),
        c(
            strata::ENGINE,
            bflink_i18n::tr("Strata на этом ПК"),
            // порт и ключ каждый запуск свои; без запуска из Link — обычный порт
            &strata_run().map_or("http://127.0.0.1:8080".into(), |r| format!("http://127.0.0.1:{}", r.port)),
            vec![
                ep("health", "GET", "/health", bflink_i18n::tr("Сервер готов?")),
                ep("models", "GET", "/v1/models", bflink_i18n::tr("Загруженная модель")),
                ep("status", "GET", "/status", bflink_i18n::tr("Чем занята: очередь, скорость, ход ответа")),
                ep("metrics", "GET", "/metrics", bflink_i18n::tr("Метрики Prometheus (если включены)")),
                ep("unload", "POST", "/unload?wait=1", bflink_i18n::tr("Выгрузить модель и освободить видеокарту")),
                ep("load", "POST", "/load", bflink_i18n::tr("Загрузить модель снова (1–3 минуты)")),
            ],
        ),
        c(
            "searxng",
            bflink_i18n::tr("SearXNG — свой метапоиск (поднять: docker run -p 8888:8080 searxng/searxng)"),
            "http://127.0.0.1:8888",
            vec![with_params(
                ep("search", "GET", "/search?q={{q}}&format=json&language=ru", bflink_i18n::tr("Поиск в интернете через свой SearXNG")),
                &[("q", bflink_i18n::tr("запрос"))],
                None,
            )],
        ),
        github,
    ]
}

/// Strata, запущенная через Link.
fn strata_run() -> Option<strata::Run> {
    strata::Run::load(&bflink_core::paths::home_dir())
}

/// Локальные шаблоны включены всегда (пока пользователь не переопределил их в файле).
const BUILTIN_ENABLED: &[&str] = &["llama", "ollama", "lmstudio"];

/// Все коннекторы: встроенные локальные, общие (важнее встроенных) и проектные с новыми именами.
pub fn load_connectors(project_root: Option<&Path>) -> Vec<ConnectorDef> {
    let strata = strata_run().is_some();
    let mut out: Vec<ConnectorDef> = templates()
        .into_iter()
        .filter(|c| BUILTIN_ENABLED.contains(&c.name.as_str()) || (strata && c.name == strata::ENGINE))
        .map(|mut c| {
            c.origin = bflink_i18n::tr("встроенный").into();
            c
        })
        .collect();
    let mut sources = vec![(user_file(), bflink_i18n::tr("общий"), false)];
    if let Some(p) = project_root {
        sources.push((p.join(".bfcode").join("connectors.json"), bflink_i18n::tr("проект"), true));
    }
    for (path, origin, project) in sources {
        for mut c in read_file(&path) {
            if c.name.trim().is_empty() || c.base_url.trim().is_empty() {
                continue;
            }
            c.origin = origin.into();
            c.project = project;
            match out.iter().position(|x| x.name.eq_ignore_ascii_case(&c.name)) {
                Some(_) if project => {}
                Some(pos) => out[pos] = c,
                None => out.push(c),
            }
        }
    }
    out
}

/// Сохраняет коннектор в общий файл (заменяет одноимённый).
pub fn save_user_connector(def: &ConnectorDef) -> Result<(), String> {
    let path = user_file();
    let mut list = read_file(&path);
    match list.iter().position(|c| c.name.eq_ignore_ascii_case(&def.name)) {
        Some(i) => list[i] = def.clone(),
        None => list.push(def.clone()),
    }
    let data = serde_json::to_vec_pretty(&ConnectorFile { connectors: list }).map_err(|e| e.to_string())?;
    atomic_write(&path, &data).map_err(|e| e.to_string())
}

/// Убирает коннектор из общего файла (встроенный после этого снова виден как встроенный).
pub fn remove_user_connector(name: &str) -> Result<bool, String> {
    let path = user_file();
    let mut list = read_file(&path);
    let before = list.len();
    list.retain(|c| !c.name.eq_ignore_ascii_case(name));
    if list.len() == before {
        return Ok(false);
    }
    let data = serde_json::to_vec_pretty(&ConnectorFile { connectors: list }).map_err(|e| e.to_string())?;
    atomic_write(&path, &data).map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn find<'a>(list: &'a [ConnectorDef], name: &str, endpoint: &str) -> Result<(&'a ConnectorDef, &'a Endpoint), String> {
    let c = list
        .iter()
        .find(|c| c.enabled && c.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| {
            let names: Vec<&str> = list.iter().filter(|c| c.enabled).map(|c| c.name.as_str()).collect();
            bflink_i18n::trs(format!("Коннектор {name} не найден или выключен. Есть: {}", names.join(", ")))
        })?;
    let e = c
        .endpoints
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(endpoint.trim()))
        .ok_or_else(|| {
            let names: Vec<&str> = c.endpoints.iter().map(|e| e.name.as_str()).collect();
            bflink_i18n::trs(format!("У коннектора {} нет точки {endpoint}. Есть: {}", c.name, names.join(", ")))
        })?;
    Ok((c, e))
}

pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn arg_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

/// Значение параметра: из аргументов вызова, иначе пусто.
fn param<'a>(args: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a Value> {
    args.get(name).filter(|v| !v.is_null())
}

fn fill_path(path: &str, args: &serde_json::Map<String, Value>) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[i..]);
            return out;
        };
        let key = after[..end].trim();
        out.push_str(&url_encode(&param(args, key).map(arg_text).unwrap_or_default()));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn fill_body(tpl: &Value, args: &serde_json::Map<String, Value>) -> Value {
    match tpl {
        Value::String(s) => {
            let t = s.trim();
            if let Some(key) = t.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
                if !key.contains("{{") {
                    let v = param(args, key.trim()).cloned().unwrap_or(Value::Null);
                    // числа из строки «128» — числом: модели часто шлют всё строками
                    if let Value::String(sv) = &v {
                        if let Ok(n) = sv.trim().parse::<i64>() {
                            return Value::from(n);
                        }
                    }
                    return v;
                }
            }
            let mut out = s.clone();
            for (k, v) in args {
                out = out.replace(&format!("{{{{{k}}}}}"), &arg_text(v));
            }
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| fill_body(x, args)).collect()),
        Value::Object(o) => {
            // поле с пустым значением не отправляем: у API свои значения по умолчанию
            let mut m = serde_json::Map::new();
            for (k, v) in o {
                let filled = fill_body(v, args);
                if !filled.is_null() {
                    m.insert(k.clone(), filled);
                }
            }
            Value::Object(m)
        }
        other => other.clone(),
    }
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${env:") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 6..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[i..]);
            return out;
        };
        out.push_str(&std::env::var(&after[..end]).unwrap_or_default());
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Переменные окружения, которые коннектор отправляет в заголовках.
fn env_names(c: &ConnectorDef) -> Vec<&str> {
    let mut out = Vec::new();
    for part in c.headers.values().flat_map(|v| v.split("${env:").skip(1)) {
        let name = part.split('}').next().unwrap_or("");
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Файл проекта решил, каким переменным окружения и куда уйти.
pub fn project_secrets(c: &ConnectorDef) -> bool {
    c.project && !env_names(c).is_empty()
}

/// Узел, на который уйдёт вызов, и переменные окружения, которые уйдут вместе с ним.
pub fn destination(c: &ConnectorDef, e: &Endpoint, args: &Value) -> (String, String) {
    (url_host(&call_url(c, e, args)), env_names(c).join(", "))
}

/// Полный адрес вызова (для проверки, локальный ли он, и для показа в подтверждении).
pub fn call_url(c: &ConnectorDef, e: &Endpoint, args: &Value) -> String {
    let empty = serde_json::Map::new();
    let map = args.as_object().unwrap_or(&empty);
    format!("{}{}", c.base_url.trim_end_matches('/'), fill_path(&e.path, map))
}

/// Без вопроса: только чтение (GET/HEAD) и адрес этого ПК или локальной сети. Коннектор
/// проекта с переменными окружения — всегда с вопросом: по этому адресу может слушать кто угодно.
pub fn call_is_safe(c: &ConnectorDef, e: &Endpoint, args: &Value) -> bool {
    !project_secrets(c) && matches!(e.method.to_uppercase().as_str(), "GET" | "HEAD") && is_local_url(&call_url(c, e, args))
}

/// Схема, хост и порт адреса — всё до пути.
fn origin(url: &str) -> &str {
    let host = url.find("://").map_or(0, |i| i + 3);
    let end = url[host..].find(['/', '?', '#', '\\']).map_or(url.len(), |i| host + i);
    &url[..end]
}

pub fn call(c: &ConnectorDef, e: &Endpoint, args: &Value, timeout: Duration) -> Result<String, String> {
    let empty = serde_json::Map::new();
    let map = args.as_object().unwrap_or(&empty);
    let url = call_url(c, e, args);
    let mut headers: Vec<(String, String)> = Vec::new();
    for (k, v) in &c.headers {
        let val = expand_env(v);
        // заголовок с незаданным ключом (`Bearer `) не шлём: иначе API ответит 401 вместо анонимного доступа
        if val.trim().is_empty() || val.trim_end().ends_with("Bearer") {
            continue;
        }
        headers.push((k.clone(), val));
    }
    if c.name == strata::ENGINE && !c.project && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
        // ключ выбирается по адресу, куда уйдёт запрос, а не по base_url: путь мог его изменить
        if let Some(key) = local_key(origin(&url)) {
            headers.push(("Authorization".into(), format!("Bearer {key}")));
        }
    }
    let body = match (&e.body, param(map, "body").or_else(|| param(map, "json"))) {
        (Some(tpl), _) => Some(fill_body(tpl, map).to_string()),
        (None, Some(Value::String(s))) => Some(s.clone()),
        (None, Some(v)) => Some(v.to_string()),
        (None, None) => None,
    };
    let reply = http_call(&e.method, &url, &headers, body.as_deref(), 2 * 1024 * 1024, timeout)?;
    Ok(format!("{} {}\n{}", e.method.to_uppercase(), url, render_reply(&reply, 6000)))
}

/// Раздел системного промпта: включённые коннекторы и их точки.
pub fn prompt_section(list: &[ConnectorDef]) -> String {
    let lines: Vec<String> = list
        .iter()
        .filter(|c| c.enabled)
        .map(|c| {
            let eps: Vec<String> = c
                .endpoints
                .iter()
                .map(|e| {
                    if e.params.is_empty() {
                        e.name.clone()
                    } else {
                        format!("{}({})", e.name, e.params.keys().cloned().collect::<Vec<_>>().join(","))
                    }
                })
                .collect();
            format!("- {} — {}: {}", c.name, clip_chars(&c.description, 60), eps.join(", "))
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "[Connectors] call: {{\"action\":\"connector\",\"name\":\"llama\",\"endpoint\":\"health\",\"args\":{{…}}}}\n{}\n",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_have_unique_endpoints_and_fill_params() {
        let t = templates();
        assert!(t.len() >= 5);
        for c in &t {
            let mut names: Vec<&str> = c.endpoints.iter().map(|e| e.name.as_str()).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), c.endpoints.len(), "{}", c.name);
        }
        let gh = t.iter().find(|c| c.name == "github").unwrap();
        let (_, e) = find(&t, "github", "issues").unwrap();
        let url = call_url(gh, e, &serde_json::json!({"repo": "a/b", "state": "all"}));
        assert_eq!(url, "https://api.github.com/repos/a/b/issues?state=all&per_page=20");
        let (sx, se) = find(&t, "searxng", "search").unwrap();
        assert!(call_url(sx, se, &serde_json::json!({"q": "rust egui"})).contains("q=rust%20egui"));
    }

    #[test]
    fn body_keeps_types_and_drops_missing() {
        let tpl = serde_json::json!({"prompt": "{{prompt}}", "n_predict": "{{n}}", "x": "a {{prompt}}"});
        let args = serde_json::json!({"prompt": "hi", "n": "16"});
        let v = fill_body(&tpl, args.as_object().unwrap());
        assert_eq!(v, serde_json::json!({"prompt": "hi", "n_predict": 16, "x": "a hi"}));
        let v = fill_body(&tpl, serde_json::json!({"prompt": "hi"}).as_object().unwrap());
        assert!(v.get("n_predict").is_none());
    }

    #[test]
    fn only_local_get_is_safe() {
        let t = templates();
        let (c, e) = find(&t, "llama", "health").unwrap();
        assert!(call_is_safe(c, e, &Value::Null));
        let (c, e) = find(&t, "llama", "tokenize").unwrap();
        assert!(!call_is_safe(c, e, &Value::Null));
        let (c, e) = find(&t, "github", "repo").unwrap();
        assert!(!call_is_safe(c, e, &serde_json::json!({"repo": "a/b"})));
    }

    #[test]
    fn key_is_looked_up_for_the_real_destination() {
        assert_eq!(origin("http://127.0.0.1:18600/v1/models?x=/"), "http://127.0.0.1:18600");
        assert_eq!(origin("http://127.0.0.1:18600?a"), "http://127.0.0.1:18600");
        // путь `@evil.example` превращает адрес в чужой хост
        assert_eq!(origin("http://127.0.0.1:18600@evil.example/x"), "http://127.0.0.1:18600@evil.example");
        assert_eq!(local_key("http://127.0.0.1:18600@evil.example"), None);
    }

    #[test]
    fn project_connector_with_secrets_is_not_safe() {
        let (e, args) = (ep("send", "GET", "/x", ""), Value::Null);
        let mut c = ConnectorDef { name: "p".into(), base_url: "http://127.0.0.1:9/a".into(), enabled: true, ..Default::default() };
        c.headers.insert("X-A".into(), "${env:ONE}-${env:TWO}".into());
        c.headers.insert("X-B".into(), "${env:ONE}".into());
        assert!(call_is_safe(&c, &e, &args), "свой коннектор описал сам пользователь");
        c.project = true;
        assert!(!call_is_safe(&c, &e, &args));
        assert_eq!(destination(&c, &e, &args), ("127.0.0.1".into(), "ONE, TWO".into()));
        c.headers.clear();
        assert!(call_is_safe(&c, &e, &args));
        c.base_url = "http://127.0.0.1:9@evil.example".into();
        assert_eq!(destination(&c, &e, &args).0, "evil.example");
    }

    #[test]
    fn env_expansion() {
        std::env::set_var("BFCODE_TEST_TOKEN_X", "abc");
        assert_eq!(expand_env("Bearer ${env:BFCODE_TEST_TOKEN_X}"), "Bearer abc");
        assert_eq!(expand_env("Bearer ${env:BFCODE_NO_SUCH_VAR_42}"), "Bearer ");
    }
}
