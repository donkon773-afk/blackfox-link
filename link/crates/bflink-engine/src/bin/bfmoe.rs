//! `bfmoe serve <модель.gguf> [--host 127.0.0.1] [--port 8080] [--threads N] [--ctx 4096]` —
//! сервер с OpenAI-совместимым API.
//!
//! `bfmoe <модель.gguf> --tokens 1,5,9 [-n 16] [--devices 1] [--threads N] [--max-gb 8]` —
//! прогон по номерам токенов, для замеров и сверки.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use bflink_engine::{argmax, serve, wire, Model, Session};

const USAGE: &str = "bfmoe serve <модель.gguf> [--host 127.0.0.1] [--port 8080] [--threads N] \
[--ctx 4096] [--device auto|cpu|cuda] [--max-gb 16] [--alias ИМЯ] [--gpu-experts СЛОЁВ] \
[--remote АДРЕС=НАЧАЛО..КОНЕЦ ...] [--key-file ФАЙЛ]\n\
bfmoe worker <модель.gguf> [--listen 127.0.0.1:7070] [--device auto|cpu|cuda] [--ctx 4096] \
[--threads N] [--gpu-experts СЛОЁВ] [--key-file ФАЙЛ]\n\
  ключ кластера — из --key-file или переменной BFMOE_KEY; вне loopback воркер без ключа не запускается\n\
bfmoe key — новый ключ кластера\nbfmoe capabilities — что умеет движок (JSON)\nbfmoe <модель.gguf> --tokens 1,5,9 [-n 16] [--devices 1] [--threads N] \
[--max-gb 8] [--device cpu|cuda] [--gpu-experts СЛОЁВ]";

fn threads() -> usize {
    // половина логических ядер: гиперпотоки умножению матриц не помогают
    std::thread::available_parallelism().map_or(4, |n| n.get() / 2)
}

fn parse_serve(mut args: impl Iterator<Item = String>) -> Result<serve::Options, String> {
    let mut o = serve::Options {
        model: PathBuf::new(),
        host: "127.0.0.1".into(),
        port: 8080,
        threads: threads(),
        ctx: 4096,
        memory_limit: serve::MEMORY_LIMIT,
        device: serve::Device::Auto,
        alias: None,
        gpu_experts: usize::MAX,
        remotes: Vec::new(),
        cluster_key: None,
    };
    let mut key_file = None;
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(bflink_i18n::trs(format!("у {a} нет значения")));
        let bad = |e: &dyn std::fmt::Display| format!("{a}: {e}");
        match a.as_str() {
            "--host" => o.host = value()?,
            "--device" => o.device = value()?.parse()?,
            "--port" => o.port = value()?.parse().map_err(|e| bad(&e))?,
            "--threads" => o.threads = value()?.parse().map_err(|e| bad(&e))?,
            "--ctx" => o.ctx = value()?.parse().map_err(|e| bad(&e))?,
            "--alias" => o.alias = Some(value()?),
            "--gpu-experts" => o.gpu_experts = value()?.parse().map_err(|e| bad(&e))?,
            "--remote" => o.remotes.push(wire::parse_remote(&value()?)?),
            "--key-file" => key_file = Some(PathBuf::from(value()?)),
            "--max-gb" => {
                let gb: f64 = value()?.parse().map_err(|e| bad(&e))?;
                o.memory_limit = (gb * 1e9) as u64;
            }
            _ if a.starts_with('-') => return Err(bflink_i18n::trs(format!("неизвестный параметр {a}"))),
            _ => o.model = PathBuf::from(a),
        }
    }
    if o.model.as_os_str().is_empty() {
        return Err(bflink_i18n::tr("нужна модель").into());
    }
    o.cluster_key = wire::load_key(key_file.as_deref())?;
    Ok(o)
}

/// `bfmoe worker`: участок слоёв для координатора кластера.
fn worker(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (mut model, mut listen, mut device) = (
        PathBuf::new(),
        "127.0.0.1:7070".to_string(),
        serve::Device::Auto,
    );
    let (mut ctx, mut threads, mut gpu_experts, mut max_gb) = (4096, threads(), usize::MAX, 0.0);
    let mut key_file = None;
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(bflink_i18n::trs(format!("у {a} нет значения")));
        let bad = |e: &dyn std::fmt::Display| format!("{a}: {e}");
        match a.as_str() {
            "--listen" => listen = value()?,
            "--device" => device = value()?.parse()?,
            "--ctx" => ctx = value()?.parse().map_err(|e| bad(&e))?,
            "--threads" => threads = value()?.parse().map_err(|e| bad(&e))?,
            "--gpu-experts" => gpu_experts = value()?.parse().map_err(|e| bad(&e))?,
            "--max-gb" => max_gb = value()?.parse().map_err(|e| bad(&e))?,
            "--key-file" => key_file = Some(PathBuf::from(value()?)),
            _ if a.starts_with('-') => return Err(bflink_i18n::trs(format!("неизвестный параметр {a}"))),
            _ => model = PathBuf::from(a),
        }
    }
    if model.as_os_str().is_empty() {
        return Err(bflink_i18n::tr("нужна модель").into());
    }
    let key = wire::load_key(key_file.as_deref())?;
    let listener = std::net::TcpListener::bind(&listen).map_err(|e| format!("{listen}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    if !local.ip().is_loopback() && key.is_none() {
        return Err(bflink_i18n::trs(format!(
            "воркер на {local} доступен из сети: задайте ключ кластера (--key-file или BFMOE_KEY)"
        )));
    }
    let limit = if max_gb > 0.0 {
        (max_gb * 1e9) as u64
    } else {
        serve::MEMORY_LIMIT
    };
    let model = Model::load(&model, limit).map_err(|e| e.to_string())?;
    let positions = ctx.clamp(16, bflink_engine::gpu::MAX_POSITIONS);
    let gpu = match device {
        serve::Device::Cpu => None,
        serve::Device::Cuda => Some((positions, gpu_experts)),
        serve::Device::Auto => match bflink_engine::gpu::available() {
            Ok(_) => Some((positions, gpu_experts)),
            Err(e) => {
                eprintln!("bfmoe worker: видеокарта недоступна ({e}) — считаю на процессоре");
                None
            }
        },
    };
    eprintln!(
        "bfmoe worker: {} слоёв, отпечаток {}, слушаю {local}{}",
        model.config.n_layers,
        model.fingerprint(),
        if key.is_some() {
            " (с ключом)"
        } else {
            ""
        }
    );
    let options = wire::WorkerOptions { threads, gpu, key };
    wire::serve(&listener, &model, &options).map_err(|e| e.to_string())
}

struct Args {
    model: PathBuf,
    tokens: Vec<u32>,
    n: usize,
    devices: usize,
    threads: usize,
    max_gb: f64,
    gpu: bool,
    gpu_experts: usize,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut out = Args {
        model: PathBuf::new(),
        tokens: Vec::new(),
        n: 16,
        devices: 1,
        threads: threads(),
        max_gb: 8.0,
        gpu: false,
        gpu_experts: usize::MAX,
    };
    let mut args = args.peekable();
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(bflink_i18n::trs(format!("у {a} нет значения")));
        let bad = |e: &dyn std::fmt::Display| format!("{a}: {e}");
        match a.as_str() {
            "--tokens" => {
                out.tokens = value()?
                    .split(',')
                    .map(|t| t.trim().parse::<u32>().map_err(|e| bad(&e)))
                    .collect::<Result<_, _>>()?;
            }
            "-n" => out.n = value()?.parse().map_err(|e| bad(&e))?,
            "--devices" => out.devices = value()?.parse().map_err(|e| bad(&e))?,
            "--threads" => out.threads = value()?.parse().map_err(|e| bad(&e))?,
            "--device" => out.gpu = value()?.parse::<serve::Device>()? != serve::Device::Cpu,
            "--max-gb" => out.max_gb = value()?.parse().map_err(|e| bad(&e))?,
            "--gpu-experts" => out.gpu_experts = value()?.parse().map_err(|e| bad(&e))?,
            _ if a.starts_with('-') => return Err(bflink_i18n::trs(format!("неизвестный параметр {a}"))),
            _ => out.model = PathBuf::from(a),
        }
    }
    if out.model.as_os_str().is_empty() || out.tokens.is_empty() {
        return Err(bflink_i18n::tr("нужны модель и --tokens").into());
    }
    Ok(out)
}

fn run(a: Args) -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    let model = Model::load(&a.model, (a.max_gb * 1e9) as u64)?;
    let c = &model.config;
    eprintln!(
        "{}: {} слоёв, экспертов {} (по {}), загрузка {:.1} с",
        c.arch,
        c.n_layers,
        c.n_expert,
        c.n_expert_used,
        started.elapsed().as_secs_f64()
    );
    let mut session = if a.gpu {
        let started = Instant::now();
        let positions = a.tokens.len() + a.n;
        let session = Session::on_gpu_split(&model, positions, a.threads, a.gpu_experts)?;
        eprintln!(
            "{}: веса в видеопамяти за {:.1} с",
            session.gpu_name().unwrap_or("видеокарта"),
            started.elapsed().as_secs_f64()
        );
        if session.cpu_expert_layers() > 0 {
            eprintln!(
                "эксперты на процессоре: слоёв {}",
                session.cpu_expert_layers()
            );
        }
        session
    } else {
        Session::new(&model, a.devices, a.threads)
    };
    let started = Instant::now();
    let mut logits = session.feed(&a.tokens)?;
    eprintln!(
        "промпт: {:.1} ток/с",
        a.tokens.len() as f64 / started.elapsed().as_secs_f64()
    );
    let started = Instant::now();
    let mut produced = Vec::with_capacity(a.n);
    for i in 0..a.n {
        let next = argmax(&logits);
        produced.push(next.to_string());
        if i + 1 < a.n {
            logits = session.feed(&[next])?;
        }
    }
    println!("{}", produced.join(","));
    let steps = a.n.saturating_sub(1);
    if steps > 0 {
        eprintln!(
            "{:.1} ток/с",
            steps as f64 / started.elapsed().as_secs_f64()
        );
    }
    if model.is_moe() {
        let s = &session.stats;
        eprintln!(
            "вызовы экспертов по устройствам: {:?}; сетевых обменов было бы {}, байт {}",
            s.device_calls, s.remote_rounds, s.remote_bytes
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut raw = std::env::args().skip(1).peekable();
    if raw.peek().is_some_and(|a| a == "capabilities") {
        println!("{:#}", serve::capabilities());
        return ExitCode::SUCCESS;
    }
    if raw.peek().is_some_and(|a| a == "key") {
        return match wire::new_key() {
            Ok(key) => {
                println!("{key}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("bfmoe: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if raw.peek().is_some_and(|a| a == "worker") {
        raw.next();
        return match worker(raw) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("bfmoe worker: {e}\n{USAGE}");
                ExitCode::FAILURE
            }
        };
    }
    if raw.peek().is_some_and(|a| a == "serve") {
        raw.next();
        let options = match parse_serve(raw) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("{e}\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        return match serve::serve(&options) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("bfmoe: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let args = match parse(raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
