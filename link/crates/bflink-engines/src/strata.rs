//! Запуск и наблюдение за Strata — локальным движком владельца (не путать с RustingStrata).
//!
//! Сервер Strata запускается без окна тем же способом, что и её собственным приложением:
//! `python -m serve.server` из папки управления, только `127.0.0.1`, случайный ключ API в
//! окружении, файл готовности и открытый stdin. Закрытый stdin сервер понимает как «владелец
//! ушёл»: доделывает начатый ответ, освобождает видеокарту и выходит. Поэтому Strata, которую
//! запустил Link, закрывается вместе с ним и не остаётся на видеокарте без присмотра.
//!
//! Strata, запущенную не этой программой, Link только показывает: не останавливает и не выгружает.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bflink_core::config::{LaunchConfig, PcConfig};
use bflink_core::strata::{self as core, Pack, Places, Run, APP_PORTS, GATEWAY_PORT};
use serde_json::Value;

use crate::params;
use crate::server::{holds_stdin, Managed, Running, Spec};
use crate::{EngineStatus, Health};

pub use bflink_core::strata::ENGINE;

/// Сколько сервер доделывает начатые ответы, прежде чем закрыться.
const SHUTDOWN_SECS: u32 = 30;
/// Обычный опрос: сервер на этом ПК отвечает за миллисекунды, но под загрузкой — дольше.
const POLL: Duration = Duration::from_millis(1500);
/// Как часто искать чужую Strata по всем её портам.
const SCAN_EVERY: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------- команда и проверки

pub fn places(pc: &PcConfig) -> Places {
    Places::from_env(pc.engine_paths.get(ENGINE).map_or("", |s| s))
}

/// Сервер Strata на диске.
pub fn find(pc: &PcConfig) -> Option<PathBuf> {
    places(pc).control().map(|c| core::server_py(&c))
}

fn selected(l: &LaunchConfig, pc: &PcConfig) -> Option<Pack> {
    places(pc).pack(params::get(l, pc, "strata_pack").as_text().trim())
}

/// Команда запуска без служебных ключей Link: её показывает карточка «Команда» и можно
/// выполнить руками из папки управления.
pub fn build_cmd(l: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let pack = selected(l, pc).unwrap_or_default();
    let python = pack.control.as_deref().map_or_else(
        || "python".into(),
        |c| core::python(c).to_string_lossy().into_owned(),
    );
    let mut cmd: Vec<String> = vec![python];
    let mut add = |items: &[&str]| cmd.extend(items.iter().map(|s| s.to_string()));
    add(&["-m", "serve.server", "--engine", "strata"]);
    add(&["--config", &pack.config.to_string_lossy()]);
    // порт из настроек модели сервер не читает, адрес всегда только этот ПК
    add(&["--host", "127.0.0.1", "--port", &pc.server_port.to_string()]);
    for (id, flag) in [
        ("strata_idle_s", "--idle-unload"),
        ("strata_free_vram_mib", "--min-free-vram-mib"),
    ] {
        let v = params::get(l, pc, id).as_int();
        if v > 0 {
            add(&[flag, &v.to_string()]);
        }
    }
    cmd
}

pub fn problems(l: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let places = places(pc);
    let id = params::get(l, pc, "strata_pack").as_text();
    let id = id.trim();
    let Some(pack) = places.pack(id) else {
        return vec![if places.control().is_none() {
            bflink_i18n::tr("Strata не найдена: укажите её папку на вкладке «Движки».").into()
        } else if id.is_empty() {
            bflink_i18n::tr("Не выбрана модель Strata.").into()
        } else {
            bflink_i18n::tr("Выбранной модели в Strata больше нет — выберите другую.").into()
        }];
    };
    let mut errs = Vec::new();
    if pack.control.is_none() {
        errs.push(
            bflink_i18n::tr("Не найден сервер Strata (python и serve\\server.py): укажите её папку на вкладке «Движки».")
                .to_string(),
        );
    }
    if !pack.missing.is_empty() {
        let names: Vec<String> = pack
            .missing
            .iter()
            .take(4)
            .map(|p| p.display().to_string())
            .collect();
        errs.push(format!(
            "{} {}",
            bflink_i18n::tr("Нет файлов модели Strata:"),
            names.join(", ")
        ));
    }
    if pack.needs_strata {
        errs.push(
            bflink_i18n::tr(
                "Настройки этой модели старого вида: Strata при запуске их перепишет. Запустите \
             модель один раз в самой Strata, потом — здесь.",
            )
            .into(),
        );
    }
    errs
}

/// Чем занят ПК перед запуском.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Surroundings {
    pub ram_total_gb: f64,
    pub ram_free_gb: f64,
    /// Свободная видеопамять первой карты; `None` — карта не ответила.
    pub vram_free_gb: Option<f64>,
    /// Программы, которым тоже нужна видеокарта.
    pub gpu_programs: Vec<&'static str>,
    pub arma: bool,
}

/// Сервера моделей, с которыми Strata не поделит видеокарту.
const GPU_PROGRAMS: [(&str, &str); 5] = [
    ("llama-server.exe", "llama.cpp"),
    ("rustingstrata.exe", "RustingStrata"),
    ("qw-server.exe", "QuestWend"),
    ("bfmoe.exe", "bfmoe"),
    ("koboldcpp.exe", "KoboldCpp"),
];

fn gpu_programs(names: impl Iterator<Item = String>) -> (Vec<&'static str>, bool) {
    let (mut found, mut arma) = (Vec::new(), false);
    for name in names {
        let name = name.to_lowercase();
        arma |= name == "arma3_x64.exe" || name == "arma3.exe";
        // движки Strata: strata.exe, strata-nemochonk.exe… Само приложение карту не занимает
        let engine = name.starts_with("strata") && !name.starts_with("strata-desktop");
        let title = GPU_PROGRAMS
            .iter()
            .find(|(exe, _)| *exe == name)
            .map(|(_, title)| *title)
            .or(engine.then_some("Strata"));
        if let Some(t) = title.filter(|t| !found.contains(t)) {
            found.push(t);
        }
    }
    (found, arma)
}

impl Surroundings {
    /// Сведения не старше десяти секунд: карточка «Команда» спрашивает о них часто, а
    /// `nvidia-smi` — отдельная программа.
    pub fn now() -> Self {
        static LAST: Mutex<Option<(Instant, Surroundings)>> = Mutex::new(None);
        let Ok(mut last) = LAST.lock() else {
            return Self::default();
        };
        if let Some((at, s)) = &*last {
            if at.elapsed() < Duration::from_secs(10) {
                return s.clone();
            }
        }
        let ram = bflink_sys::ram();
        let (gpu_programs, arma) =
            gpu_programs(bflink_sys::processes().into_iter().map(|p| p.name));
        let s = Self {
            ram_total_gb: ram.total_gb,
            ram_free_gb: ram.free_gb,
            vram_free_gb: bflink_sys::gpus()
                .first()
                .and_then(|g| g.mem_free_mb)
                .map(|mb| mb / 1024.0),
            gpu_programs,
            arma,
        };
        *last = Some((Instant::now(), s.clone()));
        s
    }

    fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.arma {
            out.push(
                bflink_i18n::tr(
                    "Запущена Arma 3: Strata займёт почти всю видеопамять, и обе программы будут \
                 тормозить. Сначала закройте игру.",
                )
                .to_string(),
            );
        }
        if !self.gpu_programs.is_empty() {
            out.push(bflink_i18n::trs(format!(
                "Видеокарту уже использует другой сервер моделей: {}. Остановите его, иначе Strata \
                 может не загрузиться.",
                self.gpu_programs.join(", ")
            )));
        }
        if let Some(gb) = self.vram_free_gb.filter(|gb| *gb < 6.0) {
            out.push(bflink_i18n::trs(format!(
                "Свободно только {gb:.1} ГБ видеопамяти: на карте поместится меньше экспертов, и \
                 ответы будут медленнее."
            )));
        }
        if self.ram_total_gb > 0.0 && self.ram_free_gb < 8.0 {
            out.push(bflink_i18n::trs(format!(
                "Свободно только {:.1} ГБ оперативной памяти: Strata будет чаще читать модель с \
                 диска. Закройте лишние программы.",
                self.ram_free_gb
            )));
        }
        out
    }
}

pub fn warnings(l: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let Some(pack) = selected(l, pc) else {
        return Vec::new();
    };
    let home = bflink_core::paths::home_dir();
    if Managed::of_engine(ENGINE, home).running().is_some() {
        // видеокарту и память занимает сама запущенная модель
        return Vec::new();
    }
    let around = Surroundings::now();
    let mut out = Vec::new();
    if pack.slow_for_agent(around.ram_total_gb) {
        out.push(slow_note(&pack));
    }
    out.extend(around.warnings());
    out.push(
        bflink_i18n::tr(
            "Первые 1–3 минуты, пока модель загружается, ПК может отвечать медленно. Модель \
         закроется вместе с BlackFox Link.",
        )
        .into(),
    );
    out
}

fn slow_note(pack: &Pack) -> String {
    bflink_i18n::trs(format!(
        "Модель на {:.0} ГБ намного больше памяти этого ПК: части читаются с диска, это около 2–3 \
         токенов в секунду. Для агента BF-Code слишком медленно — возьмите модель меньше.",
        pack.size_bytes as f64 / (1u64 << 30) as f64
    ))
}

// ---------------------------------------------------------------- запуск и остановка

fn random_hex() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Настроенный порт, а если он занят — любой свободный.
fn pick_port(wanted: u16) -> io::Result<u16> {
    if bflink_sys::port_free("127.0.0.1", wanted) {
        return Ok(wanted);
    }
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port())
}

fn folder(home: &Path) -> PathBuf {
    home.join("strata")
}

/// Файлы готовности прежних запусков: после принудительной остановки сервер их не убирает.
fn clear_ready_files(home: &Path) {
    let Ok(entries) = std::fs::read_dir(folder(home)) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("ready-") && name.ends_with(".json") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn spec(l: &LaunchConfig, pc: &PcConfig, ready: &Path, key: &str, owner: String) -> Spec {
    let mut cmd = build_cmd(l, pc);
    cmd.extend(
        [
            "--ready-file",
            &ready.to_string_lossy(),
            "--shutdown-timeout",
            &SHUTDOWN_SECS.to_string(),
            // stdin — канал владельца: его закрытие просит сервер завершиться
            "--owner-fd",
            "0",
        ]
        .map(str::to_string),
    );
    Spec {
        cmd,
        cwd: selected(l, pc).and_then(|p| p.control),
        env: vec![
            ("STRATA_API_KEY", key.to_string()),
            ("STRATA_OWNER_ATTEST_KEY", owner),
            // за другими копиями Strata следит её приложение, здесь ими управляет владелец
            ("STRATA_NO_ACQUIRE", "1".into()),
            ("PYTHONUTF8", "1".into()),
            ("PYTHONNOUSERSITE", "1".into()),
        ],
        // чужое окружение Python подменило бы библиотеки встроенного
        env_remove: &["PYTHONHOME", "PYTHONPATH"],
        hold_stdin: true,
    }
}

pub fn start(l: &LaunchConfig, pc: &PcConfig, home: &Path) -> io::Result<u32> {
    let managed = Managed::of_engine(ENGINE, home.into());
    if managed.running().is_some() {
        return Err(io::Error::other(bflink_i18n::tr(
            "уже запущено — сначала остановите",
        )));
    }
    std::fs::create_dir_all(folder(home))?;
    clear_ready_files(home);
    let mut pc = pc.clone();
    pc.server_port = pick_port(pc.server_port)?;
    let (key, owner) = (random_hex()?, random_hex()?);
    let ready = folder(home).join(format!("ready-{}.json", &random_hex()?[..12]));
    let pid = managed.start_spec(&spec(l, &pc, &ready, &key, owner))?;
    let run = Run {
        pid,
        port: pc.server_port,
        key,
    };
    if let Err(e) = run.save(home) {
        // без ключа модель никому не ответит
        let _ = managed.stop();
        return Err(e);
    }
    Ok(pid)
}

/// Останавливает только Strata, запущенную этой программой (по PID-файлу).
///
/// Обычно достаточно закрыть stdin. Если Strata запустил другой экземпляр Link, его stdin нам
/// недоступен: тогда просим сервер освободить видеокарту и завершаем его вместе с потомками.
pub fn stop(home: &Path) -> io::Result<bool> {
    // сервер доделывает начатый ответ и освобождает видеокарту; дольше не ждём
    stop_within(home, Duration::from_secs(u64::from(SHUTDOWN_SECS) + 15))
}

pub fn stop_within(home: &Path, grace: Duration) -> io::Result<bool> {
    let managed = Managed::of_engine(ENGINE, home.into()).with_grace(grace);
    if let Some(r) = managed.running().filter(|r| !holds_stdin(r.pid)) {
        if let Some(run) = our_run(home, &r) {
            let limit = Duration::from_secs(10);
            let _ = core::request(run.port, "POST", "/unload?wait=5", Some(&run.key), limit);
        }
        // владелец мог только что закрыться — тогда сервер уже завершается сам
        managed.wait_exit(Duration::from_secs(5));
    }
    let stopped = managed.stop()?;
    Run::clear(home);
    clear_ready_files(home);
    Ok(stopped)
}

/// Запись о запуске, если она относится к этому процессу.
fn our_run(home: &Path, r: &Running) -> Option<Run> {
    Run::load(home).filter(|run| run.pid == r.pid)
}

fn control(home: &Path, path: &str, limit: Duration) -> Result<(u16, Value), String> {
    let run = Managed::of_engine(ENGINE, home.into())
        .running()
        .and_then(|r| our_run(home, &r))
        .ok_or(bflink_i18n::tr("Strata запущена не этой программой."))?;
    let (code, body) = core::request(run.port, "POST", path, Some(&run.key), limit)
        .map_err(|e| bflink_i18n::trs(format!("Strata не ответила: {e}")))?;
    Ok((code, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

fn refusal(code: u16, body: &Value) -> String {
    let why = body["error"]["message"].as_str().unwrap_or("");
    format!("Strata: HTTP {code} {why}").trim_end().to_string()
}

/// Освобождает видеокарту, сервер остаётся: следующий запрос загрузит модель снова.
pub fn unload(home: &Path) -> Result<String, String> {
    match control(home, "/unload?wait=20", Duration::from_secs(40))? {
        (200, _) => Ok(bflink_i18n::tr("Модель выгружена, видеокарта свободна.").into()),
        (409, _) => Err(bflink_i18n::tr(
            "Strata отвечает на запрос — дождитесь конца или остановите его.",
        )
        .into()),
        (code, body) => Err(refusal(code, &body)),
    }
}

pub fn load(home: &Path) -> Result<String, String> {
    match control(home, "/load", Duration::from_secs(600))? {
        (200, _) => Ok(bflink_i18n::tr("Модель загружена.").into()),
        (code, body) => Err(refusal(code, &body)),
    }
}

// ---------------------------------------------------------------- что с ней сейчас

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// Модель загружается; порт ещё закрыт, поэтому шаг берётся из лога.
    Loading(String),
    Ready,
    /// Отвечает на запрос, скорость — если уже известна.
    Busy(Option<f64>),
    /// Видеокарта свободна, модель загрузится с первым запросом.
    Unloaded,
    /// Сервер закрыт ключом, которого у нас нет.
    KeyRequired,
}

/// Работающая Strata: своя или чужая.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub port: u16,
    /// Запущена этой программой.
    pub ours: bool,
    /// Это общий шлюз приложения Strata, а не сервер одной модели.
    pub gateway: bool,
    pub state: State,
    pub model: String,
    pub ctx: u32,
    pub images: bool,
}

impl Live {
    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn status(&self) -> EngineStatus {
        let (health, detail) = match &self.state {
            State::Loading(step) => (Health::Loading, step.clone()),
            State::Ready => (Health::Ready, bflink_i18n::tr("готова отвечать").into()),
            State::Busy(None) => (Health::Ready, bflink_i18n::tr("отвечает на запрос").into()),
            State::Busy(Some(v)) => (
                Health::Ready,
                bflink_i18n::trs(format!("отвечает на запрос, {v:.0} ток/с")),
            ),
            State::Unloaded => (
                Health::Ready,
                bflink_i18n::tr("модель выгружена, загрузится с первым запросом").into(),
            ),
            State::KeyRequired => (
                Health::Down,
                bflink_i18n::tr("сервер закрыт ключом: введите его ниже").into(),
            ),
        };
        EngineStatus {
            installed: true,
            detail,
            health,
            models: if self.model.is_empty() {
                Vec::new()
            } else {
                vec![self.model.clone()]
            },
        }
    }
}

/// Шаг загрузки по логу сервера.
pub fn progress(log: &str) -> String {
    const STEPS: [(&str, &str); 6] = [
        ("almost ready", "почти готово"),
        (
            "filling the GPU's expert cache",
            "заполняет видеопамять экспертами",
        ),
        (
            "experts into RAM",
            "читает экспертов в память — ПК может отвечать медленно",
        ),
        ("reading the model's weights", "читает веса модели"),
        ("loading the vision encoder", "загружает модуль зрения"),
        ("loading the model", "загружает модель"),
    ];
    log.lines()
        .rev()
        .find_map(|line| STEPS.iter().find(|(mark, _)| line.contains(mark)))
        .map_or(bflink_i18n::tr("запускается"), |(_, text)| {
            bflink_i18n::tr(text)
        })
        .to_string()
}

/// Файл готовности из команды запуска: сервер пишет его, когда открыл порт.
fn is_ready(r: &Running) -> bool {
    let path = r
        .cmd
        .iter()
        .position(|a| a == "--ready-file")
        .and_then(|at| r.cmd.get(at + 1));
    match path.map(std::fs::read_to_string) {
        Some(Ok(text)) => serde_json::from_str::<Value>(&text).is_ok_and(|v| {
            v["schema_version"] == 1 && v["bound_port"].as_u64() == r.port().map(u64::from)
        }),
        Some(Err(_)) => false,
        None => true,
    }
}

/// Состояние отвечающего сервера. `key` — если он у нас есть.
fn answering(port: u16, ours: bool, key: Option<&str>) -> Option<Live> {
    let info = core::probe(port, POLL)?;
    let status = || core::request(port, "GET", "/status", key, POLL).ok();
    let state = if info.key_required && key.is_none() {
        State::KeyRequired
    } else {
        match status() {
            Some((401 | 403, _)) => State::KeyRequired,
            _ if !info.loaded => State::Unloaded,
            Some((200, body)) => {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if v["busy"] == true {
                    State::Busy(v["tokens_per_s"].as_f64().filter(|v| *v > 0.0))
                } else {
                    State::Ready
                }
            }
            _ => State::Ready,
        }
    };
    Some(Live {
        port,
        ours,
        gateway: false,
        state,
        model: info.model,
        ctx: info.ctx,
        images: info.images,
    })
}

/// Общий шлюз приложения Strata: он сам знает ключ загруженной модели.
fn gateway(port: u16, key: Option<&str>) -> Option<Live> {
    let (code, body) = core::request(port, "GET", "/api/health", None, POLL).ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    if code != 200 || v["ok"] != true || !v["uptimeSec"].is_number() {
        return None;
    }
    let (code, body) = core::request(port, "GET", "/v1/models", key, POLL).ok()?;
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let model = v["data"][0]["id"].as_str().unwrap_or("").to_string();
    Some(Live {
        port,
        ours: false,
        gateway: true,
        state: match code {
            401 | 403 => State::KeyRequired,
            _ if model.is_empty() => State::Unloaded,
            _ => State::Ready,
        },
        ctx: v["data"][0]["context_length"].as_u64().unwrap_or(0) as u32,
        model,
        images: false,
    })
}

/// Следит за Strata между опросами: своя известна по PID-файлу, чужую ищет по её портам.
#[derive(Default)]
pub struct Watch {
    port: Option<u16>,
    scanned: Option<Instant>,
}

impl Watch {
    /// `ports` — где искать чужую; `key` — ключ, сохранённый для адреса.
    pub fn check(
        &mut self,
        home: &Path,
        running: Option<&Running>,
        ports: &[u16],
        key: impl Fn(&str) -> Option<String>,
    ) -> Option<Live> {
        if let Some(r) = running.filter(|r| r.name == ENGINE) {
            let port = r.port()?;
            let loading = |step| Live {
                port,
                ours: true,
                gateway: false,
                state: State::Loading(step),
                model: String::new(),
                ctx: 0,
                images: false,
            };
            let managed = Managed::of_engine(ENGINE, home.into());
            if !is_ready(r) {
                return Some(loading(progress(&managed.log_tail(60))));
            }
            let own_key = our_run(home, r).map(|run| run.key);
            return Some(
                answering(port, true, own_key.as_deref())
                    .unwrap_or_else(|| loading(bflink_i18n::tr("сервер пока не отвечает").into())),
            );
        }
        let base = |port: u16| format!("http://127.0.0.1:{port}");
        if let Some(port) = self.port {
            if let Some(live) = answering(port, false, key(&base(port)).as_deref()) {
                return Some(self.or_gateway(live, &key));
            }
            self.port = None;
            self.scanned = None;
        }
        if self.scanned.is_some_and(|t| t.elapsed() < SCAN_EVERY) {
            return None;
        }
        self.port = scan(ports);
        match self.port {
            Some(port) => answering(port, false, key(&base(port)).as_deref())
                .map(|live| self.or_gateway(live, &key)),
            None => {
                self.scanned = Some(Instant::now());
                None
            }
        }
    }

    /// Приложение Strata запускает модель со случайным ключом, который знает только оно. Зато
    /// модель отдаёт его шлюз: открыто или по ключу, который владелец задал сам.
    fn or_gateway(&self, live: Live, key: &impl Fn(&str) -> Option<String>) -> Live {
        if live.state != State::KeyRequired || !APP_PORTS.contains(&live.port) {
            return live;
        }
        let key = key(&format!("http://127.0.0.1:{GATEWAY_PORT}"));
        gateway(GATEWAY_PORT, key.as_deref())
            .filter(|g| g.state != State::Unloaded)
            .unwrap_or(live)
    }
}

/// Порты, на которых бывает Strata: настроенный, обычный 8080 и порты её приложения.
pub fn usual_ports(configured: u16) -> Vec<u16> {
    let mut ports = vec![configured, 8080];
    ports.extend(APP_PORTS);
    ports.dedup();
    ports
}

/// Первый из портов, где отвечает Strata. Порты проверяются одновременно: закрытый Windows
/// держит до истечения срока.
fn scan(ports: &[u16]) -> Option<u16> {
    std::thread::scope(|s| {
        let jobs: Vec<_> = ports
            .iter()
            .map(|&port| s.spawn(move || core::probe(port, POLL).map(|_| port)))
            .collect();
        jobs.into_iter()
            .filter_map(|j| j.join().ok().flatten())
            .next()
    })
}

// ---------------------------------------------------------------- почему завершилась

/// Причина завершения по коду выхода и логу. Строка из лога Strata — на английском, как есть.
pub fn explain_exit(code: Option<i32>, log: &str) -> String {
    let last = log
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.contains("error:") || l.contains("Error:"))
        .or_else(|| {
            log.lines()
                .rev()
                .map(str::trim)
                .find(|l| l.starts_with("[strata]") && !l.contains("stopp"))
        })
        .map(|l| l.rsplit_once("error: ").map_or(l, |(_, tail)| tail))
        .unwrap_or("");
    let what = match code {
        Some(0) => bflink_i18n::tr("Strata завершилась сама, без ошибки."),
        Some(2) => bflink_i18n::tr(
            "Strata не приняла настройки запуска: занят порт, нет файла или неверный параметр.",
        ),
        Some(6) => bflink_i18n::tr(
            "Strata не смогла записать файл готовности — проверьте свободное место на диске.",
        ),
        Some(8) => bflink_i18n::tr(
            "Strata закрылась, не доделав начатый ответ: время на завершение вышло.",
        ),
        _ => bflink_i18n::tr("Strata завершилась с ошибкой."),
    };
    if last.is_empty() || code == Some(0) {
        what.to_string()
    } else {
        format!("{what} {last}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{set, Val};
    use serde_json::json;
    use std::fs;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Папка Strata с одной моделью; возвращает настройки, указывающие на неё.
    fn setup() -> (tempfile::TempDir, LaunchConfig, PcConfig) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&core::python(&root.join("control")), "");
        write(&core::server_py(&root.join("control")), "");
        write(&root.join("tok/vocab.json"), "{}");
        write(&root.join("m.gguf"), "x");
        write(
            &root.join("strata-tiny.json"),
            &json!({"exe": "component:strata-engine", "cwd": root.join("control"),
                    "tokenizer": root.join("tok"), "args": ["--native", root.join("m.gguf")]})
            .to_string(),
        );
        let (mut l, mut pc) = (LaunchConfig::default(), PcConfig::default());
        l.engine = ENGINE.into();
        l.extra = "--чужой-ключ".into();
        pc.engine_paths
            .insert(ENGINE.into(), root.to_string_lossy().into_owned());
        set(&mut l, &mut pc, "strata_pack", Val::Text("tiny".into()));
        (tmp, l, pc)
    }

    #[test]
    fn command_is_loopback_only_and_keeps_secrets_in_the_environment() {
        let (tmp, mut l, mut pc) = setup();
        assert!(problems(&l, &pc).is_empty(), "{:?}", problems(&l, &pc));
        pc.server_host = "0.0.0.0".into();
        set(&mut l, &mut pc, "strata_idle_s", Val::Int(900));
        let ready = tmp.path().join("ready-1.json");
        let s = spec(&l, &pc, &ready, "KEY", "OWNER".into());
        let text = s.cmd.join(" ");
        assert!(
            s.cmd[0].ends_with("python.exe") || s.cmd[0].ends_with("python3"),
            "{text}"
        );
        assert!(
            text.contains("-m serve.server --engine strata --config"),
            "{text}"
        );
        assert!(
            text.contains("--host 127.0.0.1 --port 8080 --idle-unload 900"),
            "{text}"
        );
        assert!(
            text.contains("--shutdown-timeout 30 --owner-fd 0"),
            "{text}"
        );
        assert!(
            !text.contains("--min-free-vram-mib") && !text.contains("чужой"),
            "{text}"
        );
        assert!(!text.contains("KEY") && !text.contains("OWNER") && !text.contains("0.0.0.0"));
        assert_eq!(s.cwd, Some(tmp.path().join("control")));
        assert!(s.hold_stdin && s.env.contains(&("STRATA_API_KEY", "KEY".into())));
        // показанную команду можно выполнить руками: без канала владельца она не требует ключей
        assert!(!build_cmd(&l, &pc).join(" ").contains("--owner-fd"));
    }

    #[test]
    fn problems_name_the_cause() {
        let (tmp, mut l, mut pc) = setup();
        fs::remove_file(tmp.path().join("m.gguf")).unwrap();
        assert!(problems(&l, &pc)[0].contains("m.gguf"));
        set(&mut l, &mut pc, "strata_pack", Val::Text("другая".into()));
        assert!(problems(&l, &pc)[0].contains("больше нет"));
        set(&mut l, &mut pc, "strata_pack", Val::Text(String::new()));
        assert!(problems(&l, &pc)[0].contains("Не выбрана"));
    }

    #[test]
    fn warns_about_programs_that_need_the_card() {
        let names = [
            "Arma3_x64.exe",
            "strata-desktop.exe",
            "llama-server.exe",
            "strata.exe",
            "strata-nemochonk.exe",
        ];
        let (programs, arma) = gpu_programs(names.iter().map(|s| s.to_string()));
        assert!(arma);
        assert_eq!(programs, ["llama.cpp", "Strata"]);
        let busy = Surroundings {
            ram_total_gb: 32.0,
            ram_free_gb: 3.0,
            vram_free_gb: Some(2.0),
            gpu_programs: programs,
            arma,
        };
        assert_eq!(busy.warnings().len(), 4);
        let free = Surroundings {
            ram_total_gb: 32.0,
            ram_free_gb: 20.0,
            vram_free_gb: Some(11.0),
            ..Surroundings::default()
        };
        assert!(free.warnings().is_empty());
    }

    #[test]
    fn progress_follows_the_last_known_step() {
        assert_eq!(progress(""), "запускается");
        let log = "loading the model (the first start takes a minute or two) ...\n\
                   [strata] starting the engine: reading the model's weights ...\n\
                   [strata] still starting (25 s) - please wait ...\n";
        assert_eq!(progress(log), "читает веса модели");
        let log = format!("{log}[strata] filling the GPU's expert cache (693 experts) ...\n");
        assert_eq!(progress(&log), "заполняет видеопамять экспертами");
    }

    #[test]
    fn exit_codes_are_explained() {
        let log = "usage: server.py [-h]\nserver.py: error: --port 8080 is in use\n";
        let text = explain_exit(Some(2), log);
        assert!(
            text.contains("не приняла") && text.ends_with("--port 8080 is in use"),
            "{text}"
        );
        assert!(!explain_exit(Some(0), "[strata] stopped").contains("[strata]"));
        assert!(explain_exit(Some(1), "[strata] config is broken").ends_with("config is broken"));
        assert!(explain_exit(None, "").contains("с ошибкой"));
    }
}
