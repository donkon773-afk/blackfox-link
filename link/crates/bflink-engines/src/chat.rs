//! Потоковый чат по OpenAI-протоколу (`/v1/chat/completions`, SSE).

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: &'static str,
    pub content: String,
}

#[derive(Debug, Clone, Copy)]
pub struct Sampling {
    pub temperature: f32,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Text(String),
    /// Рассуждения модели: показываются отдельно и в историю не идут.
    Reasoning(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Summary {
    pub tokens: u64,
    pub tokens_per_second: f64,
    pub first_token_secs: f64,
    pub cancelled: bool,
}

/// `base` — адрес сервера без пути, `key` — его ключ, если сервер закрыт. Отмена проверяется между кусками ответа;
/// закрытие соединения останавливает генерацию и на стороне llama-server.
pub fn stream(
    base: &str,
    key: Option<&str>,
    messages: &[Message],
    sampling: Sampling,
    cancel: &AtomicBool,
    mut on_piece: impl FnMut(Piece),
) -> Result<Summary, String> {
    let mut body = json!({
        "messages": messages
            .iter()
            .map(|m| json!({ "role": m.role, "content": m.content }))
            .collect::<Vec<_>>(),
        "stream": true,
        "temperature": sampling.temperature,
        "max_tokens": sampling.max_tokens,
    });
    if bflink_core::strata::seen(base) {
        // Strata считает рассуждения в тот же предел: без своей доли они съели бы весь ответ
        body["reasoning_budget_tokens"] = json!(sampling.max_tokens);
        body["max_tokens"] = json!(sampling.max_tokens * 2);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_recv_response(Some(Duration::from_secs(600)))
        .build()
        .into();
    let started = Instant::now();
    let mut request = agent
        .post(format!("{base}/v1/chat/completions"))
        .header("Content-Type", "application/json");
    if let Some(key) = key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request
        .send(body.to_string())
        .map_err(|e| bflink_i18n::trs(format!("нет связи с моделью: {e}")))?;
    let status = response.status().as_u16();
    if status != 200 {
        let text = response.body_mut().read_to_string().unwrap_or_default();
        return Err(bflink_i18n::trs(format!(
            "сервер ответил HTTP {status}: {}",
            error_text(&text)
        )));
    }
    let mut summary = Summary::default();
    let mut pieces = 0u64;
    for line in BufReader::new(response.body_mut().as_reader()).lines() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        let line = line.map_err(|e| bflink_i18n::trs(format!("ответ оборвался: {e}")))?;
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(e) = v.get("error") {
            return Err(e["message"].as_str().unwrap_or(bflink_i18n::tr("ошибка сервера")).into());
        }
        let delta = &v["choices"][0]["delta"];
        for (key, reasoning) in [("reasoning_content", true), ("content", false)] {
            if let Some(text) = delta[key].as_str().filter(|t| !t.is_empty()) {
                if pieces == 0 {
                    summary.first_token_secs = started.elapsed().as_secs_f64();
                }
                pieces += 1;
                on_piece(if reasoning {
                    Piece::Reasoning(text.into())
                } else {
                    Piece::Text(text.into())
                });
            }
        }
        // llama-server присылает точные числа в последнем куске
        if let Some(n) = v["timings"]["predicted_n"].as_u64() {
            summary.tokens = n;
            summary.tokens_per_second =
                v["timings"]["predicted_per_second"].as_f64().unwrap_or(0.0);
        }
    }
    if summary.tokens == 0 && pieces > 0 {
        let generating = started.elapsed().as_secs_f64() - summary.first_token_secs;
        summary.tokens = pieces;
        summary.tokens_per_second = pieces as f64 / generating.max(1e-3);
    }
    Ok(summary)
}

fn error_text(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| body.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Сервер на один запрос с готовым ответом.
    fn fake(status: &str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            // дочитываем тело запроса, иначе Windows оборвёт соединение
            while !request.ends_with(b"}") {
                let n = socket.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            socket.write_all(head.as_bytes()).unwrap();
            socket.write_all(body.as_bytes()).unwrap();
        });
        base
    }

    const SAMPLING: Sampling = Sampling {
        temperature: 0.0,
        max_tokens: 8,
    };

    fn ask(base: &str, cancel: bool) -> (Result<Summary, String>, Vec<Piece>) {
        let messages = [Message {
            role: "user",
            content: "привет".into(),
        }];
        let mut got = Vec::new();
        let result = stream(base, None, &messages, SAMPLING, &AtomicBool::new(cancel), |p| {
            got.push(p)
        });
        (result, got)
    }

    const ANSWER: &str = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"думаю\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"При\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"вет\"}}],",
        "\"timings\":{\"predicted_n\":3,\"predicted_per_second\":12.5}}\n\n",
        "data: [DONE]\n\n",
    );

    #[test]
    fn pieces_and_final_numbers_are_read() {
        let (result, got) = ask(&fake("200 OK", ANSWER), false);
        let summary = result.unwrap();
        assert_eq!((summary.tokens, summary.tokens_per_second), (3, 12.5));
        assert_eq!(
            got,
            [
                Piece::Reasoning("думаю".into()),
                Piece::Text("При".into()),
                Piece::Text("вет".into())
            ]
        );
    }

    #[test]
    fn cancel_and_server_errors_are_reported() {
        let (result, got) = ask(&fake("200 OK", ANSWER), true);
        assert!(result.unwrap().cancelled && got.is_empty());
        let body = "{\"error\":{\"message\":\"Loading model\"}}";
        let (result, _) = ask(&fake("503 Service Unavailable", body), false);
        assert!(result.unwrap_err().contains("Loading model"));
    }
}
