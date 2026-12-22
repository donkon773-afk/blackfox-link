//! Запуск, состояния и остановка Strata на поддельном сервере.
//!
//! Программа теста изображает оба лица. Она кладёт свою копию во временную папку как
//! `control\python\python.exe`; когда Link запускает её с `-m serve.server`, копия ведёт себя как
//! сервер Strata: загружается с задержкой, пишет файл готовности, проверяет ключ и закрывается,
//! когда закрыли stdin. Настоящая Strata и модели не нужны.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bflink_core::config::{LaunchConfig, PcConfig};
use bflink_core::strata::{self as core, Run};
use bflink_engines::params::{set, Val};
use bflink_engines::server::{exit_code, Managed, Running};
use bflink_engines::strata::{self, Live, State, Watch, ENGINE};
use bflink_engines::{chat, launch};
use serde_json::{json, Value};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    match (arg(0), arg(1)) {
        ("-m", "serve.server") => fake_strata(&args[2..]),
        // «движок»: процесс, который держит видеокарту
        ("fake-engine", _) => std::thread::sleep(Duration::from_secs(120)),
        // другой экземпляр Link
        ("start", root) => {
            let (l, pc) = settings(Path::new(root), "good");
            strata::start(&l, &pc, &home(Path::new(root))).unwrap();
        }
        ("stop", root) => {
            assert!(strata::stop_within(&home(Path::new(root)), Duration::from_secs(1)).unwrap());
        }
        _ => run_tests(),
    }
}

// ---------------------------------------------------------------- проверки

fn run_tests() {
    if !cfg!(windows) {
        println!("test result: ok. 0 passed (папка управления проверяется на Windows)");
        return;
    }
    let tests: [(&str, fn(&Path)); 7] = [
        ("полный_цикл", whole_cycle),
        ("чужая_strata", foreign_is_only_watched),
        ("закрыта_ключом", foreign_with_a_key),
        (
            "не_отвечает_на_просьбу",
            stubborn_server_is_killed_with_its_engine,
        ),
        ("остановка_из_другого_link", stop_without_the_pipe),
        ("закрытие_link", closing_link_closes_strata),
        ("ошибка_запуска", failed_start_is_explained),
    ];
    for (name, test) in tests {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        layout(&root);
        let started = Instant::now();
        test(&root);
        println!("{name} ... ok ({:.1} с)", started.elapsed().as_secs_f64());
    }
    println!("test result: ok. {} passed; 0 failed", tests.len());
}

fn home(root: &Path) -> PathBuf {
    root.join("home")
}

/// Папка Strata: сервер — копия этой программы, поведение записано в настройках «моделей».
fn layout(root: &Path) {
    let control = root.join("control");
    std::fs::create_dir_all(control.join("python")).unwrap();
    std::fs::create_dir_all(control.join("serve")).unwrap();
    std::fs::create_dir_all(root.join("tok")).unwrap();
    std::fs::create_dir_all(home(root)).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), core::python(&control)).unwrap();
    std::fs::write(core::server_py(&control), "").unwrap();
    std::fs::write(root.join("m.gguf"), "x").unwrap();
    for (id, fake) in [
        ("good", json!({"load_ms": 700})),
        ("stubborn", json!({"load_ms": 0, "ignore_stdin": true})),
        ("broken", json!({"exit": 2})),
    ] {
        let cfg = json!({
            "exe": "component:strata-engine", "cwd": control, "tokenizer": root.join("tok"),
            "model_name": id, "args": ["--native", root.join("m.gguf")], "fake": fake,
        });
        std::fs::write(root.join(format!("strata-{id}.json")), cfg.to_string()).unwrap();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn settings(root: &Path, id: &str) -> (LaunchConfig, PcConfig) {
    let (mut l, mut pc) = (LaunchConfig::default(), PcConfig::default());
    l.engine = ENGINE.into();
    pc.server_port = free_port();
    pc.engine_paths
        .insert(ENGINE.into(), root.to_string_lossy().into_owned());
    set(&mut l, &mut pc, "strata_pack", Val::Text(id.into()));
    (l, pc)
}

fn running(root: &Path) -> Option<Running> {
    Managed::of_engine(ENGINE, home(root)).running()
}

/// Опрашивает, пока состояние не подойдёт.
fn wait_for(root: &Path, watch: &mut Watch, what: impl Fn(&Live) -> bool) -> Live {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let live = watch.check(&home(root), running(root).as_ref(), &[], |_| None);
        if let Some(live) = live.filter(&what) {
            return live;
        }
        assert!(
            Instant::now() < until,
            "не дождались состояния\n{}",
            log(root)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn log(root: &Path) -> String {
    Managed::of_engine(ENGINE, home(root)).log_tail(50)
}

/// PID «движка» — потомка поддельного сервера.
fn engine_pid(root: &Path) -> u32 {
    let text = std::fs::read_to_string(root.join("engine.pid")).unwrap();
    text.trim().parse().unwrap()
}

fn assert_gone(root: &Path, pid: u32) {
    let engine = engine_pid(root);
    assert!(bflink_sys::process_created(pid).is_none(), "сервер остался");
    assert!(
        bflink_sys::process_created(engine).is_none(),
        "движок остался"
    );
    assert!(running(root).is_none());
    assert!(Run::load(&home(root)).is_none(), "ключ не удалён");
    let left: Vec<_> = std::fs::read_dir(home(root).join("strata"))
        .unwrap()
        .flatten()
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn whole_cycle(root: &Path) {
    let home = home(root);
    let (l, mut pc) = settings(root, "good");
    // настроенный порт занят — берётся другой, чужая программа не мешает
    let busy = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    pc.server_port = busy.local_addr().unwrap().port();
    assert!(
        launch::problems(&l, &pc).is_empty(),
        "{:?}",
        launch::problems(&l, &pc)
    );
    let pid = strata::start(&l, &pc, &home).unwrap();
    assert!(strata::start(&l, &pc, &home).is_err(), "вторая копия");

    let mut watch = Watch::default();
    let live = wait_for(root, &mut watch, |l| {
        l.state == State::Loading("читает веса модели".into())
    });
    assert!(live.ours && live.port != pc.server_port);
    let live = wait_for(root, &mut watch, |l| l.state == State::Ready);
    assert_eq!(
        (live.model.as_str(), live.ctx, live.images),
        ("fake-model", 131_072, true)
    );

    // ключ лежит только в записи о запуске
    let key = Run::key_for(&home, &live.base()).unwrap();
    assert_eq!(key.len(), 64);
    let state = std::fs::read_to_string(home.join("strata.pid.json")).unwrap();
    assert!(!state.contains(&key) && !log(root).contains(&key));

    let ask = |key: Option<&str>| {
        let mut text = String::new();
        let sampling = chat::Sampling {
            temperature: 0.0,
            max_tokens: 16,
        };
        let r = chat::stream(
            &live.base(),
            key,
            &[],
            sampling,
            &AtomicBool::new(false),
            |p| match p {
                chat::Piece::Text(t) => text.push_str(&t),
                chat::Piece::Reasoning(t) => text.push_str(&format!("({t})")),
            },
        );
        r.map(|_| text)
    };
    assert!(ask(None).unwrap_err().contains("401"));
    assert_eq!(ask(Some(&key)).unwrap(), "(думаю)Готово");

    std::fs::write(root.join("busy"), "").unwrap();
    wait_for(root, &mut watch, |l| l.state == State::Busy(Some(42.5)));
    assert!(strata::unload(&home)
        .unwrap_err()
        .contains("отвечает на запрос"));
    std::fs::remove_file(root.join("busy")).unwrap();
    strata::unload(&home).unwrap();
    wait_for(root, &mut watch, |l| l.state == State::Unloaded);
    strata::load(&home).unwrap();
    wait_for(root, &mut watch, |l| l.state == State::Ready);

    assert!(strata::stop_within(&home, Duration::from_secs(10)).unwrap());
    // код 0 — сервер завершился сам, а не был убит
    assert_eq!(exit_code(pid), Some(0), "{}", log(root));
    assert_gone(root, pid);
    assert!(!strata::stop(&home).unwrap());
}

/// Сервер, запущенный не через Link.
struct Foreign {
    child: std::process::Child,
    port: u16,
}

impl Foreign {
    fn start(root: &Path, key: &str) -> Self {
        let port = free_port();
        let control = root.join("control");
        let child = Command::new(core::python(&control))
            .args([
                "-m",
                "serve.server",
                "--engine",
                "strata",
                "--host",
                "127.0.0.1",
            ])
            .args(["--port", &port.to_string(), "--config"])
            .arg(root.join("strata-good.json"))
            .env("STRATA_API_KEY", key)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while core::probe(port, Duration::from_millis(500)).is_none() {
            assert!(Instant::now() < until, "чужой сервер не поднялся");
            std::thread::sleep(Duration::from_millis(50));
        }
        Self { child, port }
    }
}

impl Drop for Foreign {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn foreign_is_only_watched(root: &Path) {
    let mut foreign = Foreign::start(root, "");
    let mut watch = Watch::default();
    let ports = [free_port(), foreign.port];
    let live = watch.check(&home(root), None, &ports, |_| None).unwrap();
    assert_eq!(
        (live.port, live.ours, live.state),
        (foreign.port, false, State::Ready)
    );
    assert!(core::is_strata(
        &home(root),
        &format!("http://127.0.0.1:{}", foreign.port)
    ));
    // Link её не запускал — остановить и выгрузить нечего
    assert!(!strata::stop(&home(root)).unwrap());
    assert!(strata::unload(&home(root)).is_err());
    assert!(foreign.child.try_wait().unwrap().is_none());
}

fn foreign_with_a_key(root: &Path) {
    let foreign = Foreign::start(root, "latin");
    let ports = [foreign.port];
    let state = |key: Option<&str>| {
        let key = key.map(str::to_string);
        let live = Watch::default().check(&home(root), None, &ports, |_| key.clone());
        live.unwrap().state
    };
    assert_eq!(state(None), State::KeyRequired);
    assert_eq!(state(Some("wrong")), State::KeyRequired);
    assert_eq!(state(Some("latin")), State::Ready);
}

fn stubborn_server_is_killed_with_its_engine(root: &Path) {
    let (l, pc) = settings(root, "stubborn");
    let pid = strata::start(&l, &pc, &home(root)).unwrap();
    wait_for(root, &mut Watch::default(), |l| l.state == State::Ready);
    assert!(strata::stop_within(&home(root), Duration::from_millis(500)).unwrap());
    assert_gone(root, pid);
}

fn stop_without_the_pipe(root: &Path) {
    let (l, pc) = settings(root, "good");
    let pid = strata::start(&l, &pc, &home(root)).unwrap();
    wait_for(root, &mut Watch::default(), |l| l.state == State::Ready);
    // stdin держит эта программа, а останавливает другая
    let me = std::env::current_exe().unwrap();
    let done = Command::new(me).arg("stop").arg(root).status().unwrap();
    assert!(done.success());
    assert_gone(root, pid);
    // перед завершением модель попросили освободить видеокарту
    assert!(root.join("unloaded").exists());
}

fn closing_link_closes_strata(root: &Path) {
    let me = std::env::current_exe().unwrap();
    let done = Command::new(me).arg("start").arg(root).status().unwrap();
    assert!(done.success());
    let until = Instant::now() + Duration::from_secs(20);
    while running(root).is_some() {
        assert!(Instant::now() < until, "Strata осталась работать");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn failed_start_is_explained(root: &Path) {
    let (l, pc) = settings(root, "broken");
    let pid = strata::start(&l, &pc, &home(root)).unwrap();
    assert!(Managed::of_engine(ENGINE, home(root)).wait_exit(Duration::from_secs(10)));
    let text = strata::explain_exit(exit_code(pid), &log(root));
    assert!(
        text.contains("не приняла") && text.ends_with("port is busy"),
        "{text}"
    );
}

// ---------------------------------------------------------------- поддельная Strata

fn fail(why: &str) -> ! {
    eprintln!("usage: server.py [-h]\nserver.py: error: {why}");
    std::process::exit(2);
}

fn fake_strata(args: &[String]) {
    let get = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).cloned()
    };
    let config = PathBuf::from(get("--config").unwrap_or_else(|| fail("no --config")));
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let root = config.parent().unwrap().to_path_buf();
    let fake = &cfg["fake"];
    if let Some(code) = fake["exit"].as_i64() {
        eprintln!("server.py: error: port is busy");
        std::process::exit(code as i32);
    }
    if get("--engine").as_deref() != Some("strata") || get("--host").as_deref() != Some("127.0.0.1")
    {
        fail("wrong engine or host");
    }
    let key = std::env::var("STRATA_API_KEY").unwrap_or_default();
    let owned = get("--owner-fd").as_deref() == Some("0");
    if owned {
        let attest = std::env::var("STRATA_OWNER_ATTEST_KEY").unwrap_or_default();
        if attest.len() != 64 || key.is_empty() || std::env::var_os("PYTHONHOME").is_some() {
            fail("wrong environment");
        }
        if std::env::current_dir().unwrap() != PathBuf::from(cfg["cwd"].as_str().unwrap()) {
            fail("wrong folder");
        }
    }
    println!("loading the model (the first start takes a minute or two) ...");
    println!("[strata] starting the engine: reading the model's weights ...");
    let mut engine = Command::new(std::env::current_exe().unwrap())
        .arg("fake-engine")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(root.join("engine.pid"), engine.id().to_string()).unwrap();
    std::thread::sleep(Duration::from_millis(fake["load_ms"].as_u64().unwrap_or(0)));

    let port: u16 = get("--port").unwrap().parse().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|_| fail("port is busy"));
    let ready = get("--ready-file").map(PathBuf::from);
    if let Some(path) = &ready {
        let v = json!({"schema_version": 1, "pid": std::process::id(), "bound_port": port,
                       "model_state": "ready", "api_state": "ready"});
        std::fs::write(path, v.to_string()).unwrap();
    }
    println!("ready: http://127.0.0.1:{port}/v1");
    let loaded = Arc::new(AtomicBool::new(true));
    std::thread::spawn({
        let root = root.clone();
        move || {
            for stream in listener.incoming().flatten() {
                let (key, loaded, root) = (key.clone(), loaded.clone(), root.clone());
                std::thread::spawn(move || answer(stream, &key, &loaded, &root));
            }
        }
    });
    if owned && fake["ignore_stdin"] != true {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        println!("[strata] stopping (Ctrl+C again to stop at once) ...");
        let _ = engine.kill();
        let _ = engine.wait();
        if let Some(path) = ready {
            let _ = std::fs::remove_file(path);
        }
        println!("[strata] stopped");
        return;
    }
    std::thread::sleep(Duration::from_secs(120));
    let _ = engine.kill();
}

fn answer(stream: TcpStream, key: &str, loaded: &AtomicBool, root: &Path) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut head = Vec::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
        head.push(line.trim().to_string());
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let Some(first) = head.first() else {
        return;
    };
    let target = first.split_whitespace().nth(1).unwrap_or("");
    let path = target.split('?').next().unwrap_or("");
    let allowed = key.is_empty()
        || head
            .iter()
            .any(|h| h.to_lowercase() == format!("authorization: bearer {key}"));
    let busy = root.join("busy").exists();
    let (code, body) = match path {
        "/health" => (
            200,
            json!({"status": "ok", "service": "strata", "model": "fake-model",
                   "max_context": 131_072, "images": true, "api_key": !key.is_empty(),
                   "loaded": loaded.load(Ordering::Relaxed)})
            .to_string(),
        ),
        _ if !allowed => (
            401,
            json!({"error": {"type": "authentication_error", "message": "missing or wrong API key"}})
                .to_string(),
        ),
        "/status" => (200, json!({"busy": busy, "tokens_per_s": 42.5}).to_string()),
        "/unload" if busy => (409, json!({"status": "busy"}).to_string()),
        "/unload" => {
            loaded.store(false, Ordering::Relaxed);
            std::fs::write(root.join("unloaded"), "").unwrap();
            (200, json!({"status": "unloaded"}).to_string())
        }
        "/load" => {
            loaded.store(true, Ordering::Relaxed);
            (200, json!({"status": "loaded"}).to_string())
        }
        "/v1/chat/completions" => {
            // рассуждениям — своя доля сверх ответа, иначе они заняли бы его место
            let v: Value = serde_json::from_slice(&body).unwrap();
            let budget = v["reasoning_budget_tokens"].as_u64().unwrap();
            assert_eq!(v["max_tokens"].as_u64(), Some(budget * 2));
            let piece = |key: &str, text: &str| {
                let v = json!({"choices": [{"delta": {key: text}}]});
                format!("data: {v}\n\n")
            };
            let text = format!(
                ": keep-alive\n\n{}{}data: [DONE]\n\n",
                piece("reasoning_content", "думаю"),
                piece("content", "Готово")
            );
            (200, text)
        }
        _ => (404, "{}".to_string()),
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.0 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}
