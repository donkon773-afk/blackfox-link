//! События хода одной строкой JSON каждое (`--output jsonl`).
//!
//! `session`, `text`, `thinking`, `tool`, `tool_result`, `file_change`, `denied`, `usage`,
//! `context`, `error`, `final`. Служебный JSON, которым модель вызывает инструменты, в `text`
//! не попадает: читатель склеивает `text` в ответ человеку.

use std::collections::HashMap;

use bflink_code::agent::AgentEvent;
use bflink_code::util::clip_chars;
use serde_json::{json, Value};

/// Рассуждения отдаём абзацами не короче этого: по событию на токен читателю не нужно.
const THINKING_BLOCK: usize = 400;

/// С какого места текст может оказаться вызовом инструмента (и его рано показывать).
fn hold_from(s: &str) -> usize {
    // `{` начинает вызов, только если дальше имя поля; пока дальше пусто — неизвестно
    let call = |rest: &str| matches!(rest.trim_start().as_bytes().first(), None | Some(b'"'));
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'`' => {
                let run = b[i..].iter().take_while(|c| **c == b'`').count();
                if run < 3 {
                    if i + run == b.len() {
                        return i; // может дорасти до ```
                    }
                    i += run;
                    continue;
                }
                let rest = &s[i + run..];
                let Some(nl) = rest.find('\n') else { return i };
                let info = rest[..nl].trim();
                if info.is_empty() || info.eq_ignore_ascii_case("json") {
                    let body = rest[nl..].trim_start();
                    if body.is_empty() || body.strip_prefix('{').is_some_and(call) {
                        return i;
                    }
                }
                i += run + nl;
            }
            b'{' if call(&s[i + 1..]) => return i,
            _ => i += 1,
        }
    }
    b.len()
}

/// Текст одного ответа модели: что в нём уже показано человеку.
#[derive(Default)]
struct Reply {
    raw: String,
    /// Начало видимого текста: после `<think>…</think>` и пробелов.
    from: usize,
    /// Показано до этого места.
    at: usize,
    past_think: bool,
    /// Модель договорила; следующий кусок — уже новый ответ.
    closed: bool,
}

impl Reply {
    fn push(&mut self, chunk: &str) -> (Option<String>, String) {
        self.raw.push_str(chunk);
        let mut thinking = None;
        if !self.past_think {
            let t = self.raw.trim_start();
            if "<think>".starts_with(t) {
                return (None, String::new());
            }
            if let Some(body) = t.strip_prefix("<think>") {
                let Some(end) = body.find("</think>") else { return (None, String::new()) };
                thinking = Some(body[..end].trim().to_string()).filter(|t| !t.is_empty());
                self.from = self.raw.len() - body.len() + end + "</think>".len();
                self.at = self.from;
            }
            self.past_think = true;
        }
        if self.at == self.from {
            let rest = &self.raw[self.from..];
            self.from += rest.len() - rest.trim_start().len();
            self.at = self.from;
        }
        let end = self.at + hold_from(&self.raw[self.at..]);
        let text = self.raw[self.at..end].to_string();
        self.at = end;
        (thinking, text)
    }

    fn shown(&self) -> &str {
        &self.raw[self.from..self.at]
    }

    /// Чего не хватает показанному до итога хода.
    fn rest_of(&self, answer: &str) -> String {
        let shown = self.shown();
        if let Some(rest) = answer.strip_prefix(shown) {
            rest.to_string()
        } else if shown.starts_with(answer) {
            String::new()
        } else {
            format!("\n\n{answer}")
        }
    }
}

#[derive(Default)]
pub struct Events {
    reply: Reply,
    thinking: String,
    tools: HashMap<u32, String>,
    prompt_tokens: u64,
    completion_tokens: u64,
    tool_calls: u64,
}

impl Events {
    fn flush_thinking(&mut self, put: &mut dyn FnMut(Value)) {
        let t = std::mem::take(&mut self.thinking);
        if !t.trim().is_empty() {
            put(json!({"type": "thinking", "text": t.trim()}));
        }
    }

    fn text(t: &str, put: &mut dyn FnMut(Value)) {
        if !t.is_empty() {
            put(json!({"type": "text", "delta": t}));
        }
    }

    /// Начинается следующий ответ модели: недосказанное служебное отбрасывается, показанный
    /// текст отделяется абзацем.
    fn next_reply(&mut self, put: &mut dyn FnMut(Value)) -> Reply {
        let done = std::mem::take(&mut self.reply);
        if !done.shown().is_empty() {
            Self::text("\n\n", put);
        }
        done
    }

    pub fn usage(&self) -> Value {
        json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "tool_calls": self.tool_calls,
        })
    }

    pub fn push(&mut self, ev: &AgentEvent, put: &mut dyn FnMut(Value)) {
        match ev {
            AgentEvent::StreamReasoning(t) => {
                self.thinking.push_str(t);
                if let Some(end) = self.thinking.rfind("\n\n").filter(|i| *i >= THINKING_BLOCK) {
                    let tail = self.thinking.split_off(end);
                    self.flush_thinking(put);
                    self.thinking = tail;
                }
            }
            AgentEvent::StreamText(t) => {
                self.flush_thinking(put);
                if self.reply.closed {
                    self.next_reply(put);
                }
                let (thinking, text) = self.reply.push(t);
                if let Some(t) = thinking {
                    put(json!({"type": "thinking", "text": t}));
                }
                Self::text(&text, put);
            }
            AgentEvent::Usage { prompt_tokens, completion_tokens, tool_calls } => {
                self.flush_thinking(put);
                self.prompt_tokens += prompt_tokens;
                self.completion_tokens += completion_tokens;
                self.tool_calls += tool_calls;
                if prompt_tokens + completion_tokens > 0 {
                    self.reply.closed = true;
                    put(json!({"type": "usage", "usage": self.usage()}));
                }
            }
            AgentEvent::ToolStart { id, action, summary } => {
                let reply = self.next_reply(put);
                // у части действий (`mcp_call`, `grep`) краткой подписи нет — показываем сам вызов
                let input = if summary.is_empty() {
                    clip_chars(reply.raw[reply.at..].trim(), 600)
                } else {
                    summary
                };
                put(json!({"type": "tool", "id": id, "name": action, "input": input}));
                self.tools.insert(*id, action.clone());
            }
            AgentEvent::ToolEnd { id, ok, millis, preview } => {
                let name = self.tools.remove(id).unwrap_or_default();
                put(json!({"type": "tool_result", "id": id, "name": name, "ok": ok, "ms": millis, "text": preview}));
            }
            AgentEvent::FileChanged(f) => put(json!({"type": "file_change", "path": f.path, "action": f.action})),
            AgentEvent::Context { used, limit } => put(json!({"type": "context", "used": used, "limit": limit})),
            _ => {}
        }
    }

    /// Итог хода: недосказанный текст, затем `final` с ответом целиком.
    pub fn finish(&mut self, answer: &str, put: &mut dyn FnMut(Value)) {
        self.flush_thinking(put);
        Self::text(&self.reply.rest_of(answer), put);
        put(json!({"type": "final", "text": answer}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ответы модели по кусочкам; `Some` — после ответа вызван инструмент.
    fn play(replies: &[(&str, Option<&str>)], answer: &str, step: usize) -> Vec<Value> {
        let mut out = Vec::new();
        let mut ev = Events::default();
        let mut put = |v| out.push(v);
        for (i, (raw, tool)) in replies.iter().enumerate() {
            for part in raw.chars().collect::<Vec<_>>().chunks(step) {
                ev.push(&AgentEvent::StreamText(part.iter().collect()), &mut put);
            }
            ev.push(&AgentEvent::Usage { prompt_tokens: 5, completion_tokens: 1, tool_calls: 0 }, &mut put);
            if let Some(t) = tool {
                ev.push(&AgentEvent::Usage { prompt_tokens: 0, completion_tokens: 0, tool_calls: 1 }, &mut put);
                ev.push(&AgentEvent::ToolStart { id: i as u32, action: t.to_string(), summary: String::new() }, &mut put);
                ev.push(&AgentEvent::ToolEnd { id: i as u32, ok: true, millis: 1, preview: "ok".into() }, &mut put);
            }
        }
        ev.finish(answer, &mut put);
        out
    }

    fn joined(events: &[Value], kind: &str, field: &str) -> String {
        events.iter().filter(|e| e["type"] == kind).filter_map(|e| e[field].as_str()).collect()
    }

    #[test]
    fn tool_calls_never_show_up_as_text() {
        let call = r#"{"action": "read", "path": "a"}"#;
        let fenced = format!("Сейчас посмотрю.\n```json\n{call}\n```");
        for step in [1, 3, 1000] {
            let out = play(&[(call, Some("read")), (&fenced, Some("read")), (r#"{"action":"done","message":"Готово"}"#, None)], "Готово", step);
            assert_eq!(joined(&out, "text", "delta").replace('\n', ""), "Сейчас посмотрю.Готово", "шаг {step}");
            assert_eq!(joined(&out, "final", "text"), "Готово");
            let tool = out.iter().find(|e| e["type"] == "tool").unwrap();
            assert!(tool["input"].as_str().unwrap().contains("\"path\""));
            let usage = out.iter().rfind(|e| e["type"] == "usage").unwrap();
            assert_eq!(usage["usage"], json!({"prompt_tokens": 15, "completion_tokens": 3, "tool_calls": 2}));
        }
    }

    #[test]
    fn prose_with_code_is_shown_whole_and_once() {
        let answer = "Вот `код`:\n```rust\nfn main() { let a = [1]; }\n```\nи JSON: {\"a\": 1}. Всё.";
        for step in [1, 4, 1000] {
            let out = play(&[(answer, None)], answer, step);
            assert_eq!(joined(&out, "text", "delta"), answer, "шаг {step}");
        }
        // код показан сразу, а не в конце: он не похож на вызов инструмента
        let out = play(&[(answer, None)], answer, 1);
        let first_usage = out.iter().position(|e| e["type"] == "usage").unwrap();
        assert!(joined(&out[..first_usage], "text", "delta").contains("fn main() { let a"));
    }

    #[test]
    fn inline_thinking_is_separated() {
        let out = play(&[("<think>так {\"x\"}</think>\n\nОтвет", None)], "Ответ", 2);
        assert_eq!(joined(&out, "thinking", "text"), "так {\"x\"}");
        assert_eq!(joined(&out, "text", "delta"), "Ответ");
    }

    #[test]
    fn reasoning_comes_in_blocks() {
        let mut out = Vec::new();
        let mut ev = Events::default();
        for _ in 0..500 {
            ev.push(&AgentEvent::StreamReasoning("мысль ".into()), &mut |v| out.push(v));
        }
        assert!(out.is_empty());
        ev.push(&AgentEvent::StreamReasoning("\n\nдальше".into()), &mut |v| out.push(v));
        ev.push(&AgentEvent::StreamText("Ответ".into()), &mut |v| out.push(v));
        let kinds: Vec<&str> = out.iter().filter_map(|e| e["type"].as_str()).collect();
        assert_eq!(kinds, ["thinking", "thinking", "text"]);
    }
}
