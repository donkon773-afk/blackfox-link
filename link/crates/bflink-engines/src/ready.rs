//! Готов ли запущенный нами сервер отвечать, а не только открыл порт.
//!
//! Некоторые движки открывают порт раньше, чем загрузят модель: RustingStrata при первом
//! запуске ещё минуты компилирует ядра CUDA, а `/v1/models` и `/health` уже отвечают.
//! Поэтому свой сервер считается готовым только после пробного запроса на один токен.
//! Проба делается один раз на запуск (на PID) и повторяется, пока не пройдёт.

use std::time::Duration;

use serde_json::{json, Value};

use crate::{EngineStatus, Health};

/// Сколько ждать ответа на пробу. Загружающийся сервер может держать соединение,
/// поэтому срок короткий: опрос повторит пробу через несколько секунд.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// Один токен по `/v1/chat/completions` без потока. `Ok` — сервер сгенерировал ответ.
pub fn probe(base: &str, timeout: Duration) -> Result<(), String> {
    let body = json!({
        "messages": [{ "role": "user", "content": "ping" }],
        "max_tokens": 1,
        "temperature": 0,
        "stream": false,
    });
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .into();
    let mut response = agent
        .post(format!("{base}/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| bflink_i18n::trs(format!("нет ответа: {e}")))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status != 200 {
        let why = v["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| text.chars().take(120).collect());
        return Err(format!("HTTP {status}: {why}"));
    }
    if let Some(e) = v.get("error") {
        return Err(e["message"].as_str().unwrap_or(bflink_i18n::tr("ошибка сервера")).into());
    }
    if v["choices"].as_array().is_some_and(|c| !c.is_empty()) {
        Ok(())
    } else {
        Err(bflink_i18n::tr("в ответе нет choices").into())
    }
}

/// Помнит, для какого запуска (PID) проба уже прошла.
#[derive(Debug, Default)]
pub struct ReadyGate {
    confirmed: Option<u32>,
}

impl ReadyGate {
    /// `ours` — PID сервера, запущенного этой программой (`None` — не наш или не запущен).
    /// Чужой сервер не трогаем: его готовность решает тот, кто его запускал.
    /// Если наш сервер открыл порт, но ещё не генерирует, `Ready` меняется на `Loading`.
    pub fn check(&mut self, ours: Option<u32>, status: &mut EngineStatus, base: &str) {
        self.check_with(ours, status, |_| probe(base, PROBE_TIMEOUT));
    }

    fn check_with(
        &mut self,
        ours: Option<u32>,
        status: &mut EngineStatus,
        probe: impl FnOnce(u32) -> Result<(), String>,
    ) {
        let Some(pid) = ours else {
            self.confirmed = None;
            return;
        };
        if self.confirmed.is_some_and(|p| p != pid) {
            self.confirmed = None;
        }
        if status.health != Health::Ready || self.confirmed == Some(pid) {
            return;
        }
        match probe(pid) {
            Ok(()) => self.confirmed = Some(pid),
            Err(e) => {
                status.health = Health::Loading;
                status.detail = bflink_i18n::trs(format!("порт открыт, модель ещё не отвечает ({e})"));
            }
        }
    }

    pub fn confirmed(&self) -> Option<u32> {
        self.confirmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Сервер, который на каждый запрос отдаёт один ответ и считает запросы.
    fn fake(status: &'static str, body: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                while !request.ends_with(b"}") {
                    match socket.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&chunk[..n]),
                    }
                }
                seen.fetch_add(1, Ordering::SeqCst);
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, count)
    }

    fn ready() -> EngineStatus {
        EngineStatus {
            installed: true,
            detail: "сервер отвечает".into(),
            health: Health::Ready,
            models: vec!["m".into()],
        }
    }

    const ANSWER: &str = r#"{"choices":[{"message":{"content":"p"}}]}"#;

    #[test]
    fn probe_accepts_an_answer_and_reports_loading() {
        let (ok, _) = fake("200 OK", ANSWER);
        assert!(probe(&ok, PROBE_TIMEOUT).is_ok());
        let (loading, _) = fake(
            "503 Service Unavailable",
            r#"{"error":{"message":"Loading model"}}"#,
        );
        assert!(probe(&loading, PROBE_TIMEOUT)
            .unwrap_err()
            .contains("Loading model"));
        let (empty, _) = fake("200 OK", "{}");
        assert!(probe(&empty, PROBE_TIMEOUT).is_err());
    }

    #[test]
    fn open_port_without_answers_is_loading() {
        let (base, _) = fake("503 Service Unavailable", "{}");
        let mut gate = ReadyGate::default();
        let mut status = ready();
        gate.check(Some(7), &mut status, &base);
        assert_eq!(status.health, Health::Loading);
        assert!(status.detail.contains("ещё не отвечает"));
        assert_eq!(gate.confirmed(), None);
    }

    #[test]
    fn probe_runs_once_per_launch() {
        let (base, count) = fake("200 OK", ANSWER);
        let mut gate = ReadyGate::default();
        for _ in 0..3 {
            let mut status = ready();
            gate.check(Some(7), &mut status, &base);
            assert_eq!(status.health, Health::Ready);
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // новый запуск — новая проба
        gate.check(Some(8), &mut ready(), &base);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn foreign_and_not_ready_servers_are_left_alone() {
        let mut gate = ReadyGate::default();
        let mut status = ready();
        gate.check_with(None, &mut status, |_| panic!("чужой сервер не пробуем"));
        assert_eq!(status.health, Health::Ready);
        let mut loading = EngineStatus {
            health: Health::Loading,
            ..ready()
        };
        gate.check_with(Some(1), &mut loading, |_| panic!("ещё грузится"));
        assert_eq!(loading.health, Health::Loading);
    }
}
