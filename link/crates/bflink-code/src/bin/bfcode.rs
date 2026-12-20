//! `bfcode` — BFCode в терминале (общий агент с вкладкой «BFCode» в `bflink.exe`).
//!
//! ```text
//! bfcode "Прочитай @README.md и объясни запуск" [--root ПАПКА] [--port 8080] [--model ИМЯ] [--read-only]
//! bfcode "Разбери отчёт" --v2 --attach report.docx --permission auto-edit --effort high --style explanatory
//! ```
//! Порт по умолчанию — порт сервера модели из настроек BlackFox Link (`terminal.json`).

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use bflink_code::agent::{run_agent_turn, AgentEvent, AgentTurnInput};
use bflink_code::attachments::ingest_attachment;
use bflink_code::automation::CodeSettings;
use bflink_code::session::{Effort, OutputStyle, PermissionMode, Session};
use bflink_code::{local_reply, run, Hooks, Project};

const USAGE: &str = "BFCode — универсальный помощник BlackFox Link\n\n\
    bfcode ЗАДАЧА [--root ПАПКА] [--port ПОРТ] [--model ИМЯ] [--read-only] [--verbose]\n\
                  [--v2] [--attach ФАЙЛ]... [--permission ask|auto-edit|plan|auto|bypass]\n\
                  [--effort low|medium|high|max] [--style concise|standard|explanatory|formal|creative]\n\n\
    ЗАДАЧА       что сделать; @путь подставит файл проекта в задачу\n\
    --root       папка проекта (по умолчанию текущая)\n\
    --port       порт локальной модели на 127.0.0.1 (по умолчанию из terminal.json)\n\
    --model      имя модели для сервера, где их несколько\n\
    --read-only  только смотреть: без правок и запуска тестов (режим v1)\n\
    --v2         движок v2: документы, таблицы, архивы, фото, git, браузер, MCP, Insight\n\
    --attach     прикрепить файл (можно указать несколько раз, работает с --v2)\n\
    --permission режим разрешений для --v2 (по умолчанию ask)\n\
    --effort     глубина рассуждений (по умолчанию medium)\n\
    --style      стиль вывода (по умолчанию explanatory)\n\
    --verbose    показывать сырые ответы модели";

struct Args {
    task: String,
    root: String,
    port: u16,
    model: String,
    readonly: bool,
    verbose: bool,
    v2: bool,
    attachments: Vec<String>,
    permission: PermissionMode,
    effort: Effort,
    style: OutputStyle,
}

fn parse() -> Result<Args, String> {
    let mut args = std::env::args().skip(1);
    let mut task = None;
    let mut root = ".".to_string();
    let mut port = None;
    let mut model = String::new();
    let mut readonly = false;
    let mut verbose = false;
    let mut v2 = false;
    let mut attachments = Vec::new();
    let mut permission = PermissionMode::Ask;
    let mut effort = Effort::Medium;
    let mut style = OutputStyle::Explanatory;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(bflink_i18n::trs(format!("{name}: нужно значение")));
        match arg.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--root" => root = value("--root")?,
            "--port" => {
                port = Some(
                    value("--port")?
                        .parse()
                        .map_err(|_| bflink_i18n::tr("--port: нужен номер порта").to_string())?,
                )
            }
            "--model" => model = value("--model")?,
            "--read-only" => readonly = true,
            "--verbose" => verbose = true,
            "--v2" => v2 = true,
            "--attach" => {
                v2 = true;
                attachments.push(value("--attach")?);
            }
            "--permission" => {
                v2 = true;
                permission = match value("--permission")?.to_ascii_lowercase().as_str() {
                    "ask" => PermissionMode::Ask,
                    "auto-edit" | "auto_edit" => PermissionMode::AutoEdit,
                    "plan" => PermissionMode::Plan,
                    "auto" => PermissionMode::Auto,
                    "bypass" => PermissionMode::Bypass,
                    other => return Err(bflink_i18n::trs(format!("неизвестный --permission: {other}"))),
                };
            }
            "--effort" => {
                v2 = true;
                effort = match value("--effort")?.to_ascii_lowercase().as_str() {
                    "low" => Effort::Low,
                    "medium" => Effort::Medium,
                    "high" => Effort::High,
                    "max" => Effort::Max,
                    other => return Err(bflink_i18n::trs(format!("неизвестный --effort: {other}"))),
                };
            }
            "--style" => {
                v2 = true;
                style = match value("--style")?.to_ascii_lowercase().as_str() {
                    "concise" => OutputStyle::Concise,
                    "standard" => OutputStyle::Standard,
                    "explanatory" => OutputStyle::Explanatory,
                    "formal" => OutputStyle::Formal,
                    "creative" => OutputStyle::Creative,
                    other => return Err(bflink_i18n::trs(format!("неизвестный --style: {other}"))),
                };
            }
            s if s.starts_with("--") => return Err(bflink_i18n::trs(format!("неизвестный ключ {s}"))),
            _ if task.is_some() => return Err(bflink_i18n::tr("задача уже указана; возьмите её в кавычки").into()),
            _ => task = Some(arg),
        }
    }
    let port = port.unwrap_or_else(|| {
        bflink_core::TerminalConfig::load(&bflink_core::paths::terminal_path())
            .map(|c| c.pc.server_port)
            .unwrap_or(8080)
    });
    Ok(Args {
        task: task.ok_or(bflink_i18n::tr("не указана задача"))?,
        root,
        port,
        model,
        readonly,
        verbose,
        v2,
        attachments,
        permission,
        effort,
        style,
    })
}

fn confirm_cli(title: &str, detail: &str) -> bool {
    println!("{detail}");
    print!("{title} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    let answer = answer.trim().trim_start_matches('\u{feff}').to_lowercase();
    matches!(answer.as_str(), "y" | "yes" | "д" | "да")
}

fn main() -> ExitCode {
    let args = match parse() {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("BFCode: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let base = format!("http://127.0.0.1:{}", args.port);
    if args.v2 {
        let root = PathBuf::from(&args.root);
        let mut session = Session::new("CLI", Some(root.clone()));
        session.permission_mode = if args.readonly {
            PermissionMode::Plan
        } else {
            args.permission
        };
        session.effort = args.effort;
        session.output_style = args.style;
        session.model = args.model.clone();
        session.endpoint = base.clone();
        let mut atts = Vec::new();
        for p in &args.attachments {
            match ingest_attachment(&PathBuf::from(p), &session.working_dir()) {
                Ok(a) => atts.push(a),
                Err(e) => {
                    eprintln!("BFCode: {p}: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        let input = AgentTurnInput {
            user_text: args.task,
            attachments: atts,
            terminal_tail: String::new(),
            live_sessions: Vec::new(),
            base_url: base,
            api_key: None,
            allow_remote: false,
            model: args.model,
            ssh_profile: None,
            settings: CodeSettings::load(),
            allow_workflow: false,
            plan_approved: false,
            active_skill: None,
        };
        let stop = AtomicBool::new(false);
        let mut emit = |ev: AgentEvent| match ev {
            AgentEvent::Step(s) => eprintln!("› {s}"),
            AgentEvent::Chapter(c) => eprintln!("— {c} —"),
            AgentEvent::Insight(i) => eprintln!("Insight: {i}"),
            _ => {}
        };
        let mut approve = confirm_cli;
        return match run_agent_turn(&session, &input, &stop, &mut emit, &mut approve) {
            Ok(out) => {
                println!("{}", out.final_text);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("BFCode: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let mut project = match Project::new(&args.root) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("BFCode: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut reply = |m: &[bflink_code::Message]| {
        let answer = local_reply(&base, m, &args.model)?;
        if args.verbose {
            eprintln!("[модель] {answer}");
        }
        Ok(answer)
    };
    let mut emit = |line: String| println!("{line}");
    let mut approve = confirm_cli;
    let hooks = Hooks {
        reply: &mut reply,
        emit: &mut emit,
        approve: &mut approve,
        stopped: &|| false,
    };
    match run(&mut project, &args.task, hooks, args.readonly) {
        Ok(result) => {
            println!("{result}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("BFCode: {e}");
            ExitCode::FAILURE
        }
    }
}
