//! Провайдеры моделей (локальные, LAN-машины BlackFox Link, облачные/внешние OpenAI-API),
//! SSH-подключения, пресеты окружений (Presets/Environments) и потоковый вызов с поддержкой
//! мультимодальных вложений (изображения data-URI) и `tool_calls`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
    if let Some(k) = api_key.filter(|s| !s.is_empty()) {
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
pub fn stream_completion(
    base_url: &str,
    api_key: Option<&str>,
    allow_remote: bool,
    model: &str,
    messages: &[RichMessage],
    temperature: f32,
    max_tokens: u32,
    stop: &AtomicBool,
    mut on_chunk: impl FnMut(bool /*is_reasoning*/, &str),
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
    if !model.trim().is_empty() {
        body["model"] = json!(model.trim());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_recv_response(Some(Duration::from_secs(300)))
        .build()
        .into();
    let mut req = agent
        .post(format!("{base}/v1/chat/completions"))
        .header("Content-Type", "application/json");
    if let Some(k) = api_key.filter(|s| !s.trim().is_empty()) {
        req = req.header("Authorization", &format!("Bearer {}", k.trim()));
    }
    let mut resp = req
        .send(body.to_string())
        .map_err(|e| bflink_i18n::trs(format!("Нет связи с моделью {base}: {e}")))?;
    let status = resp.status().as_u16();
    if status != 200 {
        let err_body = resp.body_mut().read_to_string().unwrap_or_default();
        return Err(format!("HTTP {status}: {}", clip_chars(&err_body, 300)));
    }
    let mut res = StreamResult::default();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("application/json") {
        let txt = resp.body_mut().read_to_string().unwrap_or_default();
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
        res.prompt_tokens = v["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
        res.completion_tokens = v["usage"]["completion_tokens"].as_u64().unwrap_or(0);
        return Ok(res);
    }

    for line in BufReader::new(resp.body_mut().as_reader()).lines() {
        if stop.load(Ordering::Relaxed) {
            res.cancelled = true;
            break;
        }
        let line = line.map_err(|e| bflink_i18n::trs(format!("Поток прерван: {e}")))?;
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
        }
        if let Some(c) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            res.content.push_str(c);
            on_chunk(false, c);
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
    if res.prompt_tokens == 0 {
        let chars: usize = messages.iter().map(|m| m.text.chars().count()).sum();
        res.prompt_tokens = (chars / 4).max(1) as u64;
    }
    if res.completion_tokens == 0 && !res.content.is_empty() {
        res.completion_tokens = ((res.content.chars().count() + res.reasoning.chars().count()) / 4).max(1) as u64;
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
