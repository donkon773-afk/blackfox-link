use std::path::PathBuf;
use std::time::Duration;

use bflink_core::TerminalConfig;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Health {
    Down,
    Loading,
    Ready,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineStatus {
    pub installed: bool,
    pub detail: String,
    pub health: Health,
    pub models: Vec<String>,
}

pub trait Engine: Send + Sync {
    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    /// Базовый адрес OpenAI-совместимого API.
    fn endpoint(&self) -> String;
    /// Может ли раскладывать одну модель по нескольким машинам.
    fn distributed(&self) -> bool {
        false
    }
    /// Только чтение: ничего не запускает и не останавливает.
    fn status(&self) -> EngineStatus;
}

/// Срок ответа на опрос. В тестах длиннее: поддельный сервер под нагрузкой отвечает не сразу.
const STATUS_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(10)
} else {
    Duration::from_millis(1500)
};

/// `GET` к локальному движку: код ответа и тело.
fn get(url: &str) -> Option<(u16, String)> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(STATUS_TIMEOUT))
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let mut resp = agent.get(url).call().ok()?;
    let status = resp.status().as_u16();
    Some((status, resp.body_mut().read_to_string().unwrap_or_default()))
}

/// Имена моделей из `{"<list>": [{"<key>": …}]}`.
fn names(body: &str, list: &str, key: &str) -> Vec<String> {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v[list].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| m[key].as_str().map(str::to_string))
        .collect()
}

fn down(installed: bool, detail: impl Into<String>) -> EngineStatus {
    EngineStatus {
        installed,
        detail: detail.into(),
        health: Health::Down,
        models: Vec::new(),
    }
}

/// Состояние OpenAI-совместимого сервера по `/v1/models`.
fn openai_status(base: &str, installed: bool, absent: &str) -> EngineStatus {
    match get(&format!("{base}/v1/models")) {
        Some((200, body)) => EngineStatus {
            installed: true,
            detail: bflink_i18n::tr("сервер отвечает").into(),
            health: Health::Ready,
            models: names(&body, "data", "id"),
        },
        Some((503, _)) => EngineStatus {
            installed: true,
            detail: bflink_i18n::tr("загружается").into(),
            health: Health::Loading,
            models: Vec::new(),
        },
        Some((code, _)) => down(installed, format!("HTTP {code}")),
        None if installed => down(true, bflink_i18n::tr("установлен, сервер не запущен")),
        None => down(false, absent),
    }
}

pub struct LlamaCpp {
    pub bin_dir: PathBuf,
    pub port: u16,
}

impl Engine for LlamaCpp {
    fn id(&self) -> &'static str {
        "llamacpp"
    }
    fn title(&self) -> &'static str {
        "llama.cpp"
    }
    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn distributed(&self) -> bool {
        true
    }
    fn status(&self) -> EngineStatus {
        let installed = self.bin_dir.join("llama-server.exe").is_file();
        openai_status(&self.endpoint(), installed, bflink_i18n::tr("llama-server.exe не найден"))
    }
}

pub struct Ollama {
    pub url: String,
    pub exe: Option<PathBuf>,
}

impl Engine for Ollama {
    fn id(&self) -> &'static str {
        "ollama"
    }
    fn title(&self) -> &'static str {
        "Ollama"
    }
    fn endpoint(&self) -> String {
        self.url.clone()
    }
    fn status(&self) -> EngineStatus {
        let installed = self.exe.as_ref().is_some_and(|p| p.is_file());
        match get(&format!("{}/api/tags", self.url)) {
            Some((200, body)) => EngineStatus {
                installed: true,
                detail: bflink_i18n::tr("сервер отвечает").into(),
                health: Health::Ready,
                models: names(&body, "models", "name"),
            },
            _ if installed => down(true, bflink_i18n::tr("установлен, сервер не запущен")),
            _ => down(false, bflink_i18n::tr("не найден")),
        }
    }
}

pub struct LmStudio {
    pub url: String,
    pub cli: Option<PathBuf>,
}

impl Engine for LmStudio {
    fn id(&self) -> &'static str {
        "lmstudio"
    }
    fn title(&self) -> &'static str {
        "LM Studio"
    }
    fn endpoint(&self) -> String {
        self.url.clone()
    }
    fn status(&self) -> EngineStatus {
        let installed = self.cli.as_ref().is_some_and(|p| p.is_file());
        openai_status(&self.url, installed, bflink_i18n::tr("не найден"))
    }
}

/// Любой другой сервер с OpenAI-совместимым API.
pub struct OpenAiCompatible {
    pub url: String,
}

impl Engine for OpenAiCompatible {
    fn id(&self) -> &'static str {
        "openai"
    }
    fn title(&self) -> &'static str {
        bflink_i18n::tr("Внешний OpenAI-совместимый")
    }
    fn endpoint(&self) -> String {
        self.url
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string()
    }
    fn status(&self) -> EngineStatus {
        openai_status(&self.endpoint(), false, bflink_i18n::tr("адрес не отвечает"))
    }
}

fn env_path(var: &str, rest: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(|v| PathBuf::from(v).join(rest))
}

/// Известные движки этого ПК; адреса внешних — из настроек (`external`).
pub fn detect_all(cfg: &TerminalConfig) -> Vec<Box<dyn Engine>> {
    let url = |u: &str| u.trim().trim_end_matches('/').to_string();
    let mut all: Vec<Box<dyn Engine>> = vec![
        Box::new(LlamaCpp {
            bin_dir: PathBuf::from(&cfg.pc.bin_dir),
            port: cfg.pc.server_port,
        }),
        Box::new(Ollama {
            url: url(&cfg.external.ollama_url),
            exe: env_path("LOCALAPPDATA", r"Programs\Ollama\ollama.exe"),
        }),
        Box::new(LmStudio {
            url: url(&cfg.external.lmstudio_url),
            cli: env_path("USERPROFILE", r".lmstudio\bin\lms.exe"),
        }),
    ];
    if !cfg.external.openai_url.trim().is_empty() {
        all.push(Box::new(OpenAiCompatible {
            url: url(&cfg.external.openai_url),
        }));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Поддельный сервер: на каждый запрос отдаёт один и тот же ответ.
    fn fake(status: &'static str, body: &'static str) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    #[test]
    fn reads_models_from_ollama_and_openai_servers() {
        let ollama = Ollama {
            url: fake("200 OK", r#"{"models":[{"name":"qwen3:8b"}]}"#),
            exe: None,
        };
        assert_eq!(ollama.status().models, ["qwen3:8b"]);
        let ext = OpenAiCompatible {
            url: fake("200 OK", r#"{"data":[{"id":"m1"},{"id":"m2"}]}"#) + "/v1/",
        };
        let st = ext.status();
        assert_eq!((st.health, st.models.len()), (Health::Ready, 2));
    }

    #[test]
    fn distinguishes_loading_and_absent() {
        let loading = LmStudio {
            url: fake("503 Service Unavailable", "{}"),
            cli: None,
        };
        assert_eq!(loading.status().health, Health::Loading);
        let gone = LlamaCpp {
            bin_dir: "нет такой папки".into(),
            port: 1,
        };
        let st = gone.status();
        assert!(!st.installed && st.health == Health::Down);
        assert!(gone.distributed() && !loading.distributed());
    }
}
