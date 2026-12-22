//! Фоновая работа: постоянный опрос и разовые задачи. Интерфейс получает только сообщения.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bflink_code::providers::local_key;
use bflink_core::{paths, Snapshot, TerminalConfig};
use bflink_engines::chat::{Piece, Summary};
use bflink_engines::llama::Flags;
use bflink_engines::params::{BFMOE, LLAMA};
use bflink_engines::ready::ReadyGate;
use bflink_engines::runtimes;
use bflink_engines::server::{running_any, Running};
use bflink_engines::strata::{self, Live, Watch};
use bflink_engines::tune::ModelFacts;
use bflink_engines::{detect_all, EngineStatus, Health};
use bflink_gguf::GgufInfo;
use bflink_hf::{HfFile, HfModel, Progress};
use bflink_net::{AgentClient, AgentError, AgentStatus, Latency};
use bflink_setup::Check;
use eframe::egui;

use crate::views::server::Outcome;

#[derive(Debug, Clone)]
pub enum MachineState {
    /// Нет кода машины или машина не знает этот ПК: нужно сопряжение (`bf-agent --pair`).
    NeedPairing,
    Offline,
    Error(String),
    Online(Box<AgentStatus>, f64),
}

#[derive(Debug, Clone)]
pub struct EngineRow {
    /// Id движка; `external` — на настроенном порту отвечает неизвестный нам сервер.
    pub id: &'static str,
    pub title: String,
    pub endpoint: String,
    /// Главный сервер этого ПК: тот, который запустил Link, а если его нет — тот, кто отвечает
    /// на настроенном порту. С ним работают чат и BF-Code.
    pub main: bool,
    pub status: EngineStatus,
}

impl EngineRow {
    /// Подпись для человека: «Strata · модель».
    pub fn label(&self) -> String {
        // Ollama и LM Studio перечисляют все скачанные модели — какая отвечает, неизвестно
        let [model] = self.status.models.as_slice() else {
            return self.title.clone();
        };
        let name = model.rsplit(['/', '\\']).next().unwrap_or(model);
        format!("{} · {name}", self.title)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Poll {
    /// Когда начат опрос.
    pub taken: Option<Instant>,
    /// Сервер модели, запущенный терминалом.
    pub server: Option<Running>,
    /// Работающая Strata, своя или чужая.
    pub strata: Option<Live>,
    pub pc: Snapshot,
    pub engines: Vec<EngineRow>,
    /// `(id машины, состояние)`.
    pub machines: Vec<(String, MachineState)>,
    /// Программы других движков: `(id, путь)`; `None` — не найдена.
    pub runtimes: Vec<(String, Option<PathBuf>)>,
}

impl Poll {
    pub fn main(&self) -> Option<&EngineRow> {
        self.engines.iter().find(|e| e.main)
    }
}

#[derive(Debug, Clone)]
pub struct ModelRow {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub info: Option<GgufInfo>,
    /// Сведения для наборов и автоподбора (в т. ч. возьмётся ли bfmoe).
    pub facts: Option<ModelFacts>,
}

pub struct LinkReport {
    pub latency: Latency,
    pub up_mbit: Result<f64, String>,
    pub down_mbit: Result<f64, String>,
}

pub enum Msg {
    Poll(Poll),
    Checks(Vec<Check>),
    /// Поиск машины по коду: адрес или почему не нашлась.
    Located(Result<String, String>),
    /// Итог сопряжения: выданное право или ошибка.
    Paired(Result<String, String>),
    /// Итог действия на машине (RPC, порт): id машины и текст или ошибка.
    Action(String, Result<String, String>),
    Link(String, LinkReport),
    Models(Vec<ModelRow>),
    /// Папки моделей EXL3.
    Exl3(Vec<bflink_engines::exl3::Exl3Model>),
    /// Модели, подготовленные в Strata.
    Strata(Vec<bflink_core::strata::Pack>),
    HfModels(Result<Vec<HfModel>, String>),
    HfFiles(String, Result<Vec<HfFile>, String>),
    HfProgress(String, Progress),
    HfDone(Result<PathBuf, String>),
    Server(Outcome),
    ChatPiece(Piece),
    ChatDone(Result<Summary, String>),
    /// Ключи `llama-server` из папки (`--help`).
    LlamaFlags(String, Option<Flags>),
    /// Карточка «Команда», посчитанная в фоне: ключ настроек, ошибки, пометки, команда.
    Command(String, Vec<String>, Vec<String>, String),
    /// BFCode: строка хода (совместимость).
    #[allow(dead_code)]
    CodeLine(String),
    /// BFCode ждёт подтверждения записи или запуска тестов.
    CodeAsk(crate::views::code::Ask),
    /// BFCode закончил задачу: итог или ошибка (совместимость).
    #[allow(dead_code)]
    CodeDone(Result<String, String>),
    /// BFCode v2: событие потока/инструмента в конкретной сессии.
    CodeEvent(String, bflink_code::agent::AgentEvent),
    /// BFCode v2: завершение хода в конкретной сессии.
    CodeTurnDone(String, Result<bflink_code::agent::AgentOutcome, String>),
    /// BFCode v2: снимок встроенного браузера.
    CodeBrowser(Result<bflink_code::automation::BrowserSnapshot, String>),
    /// BFCode v2: список инструментов MCP-сервера.
    CodeMcpTools(String, Result<Vec<bflink_code::extensibility::McpToolInfo>, String>),
    /// BFCode v2: вывод команды из вкладки терминала.
    CodeTerminalOut(usize, String),
    /// BFCode v2: статус отслеживаемого PR.
    CodePrStatus(String, Result<bflink_code::git_ops::PrInfo, String>),
}

#[derive(Clone)]
pub struct Tx {
    pub tx: Sender<Msg>,
    pub ctx: egui::Context,
}

impl Tx {
    pub fn send(&self, msg: Msg) {
        if self.tx.send(msg).is_ok() {
            self.ctx.request_repaint();
        }
    }

    /// Разовая задача в своём потоке.
    pub fn spawn(&self, task: impl FnOnce(&Tx) + Send + 'static) {
        let tx = self.clone();
        std::thread::spawn(move || task(&tx));
    }
}

fn machine_state(m: &bflink_core::Machine) -> MachineState {
    if m.needs_pairing() {
        return MachineState::NeedPairing;
    }
    match AgentClient::for_machine(m).status_timed() {
        Ok((s, ms)) => MachineState::Online(Box::new(s), ms),
        Err(AgentError::Offline(_)) => MachineState::Offline,
        Err(AgentError::Pairing(_)) => MachineState::NeedPairing,
        Err(e) => MachineState::Error(e.to_string()),
    }
}

/// Id и название движка сервера, запущенного этой программой.
fn engine_of(r: &Running) -> (&'static str, &'static str) {
    match runtimes::get(r.name) {
        Some(r) => (r.id, r.title),
        None if r.name == BFMOE => (BFMOE, "bfmoe"),
        None => (LLAMA, "llama.cpp"),
    }
}

/// Движки этого ПК с их состоянием. На настроенном порту может отвечать не только llama.cpp:
/// строка подписывается тем, кто там на самом деле.
fn engine_rows(
    cfg: &TerminalConfig,
    server: Option<&Running>,
    live: Option<&Live>,
    gate: &mut ReadyGate,
) -> Vec<EngineRow> {
    let ours = server.filter(|r| r.name != strata::ENGINE);
    let mut cfg = cfg.clone();
    if let Some(port) = ours.and_then(Running::port) {
        // порт в настройках могли сменить уже после запуска
        cfg.pc.server_port = port;
    }
    let port = cfg.pc.server_port;
    let strata_is_main = live.is_some_and(|s| s.ours || (ours.is_none() && s.port == port));
    let mut rows = Vec::new();
    if let Some(s) = live {
        rows.push(EngineRow {
            id: strata::ENGINE,
            title: "Strata".into(),
            endpoint: s.base(),
            main: strata_is_main,
            status: s.status(),
        });
    }
    for e in detect_all(&cfg) {
        let endpoint = e.endpoint();
        if live.is_some_and(|s| s.base() == endpoint) {
            continue;
        }
        let mut status = e.status();
        let own_port = e.distributed();
        let (mut id, mut title) = (e.id(), e.title().to_string());
        if own_port {
            // свой сервер считается готовым только после пробного ответа
            gate.check(ours.map(|r| r.pid), &mut status, &endpoint);
            if let Some(r) = ours {
                let (engine, name) = engine_of(r);
                (id, title) = (engine, name.into());
            } else if status.health != Health::Down {
                id = "external";
                title = bflink_i18n::trs(format!("Сервер на порту {port}"));
            }
        }
        rows.push(EngineRow {
            id,
            title,
            endpoint,
            main: own_port && !strata_is_main,
            status,
        });
    }
    rows
}

/// Опрашивает каждые 3 с или по сигналу `wake`.
pub fn start_polling(tx: Tx, cfg: Arc<Mutex<TerminalConfig>>, wake: Receiver<()>) {
    std::thread::spawn(move || {
        let mut sampler = bflink_sys::Sampler::default();
        let mut gate = ReadyGate::default();
        let mut watch = Watch::default();
        loop {
            let cfg = cfg.lock().map(|c| c.clone()).unwrap_or_default();
            let taken = Some(Instant::now());
            let home = paths::home_dir();
            let server = running_any(&home);
            let ports = strata::usual_ports(cfg.pc.server_port);
            let live = watch.check(&home, server.as_ref(), &ports, local_key);
            let pc = sampler.snapshot();
            let engines = engine_rows(&cfg, server.as_ref(), live.as_ref(), &mut gate);
            let machines = std::thread::scope(|s| {
                let jobs: Vec<_> = cfg
                    .machines
                    .iter()
                    .map(|m| (m.id.clone(), s.spawn(move || machine_state(m))))
                    .collect();
                jobs.into_iter()
                    .map(|(id, j)| (id, j.join().unwrap_or(MachineState::Offline)))
                    .collect()
            });
            let runtimes = runtimes::ALL
                .iter()
                .map(|r| (r.id.to_string(), runtimes::find(r.id, &cfg.pc)))
                .collect();
            tx.send(Msg::Poll(Poll {
                taken,
                server,
                strata: live,
                pc,
                engines,
                machines,
                runtimes,
            }));
            match wake.recv_timeout(Duration::from_secs(3)) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                _ => while wake.try_recv().is_ok() {},
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bflink_engines::strata::State;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn free_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    /// Сервер, который на любой запрос отдаёт список из одной модели. Запрос читается до конца:
    /// если закрыть соединение с непрочитанным телом, клиент получит обрыв вместо ответа.
    fn model_server(id: &'static str) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let (mut request, mut chunk) = (Vec::new(), [0u8; 4096]);
                while !request.ends_with(b"}")
                    && !(request.starts_with(b"GET") && request.ends_with(b"\r\n\r\n"))
                {
                    match s.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&chunk[..n]),
                    }
                }
                let body = format!(r#"{{"data":[{{"id":"{id}"}}],"choices":[{{}}]}}"#);
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        port
    }

    /// Настройки, где ни один внешний движок не отвечает.
    fn config(port: u16) -> TerminalConfig {
        let mut cfg = TerminalConfig::default();
        cfg.pc.server_port = port;
        cfg.external.ollama_url = format!("http://127.0.0.1:{}", free_port());
        cfg.external.lmstudio_url = format!("http://127.0.0.1:{}", free_port());
        cfg
    }

    fn running(name: &'static str, port: u16) -> Running {
        Running {
            name,
            pid: 1,
            started_at: 0.0,
            cmd: vec!["x".into(), "--port".into(), port.to_string()],
        }
    }

    fn live(port: u16, ours: bool) -> Live {
        Live {
            port,
            ours,
            gateway: false,
            state: State::Ready,
            model: "big".into(),
            ctx: 4096,
            images: false,
        }
    }

    fn rows(cfg: &TerminalConfig, server: Option<&Running>, live: Option<&Live>) -> Vec<EngineRow> {
        engine_rows(cfg, server, live, &mut ReadyGate::default())
    }

    fn main_of(rows: &[EngineRow]) -> &EngineRow {
        let main: Vec<_> = rows.iter().filter(|e| e.main).collect();
        assert_eq!(main.len(), 1, "{rows:?}");
        main[0]
    }

    #[test]
    fn server_on_the_port_is_named_after_its_engine() {
        let port = model_server(r"C:/models/qwen.gguf");
        let cfg = config(port);
        // чужой сервер: не llama.cpp, а просто сервер
        let all = rows(&cfg, None, None);
        assert_eq!(main_of(&all).id, "external");
        assert!(main_of(&all).label().ends_with(" · qwen.gguf"));
        // свой — по движку, и порт берётся из запуска, а не из настроек
        let all = rows(&config(free_port()), Some(&running("questwend", port)), None);
        let main = main_of(&all);
        assert_eq!((main.id, main.title.as_str()), ("questwend", "QuestWend"));
        assert_eq!(main.status.health, Health::Ready, "{}", main.status.detail);
        // никто не отвечает — строка об установленном llama.cpp
        let all = rows(&config(free_port()), None, None);
        assert_eq!((main_of(&all).id, main_of(&all).title.as_str()), ("llamacpp", "llama.cpp"));
    }

    #[test]
    fn our_strata_is_the_main_server_and_a_foreign_one_only_on_the_configured_port() {
        let port = model_server("other");
        let cfg = config(port);
        let mine = live(free_port(), true);
        let all = rows(&cfg, Some(&running("strata", mine.port)), Some(&mine));
        assert_eq!((main_of(&all).id, main_of(&all).label().as_str()), ("strata", "Strata · big"));
        assert!(all.iter().any(|e| e.id == "external" && !e.main));

        let elsewhere = live(free_port(), false);
        let all = rows(&cfg, None, Some(&elsewhere));
        assert_eq!(main_of(&all).id, "external");

        // на настроенном порту — чужая Strata: второй строки об этом же адресе нет
        let here = live(port, false);
        let all = rows(&cfg, None, Some(&here));
        assert_eq!(main_of(&all).id, "strata");
        assert_eq!(all.iter().filter(|e| e.endpoint == here.base()).count(), 1);
    }
}
