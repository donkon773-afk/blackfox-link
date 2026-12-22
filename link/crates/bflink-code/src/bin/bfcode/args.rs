//! Разбор командной строки запуска задачи.

use bflink_code::session::{Effort, OutputStyle, PermissionMode};
use bflink_i18n::{tr, trs};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Output {
    #[default]
    Text,
    Jsonl,
}

#[derive(Debug, Default)]
pub struct RunArgs {
    pub task: Option<String>,
    pub prompt_file: Option<String>,
    pub root: Option<String>,
    pub port: Option<u16>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub readonly: bool,
    pub verbose: bool,
    pub output: Output,
    pub resume: Option<String>,
    pub latest: bool,
    pub no_input: bool,
    pub agent: Option<String>,
    pub permission: Option<PermissionMode>,
    pub effort: Option<Effort>,
    pub style: Option<OutputStyle>,
    pub attachments: Vec<String>,
    /// Прежний набор ключей работает на прежнем движке: v2 выполняет хуки из папки проекта и
    /// поднимает MCP-серверы, а команда вида `bfcode "…" --root чужой-проект` этого не
    /// ждала. Любой новый ключ включает v2.
    pub v2: bool,
}

pub fn permission_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::AutoEdit => "auto-edit",
        PermissionMode::Plan => "plan",
        PermissionMode::Auto => "auto",
        PermissionMode::Bypass => "bypass",
    }
}

/// Значение ключа с именем в тексте ошибки.
pub fn value(args: &mut dyn Iterator<Item = String>, name: &str) -> Result<String, String> {
    args.next().ok_or_else(|| trs(format!("{name}: нужно значение")))
}

pub fn port(args: &mut dyn Iterator<Item = String>) -> Result<u16, String> {
    value(args, "--port")?
        .parse()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| tr("--port: нужен номер порта").to_string())
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<RunArgs, String> {
    let mut args = args.into_iter();
    let mut out = RunArgs::default();
    let old = |k: &str| matches!(k, "--root" | "--port" | "--model" | "--read-only" | "--verbose");
    while let Some(arg) = args.next() {
        if arg == "--" {
            // после `--` ключей нет: задача может начинаться с чего угодно
            let rest: Vec<String> = args.by_ref().collect();
            if out.task.is_some() {
                return Err(tr("задача уже указана; возьмите её в кавычки").into());
            }
            if !rest.is_empty() {
                out.task = Some(rest.join(" "));
            }
            break;
        }
        out.v2 |= arg.starts_with("--") && !old(&arg);
        match arg.as_str() {
            "--root" => out.root = Some(value(&mut args, "--root")?),
            "--port" => out.port = Some(port(&mut args)?),
            "--endpoint" => out.endpoint = Some(value(&mut args, "--endpoint")?),
            "--model" => out.model = Some(value(&mut args, "--model")?),
            "--read-only" => out.readonly = true,
            "--verbose" => out.verbose = true,
            "--v2" => {}
            "--no-input" => out.no_input = true,
            "--continue" => out.latest = true,
            "--resume" => out.resume = Some(value(&mut args, "--resume")?),
            "--prompt-file" => out.prompt_file = Some(value(&mut args, "--prompt-file")?),
            "--agent" => out.agent = Some(value(&mut args, "--agent")?),
            "--attach" => out.attachments.push(value(&mut args, "--attach")?),
            "--output" => {
                out.output = match value(&mut args, "--output")?.to_ascii_lowercase().as_str() {
                    "text" => Output::Text,
                    "jsonl" => Output::Jsonl,
                    other => return Err(trs(format!("неизвестный --output: {other}"))),
                }
            }
            "--permission" => {
                out.permission = Some(match value(&mut args, "--permission")?.to_ascii_lowercase().as_str() {
                    "ask" => PermissionMode::Ask,
                    "auto-edit" | "auto_edit" => PermissionMode::AutoEdit,
                    "plan" => PermissionMode::Plan,
                    "auto" => PermissionMode::Auto,
                    "bypass" => PermissionMode::Bypass,
                    other => return Err(trs(format!("неизвестный --permission: {other}"))),
                })
            }
            "--effort" => {
                out.effort = Some(match value(&mut args, "--effort")?.to_ascii_lowercase().as_str() {
                    "low" => Effort::Low,
                    "medium" => Effort::Medium,
                    "high" => Effort::High,
                    "max" => Effort::Max,
                    other => return Err(trs(format!("неизвестный --effort: {other}"))),
                })
            }
            "--style" => {
                out.style = Some(match value(&mut args, "--style")?.to_ascii_lowercase().as_str() {
                    "concise" => OutputStyle::Concise,
                    "standard" => OutputStyle::Standard,
                    "explanatory" => OutputStyle::Explanatory,
                    "formal" => OutputStyle::Formal,
                    "creative" => OutputStyle::Creative,
                    other => return Err(trs(format!("неизвестный --style: {other}"))),
                })
            }
            s if s.starts_with("--") => return Err(trs(format!("неизвестный ключ {s}"))),
            _ if out.task.is_some() => return Err(tr("задача уже указана; возьмите её в кавычки").into()),
            _ => out.task = Some(arg),
        }
    }
    if out.task.is_some() == out.prompt_file.is_some() {
        return Err(if out.task.is_some() {
            tr("укажите либо задачу, либо --prompt-file").into()
        } else {
            tr("не указана задача").into()
        });
    }
    if out.latest && out.resume.is_some() {
        return Err(tr("укажите либо --resume, либо --continue").into());
    }
    if out.port.is_some() && out.endpoint.is_some() {
        return Err(tr("укажите либо --port, либо --endpoint").into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(line: &[&str]) -> RunArgs {
        parse(line.iter().map(|s| s.to_string())).unwrap()
    }

    fn err(line: &[&str]) -> String {
        parse(line.iter().map(|s| s.to_string())).unwrap_err()
    }

    #[test]
    fn old_flags_stay_on_the_old_engine() {
        let a = ok(&["почини @a.py", "--root", "x", "--port", "8081", "--model", "m", "--read-only", "--verbose"]);
        assert!(!a.v2 && a.readonly && a.verbose);
        assert_eq!((a.port, a.root.as_deref()), (Some(8081), Some("x")));
        for new in [&["t", "--v2"][..], &["t", "--no-input"], &["t", "--output", "text"], &["t", "--permission", "ask"], &["t", "--continue"]] {
            assert!(ok(new).v2, "{new:?}");
        }
    }

    #[test]
    fn everything_after_double_dash_is_the_task() {
        let a = ok(&["--no-input", "--", "--read-only", "не", "ключ"]);
        assert_eq!(a.task.as_deref(), Some("--read-only не ключ"));
        assert!(!a.readonly);
        assert!(err(&["--no-input", "--"]).contains("не указана"));
        assert!(err(&["раз", "--", "два"]).contains("уже указана"));
    }

    #[test]
    fn contradictions_are_errors() {
        assert!(err(&["t", "--prompt-file", "p.md"]).contains("--prompt-file"));
        assert!(err(&["t", "--resume", "s-1", "--continue"]).contains("--resume"));
        assert!(err(&["t", "--port", "1", "--endpoint", "http://127.0.0.1:2"]).contains("--endpoint"));
        assert!(err(&["t", "--output", "xml"]).contains("xml"));
        assert!(err(&["t", "--port", "0"]).contains("--port"));
        assert!(err(&["t", "--resume"]).contains("--resume"));
    }
}
