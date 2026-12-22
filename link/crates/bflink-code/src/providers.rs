//! Провайдеры моделей (локальные, LAN-машины BlackFox Link, облачные/внешние OpenAI-API),
//! SSH-подключения, пресеты окружений (Presets/Environments) и потоковый вызов с поддержкой
//! мультимодальных вложений (изображения data-URI) и `tool_calls`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use bflink_core::strata;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::estimate_tokens;
use crate::loopback_base;
use crate::session::{Effort, OutputStyle, PermissionMode, WorkMode};
use crate::util::{atomic_write, bfcode_home, clip_chars, new_id, run_cmd};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Local,
    Lan,
    CloudOpenAi,
}

/// Профиль внешнего/облачного провайдера OpenAI-совместимого API.
/// API-ключ НЕ хранится здесь — только в `bfcode/secrets.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub default_model: String,
    #[serde(default)]
    pub supports_vision: bool,
}

/// Профиль SSH-машины для удалённой работы.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshProfile {
    pub id: String,
    pub label: String,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub key_path: String,
    #[serde(default)]
    pub remote_dir: String,
}

fn default_ssh_port() -> u16 {
    22
}

/// Сохранённый пресет окружения запуска.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvPreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub work_mode: WorkMode,
    #[serde(default = "default_local")]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub fast_mode: bool,
    #[serde(default)]
    pub output_style: OutputStyle,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    #[serde(default = "default_temp")]
    pub temperature: f32,
}

fn default_local() -> String {
    "local".into()
}
fn default_temp() -> f32 {
    0.2
}

/// Секреты (ключи облачных провайдеров). Хранятся отдельно от настроек и транскриптов.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecretsStore {
    #[serde(default)]
    pub provider_keys: BTreeMap<String, String>,
    #[serde(default)]
    pub remote_control_token: String,
}

impl SecretsStore {
    fn path() -> PathBuf {
        bfcode_home().join("secrets.json")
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
}

/// Хранилище провайдеров, SSH-профилей и пресетов окружения.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnvRegistry {
    #[serde(default)]
    pub providers: Vec<ProviderProfile>,
    #[serde(default)]
    pub ssh_profiles: Vec<SshProfile>,
    #[serde(default)]
    pub presets: Vec<EnvPreset>,
}

impl EnvRegistry {
    fn path() -> PathBuf {
        bfcode_home().join("environments.json")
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

    pub fn add_provider(&mut self, name: String, base_url: String, default_model: String, supports_vision: bool) -> String {
        let id = new_id("prov");
        self.providers.push(ProviderProfile {
            id: id.clone(),
            name,
            kind: if loopback_base(&base_url).is_some() {
                ProviderKind::Local
            } else {
                ProviderKind::CloudOpenAi
            },
            base_url: base_url.trim_end_matches('/').to_string(),
            default_model,
            supports_vision,
        });
        let _ = self.save();
        id
    }

    /// Профиль сервера Strata на этом ПК, запущенного не через Link: к нему привязан её ключ.
    /// Возвращает id профиля.
    pub fn set_strata(&mut self, base_url: &str) -> &'static str {
        self.providers.retain(|p| p.id != strata::ENGINE);
        self.providers.push(ProviderProfile {
            id: strata::ENGINE.into(),
            name: "Strata".into(),
            kind: ProviderKind::Local,
            base_url: base_url.into(),
            default_model: String::new(),
            supports_vision: true,
        });
        strata::ENGINE
    }

    pub fn add_ssh(&mut self, label: String, host: String, port: u16, user: String, key_path: String, remote_dir: String) -> String {
        let id = new_id("ssh");
        self.ssh_profiles.push(SshProfile {
            id: id.clone(),
            label,
            host,
            port: if port == 0 { 22 } else { port },
            user,
            key_path,
            remote_dir,
        });
        let _ = self.save();
        id
    }
}

/// Ключ сервера на этом ПК: Strata, запущенной через Link, или профиля с этим же адресом.
/// Для других адресов ключа нет, поэтому уйти он может только туда, для чего сохранён.
pub fn local_key(base_url: &str) -> Option<String> {
    let base = loopback_base(base_url)?;
    strata::Run::key_for(&bflink_core::paths::home_dir(), &base).or_else(|| {
        let env = EnvRegistry::load();
        let profile = env
            .providers
            .iter()
            .find(|p| loopback_base(&p.base_url).as_ref() == Some(&base))?;
        SecretsStore::load().provider_keys.remove(&profile.id)
    })
}

/// Ключ для запроса: явный, а если его не дали — сохранённый для этого адреса.
fn key_for(api_key: Option<&str>, base: &str) -> Option<String> {
    api_key
        .map(str::to_string)
        .filter(|k| !k.trim().is_empty())
        .or_else(|| local_key(base))
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
}

/// Сколько токенов отдать рассуждениям Strata. Не больше самого ответа: они считаются в общий
/// предел `max_tokens`, который для Strata увеличивается на эту величину.
fn reasoning_budget(effort: Effort, max_tokens: u32) -> u32 {
    let budget = match effort {
        Effort::Low => 512,
        Effort::Medium => 2048,
        Effort::High => 4096,
        Effort::Max => 8192,
    };
    budget.min(max_tokens)
}

/// Выполняет блокирующий запрос в отдельном потоке и следит за «Стоп»: пока модель читает длинный
/// запрос, сервер молчит минутами. `None` — остановлено. Брошенный поток закрывает соединение и
/// заканчивается сам, как только сервер что-нибудь ответит.
fn until_stopped<T: Send + 'static>(stop: &AtomicBool, job: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = channel();
    std::thread::spawn(move || tx.send(job()).map_err(drop));
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Timeout) if !stop.load(Ordering::Relaxed) => {}
            Err(_) => return None,
        }
    }
}

/// Сколько всего ждать занятый сервер (429 и 503 с `Retry-After`).
const BUSY_LIMIT: Duration = Duration::from_secs(120);

/// Пауза из заголовка `Retry-After`, если сервер просит повторить позже.
fn retry_after(status: u16, header: Option<&str>) -> Option<Duration> {
    if !matches!(status, 429 | 503) {
        return None;
    }
    let secs: u64 = header?.trim().parse().ok()?;
    Some(Duration::from_secs(secs.clamp(1, 30)))
}

/// Ждёт, поглядывая на «Стоп». `false` — остановлено.
fn pause(time: Duration, stop: &AtomicBool) -> bool {
    let until = Instant::now() + time;
    while Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Сообщение для LLM с поддержкой изображений (`image_data_uris`).
#[derive(Debug, Clone)]
pub struct RichMessage {
    pub role: &'static str,
    pub text: String,
    pub images: Vec<String>,
}

impl RichMessage {
    pub fn text(role: &'static str, content: impl Into<String>) -> Self {
        Self {
            role,
            text: content.into(),
            images: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StreamResult {
    pub content: String,
    pub reasoning: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cancelled: bool,
    /// Модель закончила сама, а не упёрлась в предел длины.
    pub finished: bool,
    /// Рассуждение пошло по кругу, ответ прерван.
    pub looped: bool,
}

/// Запрашивает список доступных моделей через `/v1/models`.
pub fn fetch_models(base_url: &str, api_key: Option<&str>, allow_remote: bool) -> Result<Vec<String>, String> {
    let url = sanitize_base(base_url, allow_remote)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(4)))
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let mut req = agent.get(format!("{url}/v1/models"));
    if let Some(k) = key_for(api_key, &url) {
        req = req.header("Authorization", &format!("Bearer {k}"));
    }
    let mut resp = req.call().map_err(|e| bflink_i18n::trs(format!("Не удалось получить список моделей: {e}")))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    if status != 200 {
        return Err(format!("HTTP {status}: {}", clip_chars(&text, 200)));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let out = v["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|item| item["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok(out)
}

/// Размер окна модели в токенах по данным сервера; `None` — сервер его не сообщает.
///
/// Ответ хранится минуту: сервер на том же адресе могли перезапустить с другим окном.
/// Запросы короткие, чтобы неотвечающий сервер не задерживал ход.
pub fn context_window(base_url: &str, api_key: Option<&str>, allow_remote: bool, model: &str) -> Option<usize> {
    type Known = HashMap<(String, String), (Instant, Option<usize>)>;
    static CACHE: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);
    let base = sanitize_base(base_url, allow_remote).ok()?;
    let key = (base.clone(), model.trim().to_string());
    let lock = || CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, size)) = lock().get(&key) {
        if at.elapsed() < Duration::from_secs(60) {
            return *size;
        }
    }
    let local = loopback_base(&base).is_some();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_millis(if local { 500 } else { 1500 })))
        .timeout_global(Some(Duration::from_millis(if local { 1000 } else { 2500 })))
        .build()
        .into();
    // ключ Strata, запущенной из Link, вызывающий не знает: без него сервер ответит 401
    let auth = key_for(api_key, &base);
    let get = |path: &str| -> Option<Value> {
        let mut req = agent.get(format!("{base}{path}"));
        if let Some(k) = &auth {
            req = req.header("Authorization", &format!("Bearer {k}"));
        }
        let text = req.call().ok()?.body_mut().read_to_string().ok()?;
        serde_json::from_str(&text).ok()
    };
    // `/props` есть только у llama.cpp: облачному серверу лишний запрос ни к чему
    let size = local
        .then(|| get("/props"))
        .flatten()
        .and_then(|v| window_from_props(&v))
        .or_else(|| window_from_models(&get("/v1/models")?, model.trim()));
    lock().insert(key, (Instant::now(), size));
    size
}

/// Окно меньше этого — не размер контекста, а ошибка или «не задано».
fn sane_window(v: &Value) -> Option<usize> {
    v.as_u64().map(|n| n as usize).filter(|n| (512..=20_000_000).contains(n))
}

/// `/props` llama.cpp: окно одного слота, а не всего сервера.
fn window_from_props(v: &Value) -> Option<usize> {
    sane_window(&v["default_generation_settings"]["n_ctx"]).or_else(|| sane_window(&v["n_ctx"]))
}

fn window_from_models(v: &Value, model: &str) -> Option<usize> {
    let list = v["data"].as_array()?;
    let named = |m: &&Value| {
        let is = |x: &Value| x.as_str().is_some_and(|s| s.eq_ignore_ascii_case(model));
        is(&m["id"]) || m["aliases"].as_array().is_some_and(|a| a.iter().any(is))
    };
    // без точного имени окно известно, только если модель одна
    let m = list.iter().find(named).or_else(|| list.first().filter(|_| list.len() == 1))?;
    // `n_ctx_train` здесь нет намеренно: это предел модели, а не запущенного сервера
    [
        &m["loaded_context_length"],
        &m["context_length"],
        &m["context_window"],
        &m["max_model_len"],
        &m["limit"]["context"],
        &m["meta"]["n_ctx"],
    ]
    .into_iter()
    .find_map(sane_window)
}

/// Проверяет базовый URL. Для локальных запросов строго требует loopback (`127.0.0.1` / `localhost` / `[::1]`).
pub fn sanitize_base(base_url: &str, allow_remote: bool) -> Result<String, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Some(local) = loopback_base(trimmed) {
        return Ok(local);
    }
    if !allow_remote {
        return Err(bflink_i18n::trs(format!(
            "В локальном режиме разрешены только адреса на этом ПК (127.0.0.1 / localhost), а не {trimmed}"
        )));
    }
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(bflink_i18n::tr("Адрес облачного провайдера должен начинаться с https:// или http://").into());
    }
    if trimmed.contains('@') {
        return Err(bflink_i18n::tr("Недопустимый URL (содержит '@')").into());
    }
    Ok(trimmed.to_string())
}

/// Потоковый запрос к OpenAI-совместимому `/v1/chat/completions` (SSE) с поддержкой vision data-URI.
/// `effort` получает только Strata: другие серверы полей о рассуждениях могут не знать.
pub fn stream_completion(
    base_url: &str,
    api_key: Option<&str>,
    allow_remote: bool,
    model: &str,
    messages: &[RichMessage],
    temperature: f32,
    max_tokens: u32,
    effort: Effort,
    stop: &AtomicBool,
    mut on_chunk: impl FnMut(bool /*is_reasoning*/, &str),
) -> Result<StreamResult, String> {
    let key = (base_url.trim().to_string(), model.trim().to_string());
    let mut ask = |tools: bool| {
        let mut once = |mut heat: f32| {
            for _ in 0..=BAD_CALLS {
                match stream_once(base_url, api_key, allow_remote, model, messages, heat, max_tokens, effort, stop, tools, &mut on_chunk) {
                    // при той же температуре модель повторила бы ту же ошибку
                    Err(e) if e.contains(BAD_CALL) => heat = heat.max(LOOP_HEAT),
                    done => return done,
                }
            }
            // пустой ответ цикл агента вернёт модели с просьбой прислать одно действие
            Ok(StreamResult::default())
        };
        let warm = LOOPING.lock().unwrap_or_else(|e| e.into_inner()).contains(&key);
        let first = once(if warm { temperature.max(LOOP_HEAT) } else { temperature })?;
        if !first.looped || warm || temperature >= LOOP_HEAT {
            return Ok(first);
        }
        LOOPING.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone());
        let mut next = once(LOOP_HEAT)?;
        next.prompt_tokens += first.prompt_tokens;
        next.completion_tokens += first.completion_tokens;
        Ok::<_, String>(next)
    };
    let known = OWN_CALLS.lock().unwrap_or_else(|e| e.into_inner()).contains(&key);
    let first = ask(known)?;
    let mute = first.finished && !first.cancelled && first.content.trim().is_empty() && !first.reasoning.trim().is_empty();
    if known || !mute {
        return Ok(first);
    }
    match ask(true) {
        Ok(mut r) => {
            if !r.content.trim().is_empty() {
                OWN_CALLS.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
            }
            r.prompt_tokens += first.prompt_tokens;
            r.completion_tokens += first.completion_tokens;
            Ok(r)
        }
        // сервер не знает `tools`: остаётся первый ответ, о пустоте модели скажет цикл агента
        Err(_) => Ok(first),
    }
}

/// Сервер и модель, которые вызывают инструменты только своим служебным каналом (GPT-OSS).
/// Действие текстом такая модель не пишет, а сервер без списка `tools` молча выбрасывает
/// её вызов: приходит рассуждение и пустой ответ.
static OWN_CALLS: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);

/// Сервер и модель, чьё рассуждение уже ходило по кругу. При низкой температуре GPT-OSS повторяет
/// одну и ту же мысль до предела ответа, поэтому дальше ей даётся температура не ниже `LOOP_HEAT`.
static LOOPING: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);
const LOOP_HEAT: f32 = 0.8;
/// Круг: среди последних `LOOP_PHRASES` фраз рассуждения не больше `LOOP_KINDS` разных.
const LOOP_PHRASES: usize = 40;
const LOOP_KINDS: usize = 5;

/// Так llama.cpp обрывает ответ, в котором модель неверно записала свой вызов. Это её случайная
/// ошибка, а не сбой сервера: вопрос задаётся снова.
const BAD_CALL: &str = "produced output that does not match";
const BAD_CALLS: usize = 1;

#[derive(Default)]
struct LoopWatch {
    phrase: String,
    last: VecDeque<String>,
}

impl LoopWatch {
    /// `true` — рассуждение ходит по кругу.
    fn add(&mut self, part: &str) -> bool {
        for c in part.chars() {
            if !matches!(c, '\n' | '.' | '?' | '!') {
                self.phrase.push(c);
                continue;
            }
            let phrase = std::mem::take(&mut self.phrase);
            if phrase.chars().any(char::is_alphabetic) {
                if self.last.len() == LOOP_PHRASES {
                    self.last.pop_front();
                }
                self.last.push_back(phrase.trim().to_string());
            }
        }
        self.last.len() == LOOP_PHRASES && self.last.iter().collect::<HashSet<_>>().len() <= LOOP_KINDS
    }
}

/// Один общий инструмент вместо всего каталога: действия и так описаны в системном сообщении.
fn action_tool() -> Value {
    json!([{ "type": "function", "function": {
        "name": "action",
        "description": "Runs one action. Put its name in \"action\" and its fields next to it, exactly as the system message describes.",
        "parameters": {
            "type": "object",
            "properties": { "action": { "type": "string" } },
            "required": ["action"],
            "additionalProperties": true
        }
    }}])
}

/// Прошлые действия такой модели показываются её же вызовами, а их вывод — ответом инструмента:
/// в обычной переписке она принимает вывод за новую просьбу и начинает задачу сначала.
fn own_calls(messages: &mut Value) {
    let Some(list) = messages.as_array_mut() else { return };
    for i in 1..list.len() {
        let (head, tail) = list.split_at_mut(i);
        let (said, answer) = (&mut head[i - 1], &mut tail[0]);
        if said["role"] != "assistant" || answer["role"] != "user" || !answer["content"].is_string() {
            continue;
        }
        let text = said["content"].as_str().unwrap_or("");
        let calls: Result<Vec<Value>, _> = serde_json::Deserializer::from_str(text).into_iter().collect();
        let Ok(mut calls) = calls else { continue };
        if calls.is_empty() || !calls.iter().all(Value::is_object) {
            continue;
        }
        let args = if calls.len() == 1 { calls.remove(0) } else { json!({ "actions": calls }) };
        let id = format!("call_{i}");
        *said = json!({ "role": "assistant", "content": "", "tool_calls": [
            { "id": id, "type": "function", "function": { "name": "action", "arguments": args.to_string() } }] });
        answer["role"] = json!("tool");
        answer["tool_call_id"] = json!(id);
    }
}

/// Вызов инструмента — тем же JSON, что модели пишут текстом: дальше разбор общий.
fn call_text(name: &str, args: &str) -> String {
    match serde_json::from_str::<Value>(args) {
        Ok(v) if v["action"].is_string() => v.to_string(),
        Ok(v) => json!({ "tool": name, "arguments": v }).to_string(),
        Err(_) => args.to_string(),
    }
}

/// Копит вызовы: имя приходит первым куском, аргументы — по частям.
fn add_calls(calls: &mut Vec<(String, String)>, part: &Value) {
    for c in part["tool_calls"].as_array().into_iter().flatten() {
        let i = c["index"].as_u64().map_or(calls.len(), |i| i as usize).min(calls.len());
        if i == calls.len() {
            calls.push(Default::default());
        }
        calls[i].0.push_str(c["function"]["name"].as_str().unwrap_or(""));
        calls[i].1.push_str(c["function"]["arguments"].as_str().unwrap_or(""));
    }
}

fn put_calls(calls: &[(String, String)], res: &mut StreamResult, on_chunk: &mut dyn FnMut(bool, &str)) {
    for (name, args) in calls {
        let text = format!("{}{}", if res.content.is_empty() { "" } else { "\n" }, call_text(name, args));
        res.content.push_str(&text);
        on_chunk(false, &text);
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_once(
    base_url: &str,
    api_key: Option<&str>,
    allow_remote: bool,
    model: &str,
    messages: &[RichMessage],
    temperature: f32,
    max_tokens: u32,
    effort: Effort,
    stop: &AtomicBool,
    tools: bool,
    on_chunk: &mut dyn FnMut(bool, &str),
) -> Result<StreamResult, String> {
    let base = sanitize_base(base_url, allow_remote)?;
    let msg_json: Vec<Value> = messages
        .iter()
        .map(|m| {
            if m.images.is_empty() {
                json!({ "role": m.role, "content": m.text })
            } else {
                let mut parts = vec![json!({ "type": "text", "text": m.text })];
                for uri in &m.images {
                    parts.push(json!({ "type": "image_url", "image_url": { "url": uri } }));
                }
                json!({ "role": m.role, "content": parts })
            }
        })
        .collect();
    let mut body = json!({
        "messages": msg_json,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "stream": true,
    });
    if tools {
        body["tools"] = action_tool();
        own_calls(&mut body["messages"]);
    }
    let key = key_for(api_key, &base);
    let mut model = model.trim().to_string();
    if model.is_empty() && strata::loopback_port(&base) == Some(strata::GATEWAY_PORT) {
        // шлюз приложения Strata без имени модели не отвечает
        let models = fetch_models(&base, key.as_deref(), false)?;
        model = models.into_iter().next().unwrap_or_default();
    }
    if !model.is_empty() {
        body["model"] = json!(model);
    }
    let is_strata = strata::is_strata(&bflink_core::paths::home_dir(), &base);
    if is_strata {
        let budget = reasoning_budget(effort, max_tokens);
        body["reasoning_effort"] = json!(effort);
        body["reasoning_budget_tokens"] = json!(budget);
        body["max_tokens"] = json!(max_tokens + budget);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_recv_response(Some(Duration::from_secs(300)))
        .build()
        .into();
    let body = body.to_string();
    let mut res = StreamResult::default();
    let mut calls: Vec<(String, String)> = Vec::new();
    let mut watch = LoopWatch::default();
    let started = Instant::now();
    let mut resp = loop {
        let mut req = agent
            .post(format!("{base}/v1/chat/completions"))
            .header("Content-Type", "application/json");
        if let Some(k) = &key {
            req = req.header("Authorization", &format!("Bearer {k}"));
        }
        let text = body.clone();
        let Some(sent) = until_stopped(stop, move || req.send(text)) else {
            res.cancelled = true;
            return Ok(res);
        };
        let mut resp = sent.map_err(|e| bflink_i18n::trs(format!("Нет связи с моделью {base}: {e}")))?;
        let status = resp.status().as_u16();
        if status == 200 {
            break resp;
        }
        let later = resp.headers().get("retry-after").and_then(|h| h.to_str().ok());
        if let Some(wait) = retry_after(status, later) {
            if started.elapsed() + wait <= BUSY_LIMIT {
                if !pause(wait, stop) {
                    res.cancelled = true;
                    return Ok(res);
                }
                continue;
            }
        }
        if status == 401 && is_strata {
            return Err(bflink_i18n::tr("Strata закрыта ключом: введите его на вкладке «Движки».").into());
        }
        let err_body = resp.body_mut().read_to_string().unwrap_or_default();
        return Err(format!("HTTP {status}: {}", clip_chars(&err_body, 300)));
    };
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("application/json") {
        let Some(txt) = until_stopped(stop, move || resp.body_mut().read_to_string().unwrap_or_default()) else {
            res.cancelled = true;
            return Ok(res);
        };
        let v: Value = serde_json::from_str(&txt).map_err(|e| bflink_i18n::trs(format!("Ответ не JSON: {e}")))?;
        let msg = &v["choices"][0]["message"];
        if let Some(r) = msg["reasoning_content"].as_str() {
            res.reasoning.push_str(r);
            on_chunk(true, r);
        }
        if let Some(c) = msg["content"].as_str() {
            res.content.push_str(c);
            on_chunk(false, c);
        }
        add_calls(&mut calls, msg);
        put_calls(&calls, &mut res, on_chunk);
        res.finished = v["choices"][0]["finish_reason"].as_str().is_some_and(|r| r != "length");
        res.prompt_tokens = v["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
        res.completion_tokens = v["usage"]["completion_tokens"].as_u64().unwrap_or(0);
        return Ok(res);
    }

    // строки читает отдельный поток: между ними модель может надолго замолчать
    let (tx, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(resp.into_body().into_reader()).lines() {
            let last = line.is_err();
            if tx.send(line).is_err() || last {
                break;
            }
        }
    });
    loop {
        if stop.load(Ordering::Relaxed) {
            res.cancelled = true;
            break;
        }
        let line = match lines.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => line.map_err(|e| bflink_i18n::trs(format!("Поток прерван: {e}")))?,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(err) = v.get("error") {
            return Err(err["message"].as_str().unwrap_or(bflink_i18n::tr("Ошибка модели")).into());
        }
        let delta = &v["choices"][0]["delta"];
        if let Some(r) = delta["reasoning_content"].as_str().filter(|s| !s.is_empty()) {
            res.reasoning.push_str(r);
            on_chunk(true, r);
            if watch.add(r) {
                // закрытое соединение останавливает и сам сервер
                res.looped = true;
                break;
            }
        }
        if let Some(c) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            res.content.push_str(c);
            on_chunk(false, c);
        }
        add_calls(&mut calls, delta);
        if let Some(r) = v["choices"][0]["finish_reason"].as_str() {
            res.finished = r != "length";
        }
        if let Some(pt) = v["usage"]["prompt_tokens"].as_u64() {
            res.prompt_tokens = pt;
        }
        if let Some(ct) = v["usage"]["completion_tokens"].as_u64() {
            res.completion_tokens = ct;
        }
        if let Some(pn) = v["timings"]["predicted_n"].as_u64() {
            res.completion_tokens = pn;
        }
        if let Some(pr) = v["timings"]["prompt_n"].as_u64() {
            res.prompt_tokens = pr;
        }
    }
    if !res.cancelled && !res.looped {
        put_calls(&calls, &mut res, on_chunk);
    }
    if res.prompt_tokens == 0 {
        res.prompt_tokens = messages.iter().map(|m| estimate_tokens(&m.text)).sum::<usize>().max(1) as u64;
    }
    if res.completion_tokens == 0 && !res.content.is_empty() {
        res.completion_tokens = (estimate_tokens(&res.content) + estimate_tokens(&res.reasoning)).max(1) as u64;
    }
    Ok(res)
}

/// Выполняет команду на удалённой машине по SSH (через системный OpenSSH `ssh.exe`).
pub fn ssh_exec(profile: &SshProfile, command: &str, timeout_secs: u64, stop: Option<&AtomicBool>) -> Result<String, String> {
    let mut args = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-p".into(),
        profile.port.to_string(),
    ];
    if !profile.key_path.trim().is_empty() {
        args.push("-i".into());
        args.push(profile.key_path.trim().to_string());
    }
    let target = if profile.user.trim().is_empty() {
        profile.host.trim().to_string()
    } else {
        format!("{}@{}", profile.user.trim(), profile.host.trim())
    };
    args.push(target);
    let full_cmd = if profile.remote_dir.trim().is_empty() {
        command.to_string()
    } else {
        format!("cd \"{}\" && {command}", profile.remote_dir.trim())
    };
    args.push(full_cmd);
    let out = run_cmd("ssh", &args, None, None, Duration::from_secs(timeout_secs.max(5)), stop)?;
    if out.cancelled {
        return Err(bflink_i18n::tr("SSH-команда остановлена").into());
    }
    if out.timed_out {
        return Err(bflink_i18n::trs(format!("SSH-команда не уложилась в {timeout_secs} с")));
    }
    Ok(format!("exit={}\n{}", out.code, out.combined()))
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn window_is_read_from_different_servers() {
        // llama.cpp: окно одного слота
        let props = json!({"default_generation_settings": {"n_ctx": 8192}, "total_slots": 4});
        assert_eq!(window_from_props(&props), Some(8192));
        assert_eq!(window_from_props(&json!({"default_generation_settings": {"n_ctx": 0}})), None);

        let list = json!({"data": [
            {"id": "a", "max_model_len": 32768},
            {"id": "b", "meta": {"n_ctx": 4096, "n_ctx_train": 131072}},
            {"id": "c", "meta": {"n_ctx_train": 131072}}]});
        assert_eq!(window_from_models(&list, "A"), Some(32768));
        assert_eq!(window_from_models(&list, "b"), Some(4096));
        assert_eq!(window_from_models(&list, "c"), None, "предел модели — не окно сервера");
        assert_eq!(window_from_models(&list, "другая"), None, "чужое окно не подставляется");
        let one = json!({"data": [{"id": "/models/x.gguf", "context_length": 16384}]});
        assert_eq!(window_from_models(&one, "x"), Some(16384));
    }

    #[test]
    fn silent_server_does_not_hold_the_turn() {
        // соединение принимается, ответа нет
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let started = Instant::now();
        assert_eq!(context_window(&url, None, false, "m"), None);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        let again = Instant::now();
        assert_eq!(context_window(&url, None, false, "m"), None);
        assert!(again.elapsed() < Duration::from_millis(300), "второй раз ответ берётся из памяти");
    }

    /// GPT-OSS без списка инструментов отвечает пустотой: второй запрос идёт с `tools`.
    #[test]
    fn model_with_its_own_call_channel_is_understood() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let (tx, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for s in server.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut len, mut line) = (0usize, String::new());
                while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let with_tools = serde_json::from_slice::<Value>(&body).unwrap()["tools"].is_array();
                tx.send(with_tools).unwrap();
                let mut parts = vec![json!({"choices": [{"delta": {"reasoning_content": "надо прочитать"}}]})];
                if with_tools {
                    for f in [json!({"name": "action", "arguments": "{\"action\":\"re"}), json!({"arguments": "ad\",\"path\":\"a.py\"}"})] {
                        parts.push(json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": f}]}}]}));
                    }
                }
                parts.push(json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}));
                let text: String = parts.iter().map(|p| format!("data: {p}\n\n")).collect();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{text}data: [DONE]\n\n");
            }
        });
        let ask = || {
            let stop = AtomicBool::new(false);
            stream_completion(&url, None, false, "m", &[], 0.0, 100, Effort::default(), &stop, |_, _| {}).unwrap().content
        };
        for _ in 0..2 {
            assert_eq!(serde_json::from_str::<Value>(&ask()).unwrap(), json!({"action": "read", "path": "a.py"}));
        }
        // первый ход: без списка и с ним; дальше — сразу с ним
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [false, true, true]);
        // история: действие — вызовом, вывод — ответом инструмента; обычные реплики не меняются
        let mut talk = json!([{"role": "user", "content": "почини"}, {"role": "assistant", "content": "{\"action\":\"list\"}"},
            {"role": "user", "content": "a.py"}, {"role": "assistant", "content": "Готово"}, {"role": "user", "content": "ещё"}]);
        own_calls(&mut talk);
        let roles: Vec<_> = talk.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "assistant", "user"]);
        assert_eq!(talk[1]["tool_calls"][0]["id"], talk[2]["tool_call_id"]);
        // вызов с именем действия вместо общего инструмента тоже понятен
        let v = crate::reply::parse(&call_text("read", "{\"path\":\"b\"}")).actions.remove(0);
        assert_eq!((v["action"].as_str(), v["path"].as_str()), (Some("read"), Some("b")));
    }

    /// Сервер модели: читает запрос целиком и отдаёт поток, который пишет `reply`.
    fn model_server(mut reply: impl FnMut(Value, &mut std::net::TcpStream) + Send + 'static) -> String {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in server.incoming() {
                let mut s = s.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut len, mut line) = (0usize, String::new());
                while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                reply(serde_json::from_slice(&body).unwrap(), &mut s);
            }
        });
        url
    }

    fn event(s: &mut std::net::TcpStream, v: Value) -> bool {
        use std::io::Write;
        write!(s, "data: {v}\n\n").is_ok()
    }

    #[test]
    fn circling_thoughts_are_cut_and_asked_again_warmer() {
        let (tx, seen) = channel();
        let url = model_server(move |body, s| {
            let heat = body["temperature"].as_f64().unwrap();
            tx.send((heat * 10.0).round()).unwrap();
            if heat < 0.5 {
                // без обрыва со стороны клиента сервер повторял бы это ещё долго
                let again = json!({"choices": [{"delta": {"reasoning_content": "Может, нет точки с запятой? Она есть.\n\nOk.\n"}}]});
                for _ in 0..100_000 {
                    if !event(s, again.clone()) {
                        break;
                    }
                }
            } else {
                event(s, json!({"choices": [{"delta": {"content": "Готово"}}]}));
            }
        });
        let stop = AtomicBool::new(false);
        for _ in 0..2 {
            let r = stream_completion(&url, None, false, "m", &[], 0.2, 100, Effort::default(), &stop, |_, _| {}).unwrap();
            assert_eq!((r.content.as_str(), r.looped), ("Готово", false));
        }
        // второй вопрос сразу задан с новой температурой
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [2.0, 8.0, 8.0]);
    }

    #[test]
    fn badly_written_call_is_asked_again() {
        for (bad, want) in [(1, "Готово"), (9, "")] {
            let (tx, seen) = channel();
            let mut asked = 0;
            let url = model_server(move |body, s| {
                asked += 1;
                tx.send((body["temperature"].as_f64().unwrap() * 10.0).round()).unwrap();
                event(s, if asked <= bad {
                    json!({"error": {"code": 500, "message": "The model produced output that does not match the expected peg-native format"}})
                } else {
                    json!({"choices": [{"delta": {"content": "Готово"}}]})
                });
            });
            let stop = AtomicBool::new(false);
            let r = stream_completion(&url, None, false, "m", &[], 0.2, 100, Effort::default(), &stop, |_, _| {}).unwrap();
            // пустой ответ не ошибка хода: цикл агента попросит модель повторить
            assert_eq!((r.content.as_str(), r.cancelled), (want, false));
            assert_eq!(seen.try_iter().collect::<Vec<_>>(), [2.0, 8.0]);
        }
    }

    #[test]
    fn long_varied_thoughts_are_not_a_loop() {
        let mut w = LoopWatch::default();
        let list: String = (0..300).map(|i| format!("Строка {i}: проверить. Ok.\n")).collect();
        assert!(!w.add(&list));
        // таблица чисел и пустые строки кода фразами не считаются
        assert!(!w.add(&"0.0.0.0\n};\n\n".repeat(200)));
        assert!(w.add(&"Ещё раз. Ok.\n".repeat(40)));
    }
}
