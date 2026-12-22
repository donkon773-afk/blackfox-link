//! Запуск и остановка сервера модели на этом ПК: `llama-server`, `bfmoe` или другой движок.

use std::time::{Duration, Instant};

use bflink_core::paths;
use bflink_engines::diagnose::{server_exit, Fix};
use bflink_engines::launch::{self, command, distributed, flags_dir, problems};
use bflink_engines::llama::{detect_flags, RpcNode};
use bflink_engines::server::{exit_code, running_any, Managed};
use bflink_engines::strata;
use bflink_engines::Health;
use eframe::egui::{self, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, muted, pill, primary, section};
use crate::worker::Msg;

#[derive(Default)]
pub struct State {
    /// Идёт запуск или остановка: кнопки заблокированы.
    pub busy: bool,
    /// Машины, чей RPC не отвечает; ждём решения владельца.
    missing: Vec<String>,
    pub note: String,
    /// Исправления к `note`, которые применяются одной кнопкой.
    fixes: Vec<Fix>,
    /// Когда эта программа запустила сервер (опросы старше не считаются).
    pub started: Option<Instant>,
    stopping: bool,
    /// Движок и PID последнего запущенного сервера: если он упадёт, причину ищем в его логе, а не
    /// в логе того, что сейчас выбрано в настройках.
    ran: Option<(String, u32)>,
    /// Модель Strata выгружается или загружается; остановить сервер при этом можно.
    switching: bool,
}

/// Чей лог и PID-файл: по выбранному в настройках движку.
fn managed(engine: &str) -> Managed {
    Managed::of_engine(engine, paths::home_dir())
}

/// Что вышло из запуска.
pub enum Outcome {
    Started(u32),
    MissingRpc(Vec<String>),
    Stopped(bool),
    Failed(String),
    /// Процесс завершился сразу после запуска.
    Exited(u32),
    /// Модель Strata выгружена или загружена.
    Switched(Result<String, String>),
}

pub fn health(app: &App) -> Health {
    app.poll
        .main()
        .map_or(Health::Down, |e| e.status.health.clone())
}

/// `without_missing` — владелец согласился запустить без недоступных машин.
pub fn start(app: &mut App, without_missing: bool) {
    if app.server.busy {
        return;
    }
    app.server.note.clear();
    app.server.fixes.clear();
    app.server.missing.clear();
    let rpc = distributed(&app.cfg.launch.engine);
    let errors = problems(&app.cfg.launch, &app.cfg.pc);
    if !errors.is_empty() {
        app.server.note = errors.join(" ");
        return;
    }
    app.server.busy = true;
    let launch = app.cfg.launch.clone();
    let pc = app.cfg.pc.clone();
    let flags = app.llama_flags.clone();
    let nodes = if launch.use_rpc && rpc {
        crate::views::launch::nodes(app)
    } else {
        Vec::new()
    };
    app.server.ran = Some((launch.engine.clone(), 0));
    app.tx.spawn(move |tx| {
        let run = || -> Outcome {
            let managed = managed(&launch.engine);
            if running_any(&paths::home_dir()).is_some() {
                return Outcome::Failed(bflink_i18n::tr("Модель уже запущена.").into());
            }
            if launch.engine == strata::ENGINE {
                // порт она берёт сама: настроенный или, если он занят, любой свободный
                return started(&managed, strata::start(&launch, &pc, &paths::home_dir()));
            }
            if !bflink_sys::port_free(&pc.server_host, pc.server_port) {
                return Outcome::Failed(bflink_i18n::trs(format!(
                    "Порт {} занят: возможно, модель запущена не этой программой. \
                     Остановите её там, где запускали, или смените порт.",
                    pc.server_port
                )));
            }
            let (ready, missing): (Vec<_>, Vec<_>) = nodes.into_iter().partition(|(_, n)| {
                n.addr.rsplit_once(':').is_some_and(|(host, port)| {
                    port.parse().is_ok_and(|port| {
                        bflink_net::tcp_probe(host, port, Duration::from_millis(1500)).is_some()
                    })
                })
            });
            if !missing.is_empty() && !without_missing {
                return Outcome::MissingRpc(missing.into_iter().map(|(name, _)| name).collect());
            }
            let ready: Vec<RpcNode> = ready.into_iter().map(|(_, n)| n).collect();
            // ключи сборки llama.cpp ещё не прочитаны — спросим сейчас
            let flags = if rpc {
                flags.or_else(|| detect_flags(&flags_dir(&launch, &pc)))
            } else {
                None
            };
            let cmd = command(&launch, &pc, &ready, flags.as_ref());
            started(&managed, managed.start(&cmd))
        };
        tx.send(Msg::Server(run()));
    });
}

fn started(managed: &Managed, pid: std::io::Result<u32>) -> Outcome {
    let pid = match pid {
        Ok(pid) => pid,
        Err(e) => return Outcome::Failed(bflink_i18n::trs(format!("Не удалось запустить: {e}"))),
    };
    // неверные ключи или модель валят процесс сразу
    std::thread::sleep(Duration::from_millis(1500));
    if managed.running().is_none() {
        return Outcome::Exited(pid);
    }
    Outcome::Started(pid)
}

/// Выгрузить модель Strata с видеокарты или загрузить её снова.
fn switch(app: &mut App, task: fn(&std::path::Path) -> Result<String, String>) {
    app.server.switching = true;
    app.server.note.clear();
    app.tx
        .spawn(move |tx| tx.send(Msg::Server(Outcome::Switched(task(&paths::home_dir())))));
}

pub fn stop(app: &mut App) {
    if app.server.busy {
        return;
    }
    app.server.busy = true;
    app.server.stopping = true;
    // останавливается тот, кто запущен, а не тот, кто сейчас выбран в настройках
    let engine = app
        .poll
        .server
        .as_ref()
        .map_or_else(|| app.cfg.launch.engine.clone(), |r| r.name.to_string());
    app.tx.spawn(move |tx| {
        let outcome = match launch::stop(&engine, &paths::home_dir()) {
            Ok(stopped) => Outcome::Stopped(stopped),
            Err(e) => Outcome::Failed(bflink_i18n::trs(format!("Не удалось остановить: {e}"))),
        };
        tx.send(Msg::Server(outcome));
    });
}

pub fn on_outcome(app: &mut App, outcome: Outcome) {
    if let Outcome::Switched(result) = outcome {
        app.server.switching = false;
        match result {
            Ok(said) => app.log(said),
            // модель останавливали, пока она загружалась, — это не ошибка
            Err(e) if !app.server.stopping => {
                app.log(e.clone());
                app.server.note = e;
            }
            Err(_) => {}
        }
        app.refresh();
        return;
    }
    app.server.busy = false;
    match outcome {
        Outcome::Switched(_) => {}
        Outcome::Started(pid) => {
            app.server.started = Some(Instant::now());
            if let Some(ran) = &mut app.server.ran {
                ran.1 = pid;
            }
            app.log(bflink_i18n::trs(format!(
                "Сервер модели запущен, PID {pid}. Идёт загрузка модели."
            )));
        }
        Outcome::MissingRpc(names) => app.server.missing = names,
        Outcome::Stopped(stopped) => {
            app.server.started = None;
            app.log(if stopped {
                bflink_i18n::tr("Модель остановлена.")
            } else {
                bflink_i18n::tr("Останавливать было нечего.")
            });
        }
        Outcome::Exited(pid) => {
            if let Some(ran) = &mut app.server.ran {
                ran.1 = pid;
            }
            explain_exit(app, bflink_i18n::tr("сразу завершился"));
            app.server.stopping = false;
        }
        Outcome::Failed(e) => {
            app.log(e.clone());
            app.server.note = e;
            app.server.stopping = false;
        }
    }
    app.refresh();
}

/// Вызывается на каждый опрос: замечает, что сервер завершился сам.
pub fn on_poll(app: &mut App, taken: Instant, was_running: bool, is_running: bool) {
    if is_running {
        app.server.ran = app.poll.server.as_ref().map(|r| (r.name.to_string(), r.pid));
        return;
    }
    let started_before = app.server.started.is_some_and(|t| taken > t);
    if (was_running || started_before) && !app.server.stopping && !app.server.busy {
        explain_exit(app, bflink_i18n::tr("больше не работает"));
        app.server.started = None;
    }
    app.server.stopping = false;
}

/// Записка о завершившемся сервере: распознанная причина с исправлениями или хвост лога.
fn explain_exit(app: &mut App, what: &str) {
    let (engine, pid) = app
        .server
        .ran
        .clone()
        .unwrap_or_else(|| (app.cfg.launch.engine.clone(), 0));
    let log = managed(&engine).log_tail(200);
    if engine == strata::ENGINE {
        let why = strata::explain_exit(exit_code(pid), &log);
        // ключ завершившегося сервера больше не нужен
        let _ = strata::stop(&paths::home_dir());
        app.server.note = format!("{} {why}", bflink_i18n::trs(format!("Сервер модели {what}.")));
        app.server.fixes.clear();
        app.log(app.server.note.clone());
        return;
    }
    match server_exit(&log, &app.cfg.launch, &app.cfg.machines) {
        Some(d) => {
            app.server.note = bflink_i18n::trs(format!("Сервер модели {what}. {}", d.reason));
            app.server.fixes = d.fixes;
            app.log(bflink_i18n::trs(format!("Сервер модели {what}: {}", d.reason)));
        }
        None => {
            let lines: Vec<&str> = log.lines().collect();
            app.server.note = bflink_i18n::trs(format!(
                "Сервер модели {what} (завершился или остановлен не из этой программы):\n{}",
                lines[lines.len().saturating_sub(8)..].join("\n")
            ));
            app.server.fixes.clear();
            app.log(bflink_i18n::trs(format!(
                "Сервер модели {what}, подробности в логе на вкладке «Запуск»."
            )));
        }
    }
}

/// Применить исправление к настройкам, сохранить их и запустить заново.
fn apply_fix(app: &mut App, fix: Fix) {
    let said = fix.apply(&mut app.cfg.launch);
    app.save();
    app.log(said);
    start(app, false);
}

fn uptime(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

pub fn controls(app: &mut App, ui: &mut Ui) {
    let health = health(app);
    let ours = app.poll.server.clone();
    let port = app.cfg.pc.server_port;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, bflink_i18n::tr("Модель"));
            match (&ours, &health) {
                (Some(_), Health::Ready) => pill(ui, theme::OK, bflink_i18n::tr("готова к работе")),
                (Some(_), _) => pill(ui, theme::WARN, bflink_i18n::tr("загружается")),
                (None, Health::Ready) => pill(ui, theme::SIGNAL, bflink_i18n::tr("запущена не этой программой")),
                (None, Health::Loading) => pill(ui, theme::WARN, bflink_i18n::tr("чужой сервер загружается")),
                (None, Health::Down) => pill(ui, theme::TEXT3, bflink_i18n::tr("не запущена")),
            }
            if app.server.busy {
                crate::widgets::working(ui);
            }
        });
        if let Some(r) = &ours {
            muted(
                ui,
                bflink_i18n::trs(format!(
                    "{}, PID {}, порт {}, работает {}",
                    app.poll.main().map_or(r.name.to_string(), |e| e.label()),
                    r.pid,
                    r.port().unwrap_or(port),
                    uptime(r.uptime_secs())
                )),
            );
        }
        let live = app.poll.strata.clone().filter(|s| s.ours && ours.is_some());
        if let Some(s) = live.as_ref().filter(|s| s.state != strata::State::Ready) {
            muted(ui, s.status().detail);
        }
        let external = ours.is_none() && health != Health::Down;
        if external {
            muted(
                ui,
                bflink_i18n::trs(format!(
                    "На порту {port} уже отвечает сервер. Остановить его можно там, где запускали."
                )),
            );
        }
        ui.horizontal(|ui| {
            if ours.is_some() {
                if ui
                    .add_enabled(!app.server.busy, egui::Button::new(bflink_i18n::tr("■  Остановить")))
                    .clicked()
                {
                    stop(app);
                }
                if let Some(s) = &live {
                    strata_buttons(app, ui, s);
                }
            } else if primary(ui, !app.server.busy && !external, bflink_i18n::tr("Запустить")).clicked() {
                start(app, false);
            }
        });
        if !app.server.missing.is_empty() {
            ui.colored_label(
                theme::WARN,
                bflink_i18n::trs(format!(
                    "RPC-сервер не отвечает: {}. Запустите его на вкладке «Машины».",
                    app.server.missing.join(", ")
                )),
            );
            if ui.button(bflink_i18n::tr("Запустить без этих машин")).clicked() {
                start(app, true);
            }
        }
        if !app.server.note.is_empty() {
            ui.colored_label(theme::WARN, &app.server.note);
            let mut chosen = None;
            ui.horizontal_wrapped(|ui| {
                for &fix in &app.server.fixes {
                    if ui
                        .add_enabled(!app.server.busy, egui::Button::new(fix.label()))
                        .clicked()
                    {
                        chosen = Some(fix);
                    }
                }
            });
            if let Some(fix) = chosen {
                apply_fix(app, fix);
            }
        }
    });
}

/// Освободить видеокарту, не останавливая сервер, — например, на время игры.
fn strata_buttons(app: &mut App, ui: &mut Ui, s: &strata::Live) {
    let unloaded = s.state == strata::State::Unloaded;
    if matches!(s.state, strata::State::Loading(_) | strata::State::KeyRequired) {
        return;
    }
    let free = !app.server.busy && !app.server.switching;
    let (text, hint) = if unloaded {
        (
            bflink_i18n::tr("Загрузить"),
            bflink_i18n::tr("Загрузить модель на видеокарту сейчас, не дожидаясь первого запроса (1–3 минуты)."),
        )
    } else {
        (
            bflink_i18n::tr("Выгрузить модель"),
            bflink_i18n::tr("Освободить видеокарту и память. Сервер останется, следующий запрос загрузит модель снова."),
        )
    };
    let button = ui.add_enabled(free, egui::Button::new(text)).on_hover_text(hint);
    if button.clicked() {
        switch(app, if unloaded { strata::load } else { strata::unload });
    }
    if app.server.switching {
        crate::widgets::working(ui);
    }
}

/// Хвост лога сервера модели, читается только пока раскрыт.
pub fn log_card(ui: &mut Ui, engine: &str) {
    card(ui, |ui| {
        ui.collapsing(bflink_i18n::tr("Лог сервера модели"), |ui| {
            let text = managed(engine).log_tail(60);
            if text.is_empty() {
                muted(ui, bflink_i18n::tr("Лог пуст."));
            } else {
                ui.add(egui::Label::new(egui::RichText::new(text).monospace().small()).wrap());
            }
        });
    });
}
