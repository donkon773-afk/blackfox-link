//! Разбор ответа модели: действия JSON, обычный текст или испорченное действие.
//!
//! Маленькие модели пишут действие по-разному: с пояснением перед ним, несколько подряд,
//! в чужом формате вызова, с настоящим переводом строки внутри JSON-строки. Понятное
//! разбирается, а об испорченном модель получает точную ошибку вместо молчаливого конца хода.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

use crate::tools;
use crate::util::clip_chars;

/// Больше действий за один ответ не выполняется: дальше модель планирует вслепую.
const MAX_ACTIONS: usize = 8;

#[derive(Debug, Clone, Default)]
pub struct Reply {
    /// Ответ без рассуждений.
    pub text: String,
    pub actions: Vec<Value>,
    /// Что не так с испорченным действием — готовый текст для модели.
    pub broken: Option<String>,
}

/// Ответ без рассуждений модели.
pub fn strip_think(raw: &str) -> &str {
    raw.rsplit("</think>").next().unwrap_or(raw).trim()
}

pub fn parse(raw: &str) -> Reply {
    let text = strip_think(raw);
    let mut out = Reply { text: text.to_string(), ..Default::default() };
    if text.is_empty() {
        out.broken = Some("Your reply was empty. Send one JSON action or a plain text answer.".into());
        return out;
    }
    if text.starts_with("<think>") {
        out.broken = Some("Your reply was cut off while thinking, before any action. Think less and send one short JSON action.".into());
        return out;
    }
    // ответ целиком из JSON — точно действие; JSON внутри рассказа может быть просто примером
    let whole = text.trim_start_matches("```json").trim_start_matches("```").trim_start().starts_with(['{', '[']);
    let mut at = 0;
    while let Some(i) = text[at..].find('{').map(|i| at + i) {
        let rest = &text[i..];
        let Some(end) = object_end(rest) else {
            if meant_as_action(rest, whole) {
                out.broken = Some(explain(rest));
            }
            break;
        };
        let part = &rest[..end];
        at = i + end;
        match serde_json::from_str::<Value>(part).or_else(|_| serde_json::from_str(&escape_controls(part))) {
            Ok(v) => collect(v, whole, &mut out.actions),
            Err(_) if meant_as_action(part, whole) => {
                out.broken = Some(explain(part));
                break;
            }
            Err(_) => {}
        }
        if out.actions.len() > MAX_ACTIONS {
            out.actions.truncate(MAX_ACTIONS);
            out.broken = Some(format!("Only the first {MAX_ACTIONS} actions of a reply are used."));
            break;
        }
    }
    if out.actions.is_empty() && out.broken.is_none() && (text.contains("<function=") || text.contains("<tool_call>")) {
        out.broken = Some("This tool call format is not supported. Send a JSON object: {\"action\":\"read\",\"path\":\"…\"}.".into());
    }
    out
}

/// Приводит объект к виду BFCode и добавляет к действиям; `{"actions":[…]}` раскрывается.
fn collect(v: Value, whole: bool, out: &mut Vec<Value>) {
    if !v["action"].is_string() {
        if let Some(list) = ["actions", "tool_calls", "calls"].iter().find_map(|k| v[*k].as_array()) {
            for x in list {
                collect(x.clone(), whole, out);
            }
            return;
        }
    }
    // "name" и "type" рядом с аргументами встречаются и в обычных примерах JSON
    let explicit = ["action", "tool", "tool_name", "function"].iter().any(|k| !v[*k].is_null());
    let v = tools::normalize_request(v);
    let Some(action) = v["action"].as_str() else { return };
    if whole || explicit || tools::known_action(action) {
        out.push(v);
    }
}

/// Длина объекта `{…}` в начале текста; скобки внутри строк не считаются.
fn object_end(text: &str) -> Option<usize> {
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Настоящие переводы строк и табуляции внутри строк JSON — самая частая ошибка в `content`,
/// и исправляется она однозначно.
fn escape_controls(text: &str) -> String {
    let (mut quoted, mut escaped) = (false, false);
    let mut out = String::with_capacity(text.len() + 64);
    for c in text.chars() {
        match c {
            '\n' if quoted => out.push_str("\\n"),
            '\r' if quoted => out.push_str("\\r"),
            '\t' if quoted => out.push_str("\\t"),
            c => out.push(c),
        }
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ => {}
        }
    }
    out
}

/// Похоже ли на действие, а не на пример кода с фигурными скобками.
fn meant_as_action(part: &str, whole: bool) -> bool {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"["'“](action|tool|tool_name)["'”]\s*:\s*["'“]([\w./:-]*)"#).expect("шаблон верен")
    });
    KEY.captures(clip_chars(part, 400)).is_some_and(|c| {
        let name = c[2].trim().to_lowercase().replace('-', "_");
        whole || tools::known_action(tools::normalize_request(serde_json::json!({ "action": name }))["action"].as_str().unwrap_or(""))
    })
}

/// Точная ошибка разбора: что, где и как исправить.
fn explain(part: &str) -> String {
    let fixed = escape_controls(part);
    let Err(e) = serde_json::from_str::<Value>(&fixed) else {
        return String::new();
    };
    if e.is_eof() {
        return "Your action was cut off: the JSON object is not closed, so nothing was run. \
                Send a shorter action. For a long file, create the first part and add the rest with insert_lines."
            .into();
    }
    let line = fixed.lines().nth(e.line().saturating_sub(1)).unwrap_or("");
    let at = e.column().saturating_sub(1).min(line.len());
    let near: String = {
        let before: Vec<char> = line.char_indices().take_while(|(i, _)| *i < at).map(|(_, c)| c).collect();
        let after = line.char_indices().filter(|(i, _)| *i >= at).map(|(_, c)| c).take(30);
        before[before.len().saturating_sub(30)..].iter().copied().chain(after).collect()
    };
    format!(
        "Your action is not valid JSON, so nothing was run. {e}, near: {near}\n\
         Send the same action again as one valid JSON object. Inside strings write \\\" for a quote, \\n for a line break and \\\\ for a backslash."
    )
}

/// Ближайшие по написанию имена (не больше трёх), начиная с самого похожего.
pub fn closest<'a>(name: &str, known: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let name = name.to_lowercase();
    let limit = (name.chars().count() / 3).max(2);
    let mut hits: Vec<(usize, &str)> = known
        .filter_map(|k| {
            let low = k.to_lowercase();
            let contains = name.len() > 2 && low.len() > 2 && (low.contains(&name) || name.contains(&low));
            let d = if contains { 1 } else { distance(&name, &low) };
            (d <= limit).then_some((d, k))
        })
        .collect();
    hits.sort();
    hits.dedup();
    hits.into_iter().take(3).map(|(_, k)| k).collect()
}

/// Расстояние Левенштейна.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (diagonal + usize::from(ca != *cb)).min(row[j] + 1).min(row[j + 1] + 1);
            diagonal = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(raw: &str) -> Value {
        let r = parse(raw);
        assert_eq!((r.actions.len(), &r.broken), (1, &None), "{raw}");
        r.actions[0].clone()
    }

    #[test]
    fn dialects_of_local_models_become_actions() {
        let v = one(r#"{"tool":"read_file","arguments":{"file_path":"a.rs"}}"#);
        assert_eq!((v["action"].as_str(), v["path"].as_str()), (Some("read"), Some("a.rs")));
        let v = one("Сейчас посмотрю.\n```json\n{\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"cmd\\\":\\\"dir\\\"}\"}}\n```");
        assert_eq!((v["action"].as_str(), v["command"].as_str()), (Some("shell"), Some("dir")));
        let v = one(r#"<think>x</think>{"action":"Final-Answer","answer":"ok"}"#);
        assert_eq!((v["action"].as_str(), v["message"].as_str()), (Some("done"), Some("ok")));
        let v = one("<tool_call>\n{\"name\":\"grep\",\"arguments\":{\"pattern\":\"a{2}\"}}\n</tool_call>");
        assert_eq!((v["action"].as_str(), v["pattern"].as_str()), (Some("grep"), Some("a{2}")));
    }

    #[test]
    fn prose_with_braces_is_an_answer() {
        for text in [
            "Просто текст {без json}",
            "Пример настроек:\n```json\n{\"mcpServers\":{\"fs\":{\"command\":\"npx\",\"args\":[\"-y\"]}}}\n```",
            "Хук приходит так: {\"name\":\"build\",\"args\":[\"x\"]}.",
            "В редьюсере: dispatch({ action: 'add', item }) — и всё.",
            "fn main() { println!(\"{}\", 1); }",
        ] {
            let r = parse(text);
            assert!(r.actions.is_empty() && r.broken.is_none(), "{text}: {r:?}");
        }
    }

    #[test]
    fn several_actions_keep_their_order() {
        let r = parse("{\"action\":\"read\",\"path\":\"a\"}\n{\"action\":\"read\",\"path\":\"b\"}\nПотом: {\"action\":\"test\",\"runner\":\"cargo\"}");
        let names: Vec<_> = r.actions.iter().map(|a| a["path"].as_str().unwrap_or("-")).collect();
        assert_eq!(names, ["a", "b", "-"]);
        assert_eq!(parse(r#"[{"action":"now"},{"action":"list"}]"#).actions.len(), 2);
        assert_eq!(parse(r#"{"actions":[{"action":"now"},{"tool":"ls","args":{"path":"."}}]}"#).actions[1]["action"], "list");
        assert_eq!(parse(&"{\"action\":\"now\"}".repeat(20)).actions.len(), MAX_ACTIONS);
    }

    #[test]
    fn raw_line_breaks_in_strings_are_repaired() {
        let v = one("{\"action\":\"write\",\"path\":\"a.py\",\"content\":\"if x:\n\tprint(1)\r\n\"}");
        assert_eq!(v["content"], "if x:\n\tprint(1)\r\n");
    }

    #[test]
    fn broken_actions_get_a_precise_error() {
        let e = parse(r#"{"action":"edit","path":"a.rs","old":"let s = "x";","new":"y"}"#).broken.unwrap();
        assert!(e.contains("line 1 column") && e.contains("let s = "), "{e}");
        let e = parse(r#"{"action":"write","path":"a.rs","content":"fn main() {"#).broken.unwrap();
        assert!(e.contains("cut off"), "{e}");
        assert!(parse("Готово, правлю: {\"action\":\"edit\",\"path\":\"a.rs\" \"old\":\"x\"}").broken.is_some());
        assert!(parse("<think>долго думаю").broken.is_some() && parse("  ").broken.is_some());
        assert!(parse("<function=read><parameter=path>a</parameter></function>").broken.is_some());
        // целые действия перед испорченным не теряются
        let r = parse("{\"action\":\"read\",\"path\":\"a\"}\n{\"action\":\"edit\",\"path\":\"a\",}");
        assert_eq!((r.actions.len(), r.broken.is_some()), (1, true));
    }

    #[test]
    fn typos_find_the_nearest_name() {
        let known = ["read", "replace_lines", "insert_lines", "shell", "arma3/read_rpt"];
        assert_eq!(closest("replace_line", known.into_iter())[0], "replace_lines");
        assert_eq!(closest("read_rpt", known.into_iter())[0], "arma3/read_rpt");
        assert_eq!(closest("reed", known.into_iter()), ["read"]);
        assert!(closest("deploy_rocket", known.into_iter()).is_empty());
    }
}
