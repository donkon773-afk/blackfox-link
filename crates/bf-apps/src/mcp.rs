//! Команды, которыми MCP-серверы программ BlackFox подключаются к BF-Code.
//!
//! Токенов здесь нет: у Multi-Harness он берётся из переменной окружения в момент запуска.

use bflink_i18n::tr;

use crate::manifest::{Manifest, McpInfo};

/// Переменная с токеном хаба Multi-Harness.
pub const HARNESS_TOKEN: &str = "BLACKFOX_HARNESS_TOKEN";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub name: String,
    /// Команда для PowerShell.
    pub command: String,
    /// Что сделать до неё; пусто — ничего.
    pub note: String,
}

/// Строка для PowerShell: в одинарных кавычках `${env:…}` остаётся текстом, и значение
/// переменной не попадает в файл настроек BF-Code.
fn quoted(s: &str) -> String {
    let plain = !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || ":/\\.,_-=".contains(c));
    if plain { s.into() } else { format!("'{}'", s.replace('\'', "''")) }
}

fn register(info: &McpInfo) -> Registration {
    let mut parts: Vec<String> = ["bfcode", "mcp", "add", &info.name].map(String::from).into();
    let mut note = String::new();
    match info.name.as_str() {
        // выполняют код в игре и применяют правки: спрашивать в любом режиме
        "arma3" => parts.extend(["--timeout", "180", "--confirm", "bridge_exec,apply_approved"].map(String::from)),
        "blackfox-harness" => {
            parts.push("--header".into());
            parts.push(quoted(&format!("X-Harness-Token=${{env:{HARNESS_TOKEN}}}")));
            note = tr("В папке Multi-Harness выполните python hub\\harness_hub.py --print-pair и положите \
                       значение mcp_token в переменную окружения BLACKFOX_HARNESS_TOKEN: в настройках BF-Code \
                       останется только её имя. Значение token не подходит: это ключ владельца, с ним агент \
                       сам одобрил бы свои просьбы.")
            .into();
        }
        "onepc" => note = tr("Сначала включите доступ для ИИ-программ в настройках OnePC Plus.").into(),
        _ => {}
    }
    if info.url.is_empty() {
        parts.push("--".into());
        parts.push(quoted(&info.command));
        parts.extend(info.args.iter().map(|a| quoted(a)));
    } else {
        parts.push("--url".into());
        parts.push(quoted(&info.url));
    }
    Registration { name: info.name.clone(), command: parts.join(" "), note }
}

/// По одной команде на каждую программу, у которой есть MCP-сервер.
pub fn registrations(apps: &[Manifest]) -> Vec<Registration> {
    apps.iter().filter_map(|m| m.mcp.as_ref()).map(register).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_keep_the_token_out_and_paths_whole() {
        let http = McpInfo {
            name: "blackfox-harness".into(),
            url: "http://127.0.0.1:5833/mcp/bfcode".into(),
            ..McpInfo::default()
        };
        assert_eq!(
            register(&http).command,
            "bfcode mcp add blackfox-harness --header 'X-Harness-Token=${env:BLACKFOX_HARNESS_TOKEN}' \
             --url http://127.0.0.1:5833/mcp/bfcode"
        );
        let note = register(&http).note;
        assert!(note.contains("mcp_token") && note.contains(HARNESS_TOKEN), "{note}");
        let arma = McpInfo {
            name: "arma3".into(),
            command: "python".into(),
            args: vec![r"D:\Игры и моды\it's\run_server.py".into()],
            ..McpInfo::default()
        };
        assert_eq!(
            register(&arma).command,
            r"bfcode mcp add arma3 --timeout 180 --confirm bridge_exec,apply_approved -- python 'D:\Игры и моды\it''s\run_server.py'"
        );
    }
}
