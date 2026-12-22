//! Какие серверы моделей отвечают на этом ПК. Для `bfcode doctor` и выбора адреса в CLI:
//! в окне Link то же самое показывает фоновый опрос.

use std::time::Duration;

use bflink_core::strata::{self, Run, APP_PORTS, GATEWAY_PORT};
use bflink_core::{paths, TerminalConfig};
use serde_json::Value;

use crate::providers::local_key;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointState {
    Ready,
    /// Отвечает, но модель ещё не готова.
    Loading,
    /// Модель выгружена и загрузится с первым запросом.
    Unloaded,
    /// Закрыт ключом, которого у нас нет.
    KeyRequired,
    /// Strata запущена из Link, но порт закрыт: загружается или уже завершилась.
    Silent,
}

impl EndpointState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => bflink_i18n::tr("готова отвечать"),
            Self::Loading => bflink_i18n::tr("загружается"),
            Self::Unloaded => bflink_i18n::tr("модель выгружена, загрузится с первым запросом"),
            Self::KeyRequired => bflink_i18n::tr("нужен ключ"),
            Self::Silent => bflink_i18n::tr("пока не отвечает: загружается или уже завершилась"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpoint {
    /// Id движка: `strata`, `ollama`, `lmstudio` или `openai`, если программа неизвестна.
    pub engine: &'static str,
    pub title: &'static str,
    pub base_url: String,
    /// Первая модель; пусто — сервер её не назвал.
    pub model: String,
    pub state: EndpointState,
}

const TIMEOUT: Duration = Duration::from_millis(1500);

/// Серверы на обычных портах этого ПК. Первым идёт сервер, который запустил Link.
/// Занимает до двух секунд: порты опрашиваются одновременно.
pub fn find_local_endpoints() -> Vec<LocalEndpoint> {
    let cfg = TerminalConfig::load(&paths::terminal_path()).unwrap_or_default();
    let run = Run::load(&paths::home_dir()).map(|r| r.port);
    let mut ports: Vec<u16> = run.into_iter().collect();
    ports.extend([cfg.pc.server_port, 8080]);
    ports.extend(APP_PORTS);
    ports.extend([GATEWAY_PORT, 11434, 1234]);
    let mut found = check_ports(&ports);
    if let Some(port) = run {
        let base_url = format!("http://127.0.0.1:{port}");
        if !found.iter().any(|e| e.base_url == base_url) {
            found.insert(0, strata_at(base_url, String::new(), EndpointState::Silent));
        }
    }
    found
}

fn check_ports(ports: &[u16]) -> Vec<LocalEndpoint> {
    let mut seen = std::collections::BTreeSet::new();
    let ports = ports.iter().filter(|p| seen.insert(**p));
    std::thread::scope(|s| {
        let jobs: Vec<_> = ports.map(|&p| s.spawn(move || check_port(p))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok().flatten()).collect()
    })
}

fn strata_at(base_url: String, model: String, state: EndpointState) -> LocalEndpoint {
    LocalEndpoint {
        engine: strata::ENGINE,
        title: "Strata",
        base_url,
        model,
        state,
    }
}

/// Что отвечает на одном порту этого ПК; `None` — там тихо или это не сервер моделей.
pub fn check_port(port: u16) -> Option<LocalEndpoint> {
    let base_url = format!("http://127.0.0.1:{port}");
    let key = local_key(&base_url);
    let models = || strata::request(port, "GET", "/v1/models", key.as_deref(), TIMEOUT).ok();
    if let Some(info) = strata::probe(port, TIMEOUT) {
        let state = if info.key_required && !matches!(models(), Some((200, _))) {
            EndpointState::KeyRequired
        } else if info.loaded {
            EndpointState::Ready
        } else {
            EndpointState::Unloaded
        };
        return Some(strata_at(base_url, info.model, state));
    }
    let (code, body) = models()?;
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let state = match code {
        200 if v["data"].is_array() => EndpointState::Ready,
        401 | 403 => EndpointState::KeyRequired,
        503 => EndpointState::Loading,
        _ => return None,
    };
    let (engine, title) = match port {
        GATEWAY_PORT => (strata::ENGINE, "Strata"),
        11434 => ("ollama", "Ollama"),
        1234 => ("lmstudio", "LM Studio"),
        _ => ("openai", bflink_i18n::tr("Сервер моделей")),
    };
    Some(LocalEndpoint {
        engine,
        title,
        base_url,
        model: v["data"][0]["id"].as_str().unwrap_or("").to_string(),
        state,
    })
}
