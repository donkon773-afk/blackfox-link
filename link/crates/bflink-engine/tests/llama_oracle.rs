//! Сверка с llama.cpp на крошечных моделях.
//!
//! Нужны `llama-server.exe` и `llama-quantize.exe` из папки `BFLINK_LLAMA_DIR`
//! (по умолчанию `C:\llama.cpp\b13159`). Сервер поднимается только на 127.0.0.1,
//! на свободном порту и только на CPU; тест останавливает лишь свои процессы.
//!
//! `cargo test -p bflink-engine --test llama_oracle -- --ignored --nocapture`

mod common;

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use bflink_engine::tensor::{byte_size, dequantize};
use bflink_engine::tokenizer::Tokenizer;
use bflink_engine::{argmax, template, Model, Session};
use common::{write_model, Spec, DENSE, GPT_OSS, MOE};
use serde_json::{json, Value};

const PROMPT: [u32; 7] = [1, 5, 9, 17, 33, 48, 60];
const STEPS: usize = 8;
const EOS: usize = 2;

fn llama_dir() -> PathBuf {
    std::env::var_os("BFLINK_LLAMA_DIR")
        .map_or_else(|| PathBuf::from(r"C:\llama.cpp\b13159"), PathBuf::from)
}

struct Server {
    child: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(model: &Path, log: &Path) -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = Command::new(llama_dir().join("llama-server.exe"))
            .arg("-m")
            .arg(model)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            // только CPU и без f16-кэша, чтобы сравнивать числа
            .args(["--device", "none", "-ngl", "0", "-fa", "off"])
            .args(["-ctk", "f32", "-ctv", "f32"])
            .args(["-c", "512", "-t", "6", "-np", "1", "--no-warmup"])
            .arg("--log-file")
            .arg(log)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("не запустить llama-server");
        let mut server = Server {
            child,
            url: format!("http://127.0.0.1:{port}"),
        };
        let started = Instant::now();
        loop {
            if ureq::get(format!("{}/health", server.url)).call().is_ok() {
                return server;
            }
            let dead = server.child.try_wait().unwrap().is_some();
            if dead || started.elapsed() > Duration::from_secs(300) {
                let text = std::fs::read_to_string(log).unwrap_or_default();
                let tail: Vec<&str> = text.lines().rev().take(20).collect();
                panic!("llama-server не поднялся:\n{tail:#?}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// `bfmoe serve` на свободном порту; готов, когда отвечает `/v1/models`.
    fn start_bfmoe(model: &Path) -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = Command::new(env!("CARGO_BIN_EXE_bfmoe"))
            .arg("serve")
            .arg(model)
            .args([
                "--device",
                &std::env::var("BFLINK_DEVICE").unwrap_or_else(|_| "cpu".into()),
            ])
            .args(["--port", &port.to_string(), "--threads", "6"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("не запустить bfmoe");
        let mut server = Server {
            child,
            url: format!("http://127.0.0.1:{port}"),
        };
        let started = Instant::now();
        while ureq::get(format!("{}/v1/models", server.url))
            .call()
            .is_err()
        {
            let dead = server.child.try_wait().unwrap().is_some();
            assert!(
                !dead && started.elapsed() < Duration::from_secs(300),
                "bfmoe serve не поднялся"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        server
    }

    fn post(&self, path: &str, body: Value) -> Value {
        let text = ureq::post(format!("{}/{path}", self.url))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .unwrap_or_else(|e| panic!("запрос {path}: {e}"))
            .body_mut()
            .read_to_string()
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn completion(&self, prompt: &[u32], n_predict: usize, n_probs: usize) -> Value {
        let body = json!({
            "prompt": prompt, "n_predict": n_predict, "n_probs": n_probs,
            "temperature": 0.0, "top_k": 1, "cache_prompt": false,
            "return_tokens": true, "ignore_eos": true,
        });
        self.post("completion", body)
    }
}

struct Comparison {
    /// Наибольшее расхождение логарифмов вероятностей по десяти лучшим токенам llama.cpp.
    worst: f32,
    same_tokens: usize,
}

fn tokens_of(response: &Value) -> Vec<u32> {
    response["tokens"]
        .as_array()
        .unwrap_or_else(|| panic!("нет токенов: {response}"))
        .iter()
        .map(|t| t.as_u64().unwrap() as u32)
        .collect()
}

/// Расхождение по десяти лучшим токенам llama.cpp после `prompt`.
fn worst_logprob(server: &Server, prompt: &[u32], logits: &[f32]) -> f32 {
    let first = server.completion(prompt, 1, 10);
    let top = first["completion_probabilities"][0]["top_logprobs"]
        .as_array()
        .unwrap_or_else(|| panic!("нет вероятностей: {first}"));
    assert_eq!(top.len(), 10);
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let log_sum = logits.iter().map(|l| (l - max).exp()).sum::<f32>().ln() + max;
    top.iter()
        .map(|t| {
            let id = t["id"].as_u64().unwrap() as usize;
            let theirs = t["logprob"].as_f64().unwrap() as f32;
            (logits[id] - log_sum - theirs).abs()
        })
        .fold(0.0, f32::max)
}

/// Жадное продолжение; `banned` — токены конца, которые llama-server тоже не выдаёт.
fn greedy(session: &mut Session, mut logits: Vec<f32>, steps: usize, banned: &[usize]) -> Vec<u32> {
    let mut out = Vec::with_capacity(steps);
    for _ in 0..steps {
        for &b in banned {
            logits[b] = f32::NEG_INFINITY;
        }
        let next = argmax(&logits);
        out.push(next);
        logits = session.feed(&[next]).unwrap();
    }
    out
}

fn common_prefix(a: &[u32], b: &[u32]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

/// `BFLINK_DEVICE=cuda` — сверять счёт на видеокарте.
fn session(model: &Model, devices: usize, threads: usize) -> Session<'_> {
    if std::env::var("BFLINK_DEVICE").is_ok_and(|d| d == "cuda") {
        Session::on_gpu(model, 1024, 4).unwrap()
    } else {
        Session::new(model, devices, threads)
    }
}

fn compare(model_path: &Path, log: &Path, devices: usize) -> Comparison {
    let model = Model::load(model_path, 1 << 30).unwrap();
    let mut session = session(&model, devices, 4);
    let logits = session.feed(&PROMPT).unwrap();

    let server = Server::start(model_path, log);
    let worst = worst_logprob(&server, &PROMPT, &logits);
    let theirs = tokens_of(&server.completion(&PROMPT, STEPS, 0));
    // `ignore_eos` у llama-server запрещает токен конца — запрещаем и здесь
    let ours = greedy(&mut session, logits, STEPS, &[EOS]);
    let same_tokens = common_prefix(&ours, &theirs);
    if same_tokens < STEPS {
        println!("    наши {ours:?}\n    llama {theirs:?}");
    }
    Comparison { worst, same_tokens }
}

/// Настоящая модель семейства Qwen3: путь в `BFLINK_REAL_MODEL`.
///
/// `BFLINK_REFERENCE_MODEL` — чем кормить llama.cpp вместо того же файла. Для квантов удобно
/// дать те же веса, распакованные в F16: сервер тогда считает без огрубления входов.
#[test]
#[ignore = "нужны llama.cpp и настоящая модель"]
fn real_model_matches_llama_cpp() {
    let Some(path) = std::env::var_os("BFLINK_REAL_MODEL").map(PathBuf::from) else {
        println!("BFLINK_REAL_MODEL не задана — пропуск");
        return;
    };
    const QUESTIONS: [&str; 4] = [
        "What is the capital of France? Answer in one sentence.",
        "Сколько будет 17 + 25? Ответь коротко.",
        "Write a Rust function that returns the square of a number.",
        "Назови три планеты Солнечной системы.",
    ];
    const LENGTH: usize = 40;
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let model = Model::load(&path, 8 << 30).unwrap();
    println!(
        "{}: загрузка {:.1} с",
        path.file_name().unwrap().to_string_lossy(),
        started.elapsed().as_secs_f64()
    );
    let reference = std::env::var_os("BFLINK_REFERENCE_MODEL").map(PathBuf::from);
    let server = Server::start(
        reference.as_deref().unwrap_or(&path),
        &dir.path().join("server.log"),
    );
    // токены конца Qwen3: <|endoftext|> и <|im_end|>
    let banned = [151_643, 151_645];
    let (mut worst_all, mut same_all) = (0.0f32, 0);
    for question in QUESTIONS {
        let text = format!(
            "<|im_start|>user\n{question}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        );
        let prompt = tokens_of(&server.post(
            "tokenize",
            json!({ "content": text, "add_special": false, "parse_special": true }),
        ));
        let mut session = session(&model, 1, 6);
        let logits = session.feed(&prompt).unwrap();
        let worst = worst_logprob(&server, &prompt, &logits);
        let answer = server.completion(&prompt, LENGTH, 0);
        let theirs = tokens_of(&answer);
        let started = Instant::now();
        let ours = greedy(&mut session, logits, LENGTH, &banned);
        let speed = LENGTH as f64 / started.elapsed().as_secs_f64();
        let same = common_prefix(&ours, &theirs);
        let decode = |tokens: &[u32]| {
            server.post("detokenize", json!({ "tokens": tokens }))["content"].to_string()
        };
        println!(
            "{question}\n  расхождение logprob {worst:.5}, совпало {same}/{LENGTH}; \
             bfmoe {speed:.1} ток/с, llama.cpp {:.1} ток/с\n  bfmoe: {}\n  llama: {}",
            answer["timings"]["predicted_per_second"]
                .as_f64()
                .unwrap_or(0.0),
            decode(&ours),
            decode(&theirs),
        );
        worst_all = worst_all.max(worst);
        same_all += same;
    }
    println!(
        "итого: наибольшее расхождение {worst_all:.5}, совпало токенов {same_all}/{}",
        LENGTH * QUESTIONS.len()
    );
    assert!(worst_all < 0.5, "расхождение {worst_all}");
}

/// `gpt-oss`: всё, чего нет у остальных архитектур. Только CPU — на видеокарте пока не считается.
#[test]
#[ignore = "нужен llama.cpp"]
fn gpt_oss_matches_llama_cpp() {
    let dir = tempfile::tempdir().unwrap();
    for spec in GPT_OSS {
        let path = write_model(dir.path(), spec);
        let model = Model::load(&path, 1 << 30).unwrap();
        let mut session = Session::new(&model, 1, 4);
        let logits = session.feed(&PROMPT).unwrap();
        let server = Server::start(&path, &dir.path().join("server.log"));
        let worst = worst_logprob(&server, &PROMPT, &logits);
        let theirs = tokens_of(&server.completion(&PROMPT, STEPS, 0));
        let ours = greedy(&mut session, logits, STEPS, &[EOS]);
        let same = common_prefix(&ours, &theirs);
        println!(
            "{:14} расхождение logprob {worst:.5}, совпало токенов {same}/{STEPS}",
            spec.name
        );
        // llama.cpp переводит входы квантованных матриц в int8, поэтому MXFP4 сходится грубее
        let limit = if spec.name.ends_with("mxfp4") {
            0.15
        } else {
            1e-3
        };
        assert!(
            worst < limit,
            "{}: {worst}\n  наши {ours:?}\n  llama {theirs:?}",
            spec.name
        );
    }
}

#[test]
#[ignore = "нужен локальный llama.cpp"]
fn f32_models_match_llama_cpp() {
    let dir = tempfile::tempdir().unwrap();
    let mut failed = Vec::new();
    for spec in DENSE.into_iter().chain(MOE) {
        let path = write_model(dir.path(), spec);
        let devices = if spec.moe { 3 } else { 1 };
        let c = compare(&path, &dir.path().join("server.log"), devices);
        println!(
            "{:9} F32: расхождение logprob {:.5}, совпало токенов {}/{STEPS}",
            spec.name, c.worst, c.same_tokens
        );
        if c.worst > 0.02 || c.same_tokens < STEPS {
            failed.push(spec.name);
        }
    }
    assert!(failed.is_empty(), "расходятся: {failed:?}");
}

fn quantize(source: &Path, kind: &str) -> PathBuf {
    let out = source.with_extension(format!("{kind}.gguf"));
    let status = Command::new(llama_dir().join("llama-quantize.exe"))
        .args([source.as_os_str(), out.as_os_str()])
        .arg(kind)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("не запустить llama-quantize");
    assert!(status.success(), "llama-quantize {kind}");
    out
}

/// Все веса файла, распакованные в f32, по именам тензоров.
fn weights(path: &Path) -> BTreeMap<String, Vec<f32>> {
    let info = bflink_gguf::read_file(path).unwrap();
    let data = std::fs::read(path).unwrap();
    info.tensors
        .iter()
        .map(|t| {
            let start = (info.data_start + t.offset) as usize;
            let size = byte_size(t.ggml_type, t.n_elements()).unwrap() as usize;
            let values = dequantize(t.ggml_type, &data[start..start + size]);
            (t.name.clone(), values)
        })
        .collect()
}

/// Наибольшая по тензорам среднеквадратичная ошибка относительно размаха исходных весов.
fn weight_error(source: &Path, quantized: &Path) -> f32 {
    let original = weights(source);
    weights(quantized)
        .iter()
        .map(|(name, values)| {
            let reference = &original[name];
            assert_eq!(values.len(), reference.len(), "{name}");
            let square = |v: f32| v * v;
            let error: f32 = values
                .iter()
                .zip(reference)
                .map(|(a, b)| square(a - b))
                .sum();
            let total: f32 = reference.iter().map(|&b| square(b)).sum();
            (error / total).sqrt()
        })
        .fold(0.0, f32::max)
}

#[test]
#[ignore = "нужен локальный llama.cpp"]
fn quantized_models_match_llama_cpp() {
    let dir = tempfile::tempdir().unwrap();
    let specs: [Spec; 2] = [DENSE[2], MOE[0]];
    for spec in specs {
        let source = write_model(dir.path(), spec);
        for kind in ["F16", "Q8_0", "Q4_0", "IQ4_NL"] {
            let path = quantize(&source, kind);
            // неверная раскладка блока дала бы ошибку порядка самих весов (около 1,4)
            let error = weight_error(&source, &path);
            assert!(error < 0.15, "{} {kind}: ошибка весов {error}", spec.name);
            let c = compare(&path, &dir.path().join("server.log"), 2);
            println!(
                "{:9} {kind:6}: ошибка весов {error:.4}, расхождение logprob {:.5}, \
                 совпало токенов {}/{STEPS}",
                spec.name, c.worst, c.same_tokens
            );
            // llama.cpp квантует и активации, поэтому допуск шире, чем для F32
            assert!(
                c.worst < 0.5,
                "{} {kind}: расхождение {}",
                spec.name,
                c.worst
            );
        }
    }
}

/// Раскладка K-квантов: llama-quantize сам распаковывает веса в F16, и наша распаковка
/// должна дать те же числа с точностью до округления F16.
#[test]
#[ignore = "нужны llama.cpp и настоящая модель"]
fn k_quants_unpack_like_llama_cpp() {
    let Some(source) = std::env::var_os("BFLINK_REAL_MODEL").map(PathBuf::from) else {
        println!("BFLINK_REAL_MODEL не задана — пропуск");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("source.gguf");
    std::fs::copy(&source, &copy).unwrap();
    for kind in ["Q4_K_M", "Q5_K_M", "Q6_K"] {
        let packed = quantize_again(&copy, kind);
        let unpacked = quantize_again(&packed, "F16");
        let error = weight_error(&unpacked, &packed);
        println!("{kind}: наибольшая ошибка {error:.6}");
        assert!(error < 0.002, "{kind}: {error}");
    }
}

fn quantize_again(source: &Path, kind: &str) -> PathBuf {
    let out = source.with_extension(format!("{kind}.gguf"));
    let status = Command::new(llama_dir().join("llama-quantize.exe"))
        .arg("--allow-requantize")
        .args([source.as_os_str(), out.as_os_str()])
        .arg(kind)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("не запустить llama-quantize");
    assert!(status.success(), "llama-quantize {kind}");
    out
}

/// Строки для сверки токенизатора: разные письменности, пробелы, числа, код, разметка,
/// а также случайные склейки этих кусочков.
fn tokenizer_samples() -> Vec<String> {
    const PARTS: [&str; 48] = [
        "a",
        "The",
        " quick",
        "ing",
        "'s",
        "'LL",
        "’t",
        "Привет",
        " мир",
        "ёж",
        "Ї",
        "中文",
        "日本語テキスト",
        "한국어",
        "العربية",
        "हिन्दी",
        "e\u{301}",
        "🦊",
        "👨‍👩‍👧",
        "123456",
        " 3.14",
        "½",
        "Ⅻ",
        " ",
        "  ",
        "\n",
        "\n\n",
        "\r\n",
        "\t",
        "\u{a0}",
        "\u{3000}",
        ".",
        ",!?",
        "==>",
        "fn main() {",
        "_id",
        "<|im_start|>",
        "<|im_end|>",
        "<think>",
        "</tool_call>",
        "HelloWorld",
        "iPhone",
        " ABC",
        "'Ve",
        "1234567",
        "<|start|>",
        "<|channel|>",
        "<|message|>",
    ];
    let mut out: Vec<String> = [
        "",
        " ",
        "Hello, world!",
        "  leading and trailing   ",
        "Сколько будет 17 + 25? Ответь коротко.",
        "def f(x):\n    return x ** 2\n\n\nprint(f(10))\n",
        "a \n b\n \n  c",
        "<|im_start|>user\nhi<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n",
    ]
    .map(str::to_string)
    .into();
    out.extend(PARTS.map(str::to_string));
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut random = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for _ in 0..400 {
        let length = 2 + random(14);
        out.push((0..length).map(|_| PARTS[random(PARTS.len())]).collect());
    }
    out
}

#[test]
#[ignore = "нужны llama.cpp и настоящая модель"]
fn tokenizer_and_template_match_llama_cpp() {
    let Some(path) = std::env::var_os("BFLINK_REAL_MODEL").map(PathBuf::from) else {
        println!("BFLINK_REAL_MODEL не задана — пропуск");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(&path, &dir.path().join("server.log"));
    let (tokenizer, info) = Tokenizer::load(&path).unwrap();
    let samples = tokenizer_samples();
    let mut wrong = Vec::new();
    for text in &samples {
        let theirs = tokens_of(&server.post(
            "tokenize",
            json!({ "content": text, "add_special": false, "parse_special": true }),
        ));
        let ours = tokenizer.encode(text, true);
        if ours != theirs {
            wrong.push(format!("{text:?}\n    наши {ours:?}\n    llama {theirs:?}"));
        }
    }
    println!(
        "токенизатор: совпало {} из {}",
        samples.len() - wrong.len(),
        samples.len()
    );
    assert!(
        wrong.is_empty(),
        "{}",
        wrong[..wrong.len().min(5)].join("\n")
    );

    let template = info.meta["tokenizer.chat_template"].as_str().unwrap();
    let dialogs: [&[(&str, &str)]; 3] = [
        &[("user", "Привет!")],
        &[("system", "Отвечай коротко."), ("user", "2+2?")],
        &[
            ("user", "one"),
            ("assistant", "<think>\nhm\n</think>\n\ntwo"),
            ("user", "three\n"),
        ],
    ];
    for dialog in dialogs {
        let messages: Vec<Value> = dialog
            .iter()
            .map(|(role, content)| json!({ "role": role, "content": content }))
            .collect();
        let theirs = server.post("apply-template", json!({ "messages": messages }))["prompt"]
            .as_str()
            .unwrap()
            .to_string();
        let owned: Vec<(String, String)> = dialog
            .iter()
            .map(|(r, c)| (r.to_string(), c.to_string()))
            .collect();
        assert_eq!(template::render(template, &owned, None).unwrap(), theirs);
    }
    println!("шаблон чата: совпали все {} диалога", dialogs.len());
}

/// Один и тот же диалог через `bfmoe serve` и llama-server при температуре 0.
#[test]
#[ignore = "нужны llama.cpp и настоящая модель"]
fn chat_server_answers_like_llama_cpp() {
    let Some(path) = std::env::var_os("BFLINK_REAL_MODEL").map(PathBuf::from) else {
        println!("BFLINK_REAL_MODEL не задана — пропуск");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let llama = Server::start(&path, &dir.path().join("server.log"));
    let ours = Server::start_bfmoe(&path);
    let ask = |server: &Server, messages: &[Value]| {
        server.post(
            "v1/chat/completions",
            json!({
                "messages": messages, "temperature": 0.0, "top_k": 1, "max_tokens": 40,
                "cache_prompt": false, "chat_template_kwargs": { "enable_thinking": false },
            }),
        )
    };
    let mut messages = Vec::new();
    let questions = [
        "What is the capital of France? Answer in one sentence.",
        "And of Italy?",
        "Назови три цвета.",
    ];
    let mut same = 0;
    for question in questions {
        messages.push(json!({ "role": "user", "content": question }));
        let answer = ask(&ours, &messages);
        let theirs = ask(&llama, &messages);
        let text = |v: &Value, field: &str| {
            v["choices"][0]["message"][field]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        let whole = |v: &Value| (text(v, "reasoning_content"), text(v, "content"));
        let (a, b) = (whole(&answer), whole(&theirs));
        assert!(!a.0.is_empty() || !a.1.is_empty(), "пустой ответ: {answer}");
        println!(
            "{question}\n  bfmoe: {a:?}\n  llama: {b:?}\n  промпт {} (из кэша {}), {:.1} ток/с",
            answer["usage"]["prompt_tokens"],
            answer["timings"]["cache_n"],
            answer["timings"]["predicted_per_second"]
                .as_f64()
                .unwrap_or(0.0),
        );
        assert_eq!(
            answer["usage"]["prompt_tokens"],
            theirs["usage"]["prompt_tokens"]
        );
        same += usize::from(a == b);
        // дальше оба продолжают один и тот же диалог
        messages.push(json!({ "role": "assistant", "content": b.1 }));
    }
    println!("ответы совпали дословно: {same} из {}", questions.len());
}
