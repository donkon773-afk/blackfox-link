//! HTTP-сервер с OpenAI-совместимым API: `/health`, `/v1/models`, `/v1/chat/completions`.
//!
//! Одна генерация за раз, остальные ждут. Соединение на один запрос. KV-кэш переиспользуется
//! по общему началу промпта, поэтому длинный диалог не пересчитывается целиком.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bflink_gguf::Value as Meta;
use serde_json::{json, Value};

use crate::sample::{Params, Sampler};
use crate::tensor::byte_size;
use crate::tokenizer::Tokenizer;
use crate::{template, EngineError, Model, Session, ARCHITECTURES};

/// Больше этого тело запроса не читается.
const MAX_BODY: usize = 8 << 20;
/// Промпт считается такими порциями, чтобы замечать отключившегося клиента.
const CHUNK: usize = 512;

/// Где считать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// Видеокарта, а если не вышло — процессор.
    Auto,
    Cpu,
    Cuda,
}

impl std::str::FromStr for Device {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        match name {
            "auto" => Ok(Self::Auto),
            "cpu" => Ok(Self::Cpu),
            "cuda" | "gpu" => Ok(Self::Cuda),
            _ => Err(bflink_i18n::trs(format!("--device: auto, cpu или cuda, а не {name}"))),
        }
    }
}

pub struct Options {
    pub model: PathBuf,
    pub host: String,
    pub port: u16,
    pub threads: usize,
    /// Предел длины диалога в токенах.
    pub ctx: usize,
    pub memory_limit: u64,
    pub device: Device,
    /// Имя модели для клиентов (Hub); `None` — имя файла.
    pub alias: Option<String>,
    /// Сколько слоёв экспертов разрешено держать на карте (остальные считает процессор).
    pub gpu_experts: usize,
    /// Кластер: (адрес воркера, его слои). Пусто — вся модель здесь.
    pub remotes: Vec<(String, std::ops::Range<usize>)>,
    /// Общий ключ кластера (см. [`crate::wire`]).
    pub cluster_key: Option<Vec<u8>>,
}

/// Версия HTTP-контракта bfmoe для Hub (`/health`, `/bfmoe/v1/*`).
pub const API_VERSION: u32 = 1;

/// Форматы весов, которые движок читает (Q4_1, Q5_0, Q5_1 — через F16).
pub const WEIGHT_TYPES: &[&str] = &[
    "F32", "F16", "Q4_0", "Q4_1", "Q5_0", "Q5_1", "Q8_0", "Q4_K", "Q5_K", "Q6_K", "IQ4_NL", "MXFP4",
];

/// Что умеет этот исполняемый файл, без модели: для Hub и `bfmoe capabilities`.
pub fn capabilities() -> Value {
    let mut devices = vec![json!({
        "id": "cpu:0",
        "backend": "cpu",
        "threads": std::thread::available_parallelism().map_or(1, |n| n.get()),
        "features": cpu_features(),
    })];
    match crate::gpu::available() {
        Ok(name) => devices.push(json!({ "id": "cuda:0", "backend": "cuda", "name": name })),
        Err(e) => {
            devices.push(json!({ "id": "cuda:0", "backend": "cuda", "unavailable": e.to_string() }))
        }
    }
    json!({
        "schema": "blackfox.bfmoe.capabilities.v1",
        "engine": "bfmoe",
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": API_VERSION,
        "devices": devices,
        "model": {
            "containers": ["gguf"],
            "architectures": ARCHITECTURES,
            // сервер: токенизатор gpt2 с разбором Qwen или gpt-oss и шаблон чата в файле
            "server_tokenizers": ["gpt2/qwen2", "gpt2/o200k"],
            "weight_types": WEIGHT_TYPES,
        },
        "features": {
            "chat": true,
            "stream": true,
            "reasoning_content": true,
            "prefix_reuse": true,
            "tools": false,
            "json_schema": false,
            "kv_export": false,
            "layer_split": false,
            "expert_layer_offload": true,
            "expert_mask_split": false,
            "cluster": false,
        },
        "limits": {
            "cuda_context": crate::gpu::MAX_POSITIONS,
            "parallel_sequences": 1,
        },
    })
}

fn cpu_features() -> Vec<&'static str> {
    #[cfg(target_arch = "x86_64")]
    {
        [
            ("avx2", std::arch::is_x86_feature_detected!("avx2")),
            ("fma", std::arch::is_x86_feature_detected!("fma")),
        ]
        .into_iter()
        .filter_map(|(name, on)| on.then_some(name))
        .collect()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        Vec::new()
    }
}

struct Cache {
    session: Session<'static>,
    /// Токены, для которых в сессии уже посчитаны ключи и значения.
    tokens: Vec<u32>,
}

struct Ready {
    name: String,
    /// Фактическое размещение: для `/bfmoe/v1/status`.
    placement: Value,
    tokenizer: Tokenizer,
    template: String,
    ctx: usize,
    cache: Mutex<Cache>,
}

/// Сессия на выбранном устройстве и предел длины диалога в ней.
fn open_session(
    model: &'static Model,
    o: &Options,
) -> Result<(Session<'static>, usize), EngineError> {
    let ctx = o.ctx.max(16);
    let limit = crate::gpu::MAX_POSITIONS;
    if !o.remotes.is_empty() {
        return open_cluster(model, o, ctx, limit);
    }
    let cpu = || (Session::new(model, 1, o.threads), ctx);
    if o.device == Device::Cpu {
        return Ok(cpu());
    }
    // в режиме auto запрошенный контекст важнее скорости
    if o.device == Device::Auto && ctx > limit {
        eprintln!("bfmoe: контекст {ctx} больше {limit}, на видеокарте столько нельзя — считаю на процессоре");
        return Ok(cpu());
    }
    let ctx_gpu = ctx.min(limit);
    match Session::on_gpu_split(model, ctx_gpu, o.threads, o.gpu_experts) {
        Ok(session) => {
            eprintln!(
                "bfmoe: считаю на {}, контекст {ctx_gpu}",
                session.gpu_name().unwrap_or("видеокарте")
            );
            let on_cpu = session.cpu_expert_layers();
            if on_cpu > 0 {
                eprintln!("bfmoe: не всё поместилось — эксперты {on_cpu} слоёв считает процессор");
            }
            Ok((session, ctx_gpu))
        }
        Err(e) if o.device == Device::Auto => {
            eprintln!("bfmoe: видеокарта не подошла ({e}) — считаю на процессоре");
            Ok(cpu())
        }
        Err(e) => Err(e),
    }
}

fn open_cluster(
    model: &'static Model,
    o: &Options,
    ctx: usize,
    limit: usize,
) -> Result<(Session<'static>, usize), EngineError> {
    let cluster = |gpu| {
        Session::cluster(
            model,
            o.threads,
            gpu,
            o.remotes.clone(),
            o.cluster_key.clone(),
        )
    };
    let gpu_ctx = ctx.min(limit);
    let wants_gpu = o.device == Device::Cuda || (o.device == Device::Auto && ctx <= limit);
    let (session, ctx) = if wants_gpu {
        match cluster(Some((gpu_ctx, o.gpu_experts))) {
            Ok(s) => (s, gpu_ctx),
            // сетевую ошибку повторять на процессоре бессмысленно
            Err(e) if o.device == Device::Auto && !matches!(e, EngineError::Network(_)) => {
                eprintln!("bfmoe: видеокарта не подошла ({e}) — свои слои считаю на процессоре");
                (cluster(None)?, ctx)
            }
            Err(e) => return Err(e),
        }
    } else {
        (cluster(None)?, ctx)
    };
    for (r, place) in session.stages() {
        eprintln!("bfmoe: слои {}..{} — {place}", r.start, r.end);
    }
    Ok((session, ctx))
}

fn load(o: &Options) -> Result<Ready, EngineError> {
    let (tokenizer, info) = Tokenizer::load(&o.model)?;
    let template = info
        .meta
        .get("tokenizer.chat_template")
        .and_then(Meta::as_str)
        .ok_or_else(|| EngineError::Unsupported(bflink_i18n::tr("в модели нет шаблона чата").into()))?
        .to_string();
    // модель живёт столько же, сколько процесс сервера
    let model: &'static Model = Box::leak(Box::new(Model::load(&o.model, o.memory_limit)?));
    let (session, ctx) = open_session(model, o)?;
    let moe_layers = model
        .layers
        .iter()
        .filter(|l| matches!(l.ffn, crate::model::Block::Moe { .. }))
        .count();
    let cpu_experts = session.cpu_expert_layers();
    let placement = json!({
        "architecture": model.config.arch,
        "layers": model.config.n_layers,
        "device": if session.gpu_name().is_some() { "cuda" } else { "cpu" },
        "gpu": session.gpu_name(),
        "context": ctx,
        "threads": o.threads,
        "moe_layers": moe_layers,
        "expert_layers_on_cpu": if session.gpu_name().is_some() { cpu_experts } else { moe_layers },
        "weight_bytes": model.weight_bytes(),
        "stages": session.stages().into_iter().map(|(r, place)| json!({
            "start": r.start, "end": r.end, "where": place,
        })).collect::<Vec<_>>(),
    });
    Ok(Ready {
        placement,
        name: o.alias.clone().unwrap_or_else(|| {
            o.model
                .file_stem()
                .map_or_else(|| "bfmoe".into(), |s| s.to_string_lossy().into_owned())
        }),
        tokenizer,
        template,
        ctx,
        cache: Mutex::new(Cache {
            session,
            tokens: Vec::new(),
        }),
    })
}

/// Предел размера весов по умолчанию.
pub const MEMORY_LIMIT: u64 = 16_000_000_000;

/// Возьмётся ли сервер за модель: по заголовку, без чтения весов.
pub fn check_model(path: &Path) -> Result<(), EngineError> {
    let info = bflink_gguf::read_file(path)?;
    let text = |key: &str| info.meta.get(key).and_then(Meta::as_str).unwrap_or(bflink_i18n::tr("нет"));
    let unsupported = |what: String| Err(EngineError::Unsupported(what));
    if !ARCHITECTURES.contains(&info.arch()) {
        return unsupported(bflink_i18n::trs(format!("архитектура «{}»", info.arch())));
    }
    let (model, pre) = (text("tokenizer.ggml.model"), text("tokenizer.ggml.pre"));
    if model != "gpt2" || crate::tokenizer::pattern(pre).is_none() {
        return unsupported(bflink_i18n::trs(format!(
            "токенизатор {model}/{pre} (нужна модель семейства Qwen или gpt-oss)"
        )));
    }
    let mut size = 0;
    for t in &info.tensors {
        match byte_size(t.ggml_type, t.n_elements()) {
            Some(bytes) => size += bytes,
            None => return unsupported(bflink_i18n::trs(format!("формат весов тензора {}", t.name))),
        }
    }
    if size > MEMORY_LIMIT {
        return unsupported(bflink_i18n::trs(format!("модель больше {} ГБ", MEMORY_LIMIT / 1_000_000_000)));
    }
    Ok(())
}

/// Слушает, пока процесс не остановят. Ошибка загрузки модели завершает работу.
pub fn serve(o: &Options) -> Result<(), EngineError> {
    let listener = TcpListener::bind((o.host.as_str(), o.port))?;
    eprintln!("bfmoe: слушаю {}:{}, загружаю модель", o.host, o.port);
    let ready: Arc<OnceLock<Ready>> = Arc::default();
    let shared = ready.clone();
    // пока модель грузится, сервер уже отвечает «загружается»
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let ready = shared.clone();
            std::thread::spawn(move || {
                if let Err(e) = handle(socket, ready.get()) {
                    eprintln!("соединение: {e}");
                }
            });
        }
    });
    let started = Instant::now();
    let loaded = load(o)?;
    eprintln!(
        "bfmoe: {} загружена за {:.1} с",
        loaded.name,
        started.elapsed().as_secs_f64()
    );
    let _ = ready.set(loaded);
    loop {
        std::thread::park();
    }
}

struct Request {
    method: String,
    path: String,
    json: bool,
    body: Vec<u8>,
}

fn read_request(socket: &TcpStream) -> io::Result<Request> {
    let mut reader = BufReader::new(socket).take(MAX_BODY as u64 + 16_384);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or_default().to_string();
    let path = words.next().unwrap_or_default();
    let path = path.split('?').next().unwrap_or_default().to_string();
    let (mut length, mut json) = (0usize, false);
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap_or(0);
        } else if name.eq_ignore_ascii_case("content-type") {
            json = value.trim().starts_with("application/json");
        }
    }
    if length > MAX_BODY {
        return Err(io::Error::other(bflink_i18n::tr("слишком большой запрос")));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Request {
        method,
        path,
        json,
        body,
    })
}

fn reply(mut socket: &TcpStream, status: &str, body: &Value) -> io::Result<()> {
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all((head + &body).as_bytes())
}

fn error(socket: &TcpStream, status: &str, message: impl ToString) -> io::Result<()> {
    reply(
        socket,
        status,
        &json!({ "error": { "message": message.to_string() } }),
    )
}

fn handle(socket: TcpStream, ready: Option<&Ready>) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    socket.set_write_timeout(Some(Duration::from_secs(30)))?;
    let request = read_request(&socket)?;
    let route = (request.method.as_str(), request.path.as_str());
    if route == ("GET", "/bfmoe/v1/capabilities") {
        return reply(&socket, "200 OK", &capabilities());
    }
    let Some(ready) = ready else {
        if route == ("GET", "/health") {
            let body =
                json!({ "status": "loading", "engine": "bfmoe", "api_version": API_VERSION });
            return reply(&socket, "503 Service Unavailable", &body);
        }
        return error(&socket, "503 Service Unavailable", bflink_i18n::tr("модель загружается"));
    };
    match route {
        ("GET", "/health") => reply(
            &socket,
            "200 OK",
            &json!({
                "status": "ok",
                "engine": "bfmoe",
                "api_version": API_VERSION,
                "model": ready.name,
            }),
        ),
        ("GET", "/v1/models") => reply(
            &socket,
            "200 OK",
            &json!({ "object": "list", "data": [{
                "id": ready.name,
                "object": "model",
                "owned_by": "bfmoe",
                "bfmoe": {
                    "api_version": API_VERSION,
                    "architecture": ready.placement["architecture"],
                    "context_length": ready.ctx,
                },
            }] }),
        ),
        ("GET", "/bfmoe/v1/status") => reply(
            &socket,
            "200 OK",
            &json!({
                "schema": "blackfox.bfmoe.status.v1",
                "engine": "bfmoe",
                "api_version": API_VERSION,
                "model": ready.name,
                "placement": ready.placement,
            }),
        ),
        // обязательный тип тела не даёт веб-страницам слать сюда запросы из браузера
        ("POST", "/v1/chat/completions") if !request.json => error(
            &socket,
            "415 Unsupported Media Type",
            bflink_i18n::tr("нужен Content-Type: application/json"),
        ),
        ("POST", "/v1/chat/completions") => chat(&socket, ready, &request.body),
        _ => error(&socket, "404 Not Found", bflink_i18n::tr("такого адреса нет")),
    }
}

struct Ask {
    messages: Vec<(String, String)>,
    params: Params,
    max_tokens: usize,
    stream: bool,
    seed: u64,
    thinking: Option<bool>,
}

/// Содержимое сообщения: строка или список частей с текстом.
fn content(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        _ => String::new(),
    }
}

fn parse(body: &[u8]) -> Result<Ask, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| bflink_i18n::trs(format!("не JSON: {e}")))?;
    let messages: Vec<(String, String)> = v["messages"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or(bflink_i18n::tr("нужен непустой список messages"))?
        .iter()
        .map(|m| {
            let role = m["role"].as_str().unwrap_or("user").to_string();
            (role, content(&m["content"]))
        })
        .collect();
    let default = Params::default();
    let number = |key: &str, fallback: f32| v[key].as_f64().map_or(fallback, |x| x as f32);
    Ok(Ask {
        messages,
        params: Params {
            temperature: number("temperature", default.temperature),
            top_k: v["top_k"].as_u64().map_or(default.top_k, |x| x as usize),
            top_p: number("top_p", default.top_p),
            min_p: number("min_p", default.min_p),
            repeat_penalty: number("repeat_penalty", default.repeat_penalty),
        },
        // отрицательное или отсутствующее — до конца контекста
        max_tokens: v["max_tokens"].as_u64().map_or(usize::MAX, |x| x as usize),
        stream: v["stream"].as_bool().unwrap_or(false),
        seed: v["seed"].as_u64().unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64)
        }),
        thinking: v["chat_template_kwargs"]["enable_thinking"].as_bool(),
    })
}

/// Складывает байты токенов в текст: буква может быть разрезана между токенами.
#[derive(Default)]
struct Utf8 {
    pending: Vec<u8>,
}

impl Utf8 {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    out.push_str(text);
                    self.pending.clear();
                    return out;
                }
                Err(e) => {
                    let good = e.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.pending[..good]));
                    match e.error_len() {
                        // заведомо не UTF-8: заменяем и идём дальше
                        Some(bad) => {
                            out.push('\u{fffd}');
                            self.pending.drain(..good + bad);
                        }
                        // буква ещё не кончилась
                        None => {
                            self.pending.drain(..good);
                            return out;
                        }
                    }
                }
            }
        }
    }
}

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

/// Делит поток на рассуждения (`<think>…</think>` в начале) и ответ.
#[derive(Default)]
struct Thoughts {
    pending: String,
    stage: Stage,
}

#[derive(Default, PartialEq)]
enum Stage {
    #[default]
    Start,
    /// Сразу после `<think>`: пропускаем переводы строк перед рассуждениями.
    Opening,
    Thinking,
    /// После `</think>`: пропускаем переводы строк перед ответом.
    Between,
    Answer,
}

impl Thoughts {
    /// Добавляет текст; `(рассуждения, ответ)`, которые уже можно отдать.
    fn push(&mut self, text: &str) -> (String, String) {
        self.pending.push_str(text);
        let (mut reasoning, mut answer) = (String::new(), String::new());
        loop {
            match self.stage {
                Stage::Start => {
                    let trimmed = self.pending.trim_start();
                    if let Some(rest) = trimmed.strip_prefix(OPEN) {
                        self.pending = rest.to_string();
                        self.stage = Stage::Opening;
                    } else if OPEN.starts_with(trimmed) {
                        break;
                    } else {
                        self.stage = Stage::Answer;
                    }
                }
                Stage::Thinking => {
                    if let Some(at) = self.pending.find(CLOSE) {
                        reasoning.push_str(&self.pending[..at]);
                        self.pending.drain(..at + CLOSE.len());
                        self.stage = Stage::Between;
                    } else {
                        // хвост, похожий на начало закрывающей метки, придерживаем
                        let held = (1..CLOSE.len())
                            .rev()
                            .find(|&n| self.pending.ends_with(&CLOSE[..n]))
                            .unwrap_or(0);
                        let ready = self.pending.len() - held;
                        reasoning.extend(self.pending.drain(..ready));
                        break;
                    }
                }
                Stage::Opening | Stage::Between => {
                    let trimmed = self.pending.trim_start_matches('\n');
                    if trimmed.is_empty() {
                        self.pending.clear();
                        break;
                    }
                    self.pending = trimmed.to_string();
                    self.stage = if self.stage == Stage::Opening {
                        Stage::Thinking
                    } else {
                        Stage::Answer
                    };
                }
                Stage::Answer => {
                    answer.push_str(&std::mem::take(&mut self.pending));
                    break;
                }
            }
        }
        (reasoning, answer)
    }
}

/// Делит ответ `gpt-oss` по каналам Harmony: `final` — ответ, остальные — рассуждения.
/// Служебные токены приходят по одному, поэтому метку в обычном тексте с ними не спутать.
#[derive(Default)]
struct Harmony {
    header: String,
    /// `true` — внутри сообщения, его текст отдаётся наружу.
    body: bool,
    answer: bool,
}

impl Harmony {
    fn marker(&mut self, name: &str) {
        match name {
            "<|message|>" => {
                // до метки: `…<|channel|>имя` или с получателем после пробела
                let channel = self.header.rsplit("<|channel|>").next().unwrap_or_default();
                self.answer = channel.trim_start().starts_with("final");
                self.body = true;
                self.header.clear();
            }
            "<|channel|>" => self.header.push_str(name),
            "<|end|>" | "<|start|>" | "<|call|>" => {
                self.body = false;
                self.header.clear();
            }
            _ => {}
        }
    }

    /// `(рассуждения, ответ)` из очередного куска текста.
    fn push(&mut self, text: &str) -> (String, String) {
        if !self.body {
            self.header.push_str(text);
            (String::new(), String::new())
        } else if self.answer {
            (String::new(), text.into())
        } else {
            (text.into(), String::new())
        }
    }
}

/// Разбор ответа под разметку модели.
enum Splitter {
    Tags(Thoughts),
    Channels(Harmony),
}

impl Splitter {
    fn push(&mut self, piece: Piece) -> (String, String) {
        match (self, piece) {
            (Self::Tags(t), Piece::Text(text)) => t.push(text),
            (Self::Channels(h), Piece::Text(text)) => h.push(text),
            (Self::Channels(h), Piece::Marker(name)) => {
                h.marker(name);
                (String::new(), String::new())
            }
            (Self::Tags(_), Piece::Marker(_)) => (String::new(), String::new()),
        }
    }
}

/// Что выдала очередная позиция генерации.
enum Piece<'a> {
    Text(&'a str),
    /// Служебный токен разметки.
    Marker(&'a str),
}

/// Одно событие потока. `false` — клиент отключился.
fn event(mut socket: &TcpStream, data: &Value) -> bool {
    socket
        .write_all(format!("data: {data}\n\n").as_bytes())
        .is_ok()
}

struct Outcome {
    prompt: usize,
    reused: usize,
    produced: usize,
    /// Время чтения промпта (без взятого из кэша) и время генерации.
    prompt_seconds: f64,
    seconds: f64,
    finish: &'static str,
}

/// Считает ответ; `emit` получает куски и возвращает `false`, чтобы прекратить.
/// Пустой текст — только вопрос, слушают ли ещё.
fn generate(
    ready: &Ready,
    cache: &mut Cache,
    prompt: &[u32],
    ask: &Ask,
    mut emit: impl FnMut(Piece) -> bool,
) -> Result<Outcome, EngineError> {
    let mut logits = Vec::new();
    let mut listening = true;
    let reading = Instant::now();
    let mut retried = false;
    let common = 'read: loop {
        // хотя бы один токен промпта считаем заново: нужны логиты
        let common = cache
            .tokens
            .iter()
            .zip(prompt)
            .take_while(|(a, b)| a == b)
            .count()
            .min(prompt.len() - 1)
            .min(cache.session.len());
        cache.session.truncate(common);
        cache.tokens.truncate(common);
        for chunk in prompt[common..].chunks(CHUNK) {
            match cache.session.feed(chunk) {
                Ok(l) => logits = l,
                // воркер кластера перезапустился или потерял KV — один раз считаем всё заново
                Err(EngineError::Network(e)) if !retried => {
                    eprintln!("bfmoe: {e} — пересчитываю диалог с начала");
                    retried = true;
                    cache.session.truncate(0);
                    cache.tokens.clear();
                    continue 'read;
                }
                Err(e) => return Err(e),
            }
            cache.tokens.extend_from_slice(chunk);
            listening = emit(Piece::Text(""));
            if !listening {
                break;
            }
        }
        break common;
    };
    let mut sampler = Sampler::new(ask.seed);
    let mut text = Utf8::default();
    let limit = if listening {
        ask.max_tokens.min(ready.ctx - prompt.len())
    } else {
        0
    };
    let mut recent = Vec::new();
    let mut finish = "length";
    let started = Instant::now();
    let mut produced = 0;
    while produced < limit {
        let next = sampler.next(&mut logits, &ask.params, &recent);
        produced += 1;
        if ready.tokenizer.is_stop(next) {
            finish = "stop";
            break;
        }
        let marker = ready.tokenizer.marker(next);
        let listening = match marker.filter(|_| ready.tokenizer.is_harmony()) {
            Some(name) => emit(Piece::Marker(name)),
            None if ready.tokenizer.is_control(next) => true,
            None => emit(Piece::Text(&text.push(&ready.tokenizer.bytes(next)))),
        };
        if !listening {
            break;
        }
        recent.push(next);
        if recent.len() > 64 {
            recent.remove(0);
        }
        if produced < limit {
            logits = cache.session.feed(&[next])?;
            cache.tokens.push(next);
        }
    }
    Ok(Outcome {
        prompt: prompt.len(),
        reused: common,
        produced,
        prompt_seconds: started.duration_since(reading).as_secs_f64(),
        seconds: started.elapsed().as_secs_f64(),
        finish,
    })
}

fn chat(socket: &TcpStream, ready: &Ready, body: &[u8]) -> io::Result<()> {
    let ask = match parse(body) {
        Ok(a) => a,
        Err(e) => return error(socket, "400 Bad Request", e),
    };
    let rendered = match template::render(&ready.template, &ask.messages, ask.thinking) {
        Ok(t) => t,
        Err(e) => return error(socket, "400 Bad Request", e),
    };
    let prompt = ready.tokenizer.encode(&rendered, true);
    if prompt.is_empty() || prompt.len() >= ready.ctx {
        return error(
            socket,
            "400 Bad Request",
            bflink_i18n::trs(format!(
                "диалог длиннее контекста: {} токенов из {}",
                prompt.len(),
                ready.ctx
            )),
        );
    }
    // кэш после паники может быть неполным — начинаем его заново
    let mut cache = ready.cache.lock().unwrap_or_else(|poisoned| {
        let mut cache = poisoned.into_inner();
        cache.session.truncate(0);
        cache.tokens.clear();
        ready.cache.clear_poison();
        cache
    });
    let chunk = |delta: Value, finish: Value| {
        json!({
            "object": "chat.completion.chunk",
            "model": ready.name,
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
        })
    };
    let mut splitter = if ready.tokenizer.is_harmony() {
        Splitter::Channels(Harmony::default())
    } else {
        Splitter::Tags(Thoughts::default())
    };
    let (mut reasoning, mut answer) = (String::new(), String::new());
    let mut out = socket;
    if ask.stream {
        out.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
              Cache-Control: no-cache\r\nConnection: close\r\n\r\n",
        )?;
    }
    let outcome = generate(ready, &mut cache, &prompt, &ask, |piece| {
        if matches!(piece, Piece::Text("")) {
            // строка-комментарий SSE: заодно узнаём, что клиент ещё здесь
            let mut out = socket;
            return !ask.stream || out.write_all(b":\n\n").is_ok();
        }
        let (r, a) = splitter.push(piece);
        if !ask.stream {
            reasoning.push_str(&r);
            answer.push_str(&a);
            return true;
        }
        let mut alive = true;
        if !r.is_empty() {
            alive = event(
                socket,
                &chunk(json!({ "reasoning_content": r }), Value::Null),
            );
        }
        if !a.is_empty() {
            alive = alive && event(socket, &chunk(json!({ "content": a }), Value::Null));
        }
        alive
    });
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) if ask.stream => {
            event(socket, &json!({ "error": { "message": e.to_string() } }));
            return Ok(());
        }
        Err(e) => return error(socket, "500 Internal Server Error", e),
    };
    let speed = outcome.produced as f64 / outcome.seconds.max(1e-6);
    eprintln!(
        "ответ: промпт {} токенов (из кэша {}), выдано {}, {speed:.1} ток/с",
        outcome.prompt, outcome.reused, outcome.produced
    );
    // поля как у llama-server: Hub считает по ним скорость чтения и генерации
    let read = outcome.prompt - outcome.reused;
    let timings = json!({
        "cache_n": outcome.reused,
        "prompt_n": read,
        "prompt_ms": outcome.prompt_seconds * 1e3,
        "prompt_per_second": read as f64 / outcome.prompt_seconds.max(1e-6),
        "predicted_n": outcome.produced,
        "predicted_ms": outcome.seconds * 1e3,
        "predicted_per_second": speed,
    });
    if ask.stream {
        let mut last = chunk(json!({}), json!(outcome.finish));
        last["timings"] = timings;
        event(socket, &last);
        out.write_all(b"data: [DONE]\n\n")
    } else {
        reply(
            socket,
            "200 OK",
            &json!({
                "object": "chat.completion",
                "model": ready.name,
                "choices": [{
                    "index": 0,
                    "finish_reason": outcome.finish,
                    "message": {
                        "role": "assistant",
                        "content": answer,
                        "reasoning_content": reasoning,
                    },
                }],
                "usage": {
                    "prompt_tokens": outcome.prompt,
                    "completion_tokens": outcome.produced,
                    "total_tokens": outcome.prompt + outcome.produced,
                },
                "timings": timings,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_split_between_tokens_are_joined() {
        let mut text = Utf8::default();
        let out: String = "ёж 🦊".bytes().map(|b| text.push(&[b])).collect();
        assert_eq!(out, "ёж 🦊");
        assert_eq!(text.push(&[0xff, b'a']), "\u{fffd}a");
    }

    fn split(pieces: &[&str]) -> (String, String) {
        let mut thoughts = Thoughts::default();
        let (mut reasoning, mut answer) = (String::new(), String::new());
        for p in pieces {
            let (r, a) = thoughts.push(p);
            reasoning.push_str(&r);
            answer.push_str(&a);
        }
        (reasoning, answer)
    }

    #[test]
    fn reasoning_is_separated_even_when_tags_are_cut() {
        let got = split(&["<th", "ink>\nдумаю </", "th", "ink>", "\n\n", "Ответ <b>"]);
        assert_eq!(got, ("думаю ".into(), "Ответ <b>".into()));
        assert_eq!(split(&["<b>жирный"]), (String::new(), "<b>жирный".into()));
    }

    #[test]
    fn harmony_channels_are_separated() {
        let mut h = Harmony::default();
        let (mut reasoning, mut answer) = (String::new(), String::new());
        // как выдаёт модель после `<|start|>assistant`
        for piece in [
            "<|channel|>",
            "analysis",
            "<|message|>",
            "думаю <|end|> буквами",
            "<|end|>",
            "<|start|>",
            "assistant",
            "<|channel|>",
            "final",
            "<|message|>",
            "Ответ",
            "<|return|>",
        ] {
            let control = piece.starts_with("<|") && piece.ends_with("|>");
            if control {
                h.marker(piece);
            } else {
                let (r, a) = h.push(piece);
                reasoning.push_str(&r);
                answer.push_str(&a);
            }
        }
        assert_eq!(reasoning, "думаю <|end|> буквами");
        assert_eq!(answer, "Ответ");
    }

    #[test]
    fn request_fields_are_read() {
        let ask = parse(
            br#"{"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}],
                 "temperature":0,"max_tokens":5,"stream":true}"#,
        )
        .unwrap();
        assert_eq!(ask.messages, [("user".to_string(), "hi".to_string())]);
        assert_eq!((ask.max_tokens, ask.stream), (5, true));
        assert_eq!(ask.params.temperature, 0.0);
        assert!(parse(br#"{"messages":[]}"#).is_err());
    }
}
