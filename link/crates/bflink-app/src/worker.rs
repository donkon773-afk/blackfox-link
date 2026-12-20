//! Фоновая работа: постоянный опрос и разовые задачи. Интерфейс получает только сообщения.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bflink_core::{paths, Snapshot, TerminalConfig};
use bflink_engines::chat::{Piece, Summary};
use bflink_engines::llama::Flags;
use bflink_engines::server::{running_any, Running};
use bflink_engines::tune::ModelFacts;
use bflink_engines::{detect_all, EngineStatus};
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
    pub title: &'static str,
    pub endpoint: String,
    pub distributed: bool,
    pub status: EngineStatus,
}

#[derive(Debug, Clone, Default)]
pub struct Poll {
    /// Когда начат опрос.
    pub taken: Option<Instant>,
    /// Сервер модели, запущенный терминалом (`llama-server`).
    pub server: Option<Running>,
    pub pc: Snapshot,
    pub engines: Vec<EngineRow>,
    /// `(id машины, состояние)`.
    pub machines: Vec<(String, MachineState)>,
    /// Программы других движков: `(id, путь)`; `None` — не найдена.
    pub runtimes: Vec<(String, Option<PathBuf>)>,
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

/// Опрашивает каждые 3 с или по сигналу `wake`.
pub fn start_polling(tx: Tx, cfg: Arc<Mutex<TerminalConfig>>, wake: Receiver<()>) {
    std::thread::spawn(move || {
        let mut sampler = bflink_sys::Sampler::default();
        // свой сервер считается готовым только после пробного ответа
        let mut gate = bflink_engines::ready::ReadyGate::default();
        loop {
            let cfg = cfg.lock().map(|c| c.clone()).unwrap_or_default();
            let taken = Some(Instant::now());
            let server = running_any(&paths::home_dir());
            let pc = sampler.snapshot();
            let engines = detect_all(&cfg)
                .iter()
                .map(|e| {
                    let mut status = e.status();
                    if e.distributed() {
                        gate.check(server.as_ref().map(|r| r.pid), &mut status, &e.endpoint());
                    }
                    EngineRow {
                        title: e.title(),
                        endpoint: e.endpoint(),
                        distributed: e.distributed(),
                        status,
                    }
                })
                .collect();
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
            let runtimes = bflink_engines::runtimes::ALL
                .iter()
                .map(|r| {
                    (
                        r.id.to_string(),
                        bflink_engines::runtimes::find(r.id, &cfg.pc),
                    )
                })
                .collect();
            tx.send(Msg::Poll(Poll {
                taken,
                server,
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
