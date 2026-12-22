//! Список машин и мастер добавления: пакет `bf-agent`, код и адрес, сопряжение, проверка.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use bflink_core::machine::OLD_AGENT_PORT;
use bflink_core::{Machine, AGENT_PORT};
use bflink_net::{identity, AgentClient, RpcStart};
use bflink_setup::{
    agent_exe, build_package, check, new_draft, problems, Check, Level, PackageParams,
};
use eframe::egui::{self, RichText, Ui};

use crate::app::{App, Tab};
use crate::icons::Icon;
use crate::theme;
use crate::views::overview::state_pill;
use crate::widgets::{
    card, dot, empty, header, muted, primary, quiet, reveal, section, skeleton, switch, toast,
    working, ToastKind,
};
use crate::worker::{MachineState, Msg};

/// Что человеку у машины нужно запустить для сопряжения.
const PAIR_HINT: &str =
    "На машине запустите pair_agent.bat из пакета (или «bf-agent --pair» от имени \
     администратора). Он покажет адрес и код машины и будет ждать запрос.";

pub struct Wizard {
    draft: Machine,
    package_path: String,
    package_note: String,
    checks: Vec<Check>,
    checking: bool,
    locating: bool,
    locate_note: String,
    pairing: bool,
    pair_note: Option<Result<String, String>>,
}

#[derive(Default)]
pub struct State {
    wizard: Option<Wizard>,
    confirm_remove: Option<String>,
    /// Код этого ПК (или почему его нет); читается один раз.
    my_code: Option<Result<String, String>>,
    /// Последнее действие на каждой машине (по id): идёт или чем закончилось.
    actions: HashMap<String, Act>,
}

/// Действие на машине, видимое прямо в её карточке, а не только в журнале.
enum Act {
    Busy(&'static str, Instant),
    Done(Result<String, String>),
}

/// Сколько ждать ответа, прежде чем подсказать про подтверждение на машине.
const ASK_HINT_AFTER: Duration = Duration::from_secs(3);

fn desktop() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Desktop")
}

fn wizard_for(mut draft: Machine) -> Wizard {
    // запись старого HTTP-агента: у bf-agent свой порт
    if draft.needs_pairing() && draft.agent_port == OLD_AGENT_PORT {
        draft.agent_port = AGENT_PORT;
    }
    Wizard {
        draft,
        package_path: desktop().join("BlackFoxAgent.zip").display().to_string(),
        package_note: String::new(),
        checks: Vec::new(),
        checking: false,
        locating: false,
        locate_note: String::new(),
        pairing: false,
        pair_note: None,
    }
}

pub fn close_wizard(app: &mut App) {
    app.machines.wizard = None;
}

pub fn open_wizard(app: &mut App) {
    let mut w = wizard_for(new_draft(&app.cfg));
    if app.demo {
        // в снимок не должно попасть имя пользователя
        w.package_path = r"D:\BlackFoxAgent.zip".into();
    }
    app.machines.wizard = Some(w);
}

pub fn on_checks(app: &mut App, checks: Vec<Check>) {
    if let Some(w) = &mut app.machines.wizard {
        w.checks = checks;
        w.checking = false;
    }
}

pub fn on_located(app: &mut App, found: Result<String, String>) {
    if let Some(w) = &mut app.machines.wizard {
        w.locating = false;
        match found {
            Ok(host) => {
                w.locate_note = bflink_i18n::trs(format!("Машина ответила с адреса {host}."));
                w.draft.host = host;
            }
            Err(e) => w.locate_note = e,
        }
    }
}

pub fn on_paired(app: &mut App, result: Result<String, String>) {
    if let Some(w) = &mut app.machines.wizard {
        w.pairing = false;
        w.pair_note = Some(result);
    }
    app.refresh();
}

/// Код этого ПК для показа.
fn my_code(app: &mut App) -> Result<String, String> {
    app.machines
        .my_code
        .get_or_insert_with(|| identity::this_pc().map(|s| identity::code(&s)))
        .clone()
}

fn access_label(a: &str) -> &'static str {
    match a {
        "Owner" => bflink_i18n::tr("владелец"),
        "Full" => bflink_i18n::tr("полный доступ"),
        "Monitor" => bflink_i18n::tr("мониторинг"),
        _ => bflink_i18n::tr("неизвестно"),
    }
}

pub fn on_action(app: &mut App, id: String, result: Result<String, String>) {
    let name = app
        .cfg
        .machine(&id)
        .map_or_else(|| id.clone(), |m| m.name.clone());
    let (kind, line) = match &result {
        Ok(text) => (ToastKind::Done, format!("{name}: {text}")),
        Err(e) => (ToastKind::Error, format!("{name}: {e}")),
    };
    // на вкладке «Машины» итог виден в самой карточке, с других — только так
    if app.tab != Tab::Machines {
        toast(&app.tx.ctx, kind, line.clone());
    }
    app.log(line);
    app.machines.actions.insert(id, Act::Done(result));
    app.refresh();
}

/// Итог запуска RPC словами. Ответ «ok» без живого процесса — это ошибка: rpc-server
/// завершился сразу после старта (не та сборка llama.cpp, устройство, порт).
fn rpc_started(r: &bflink_net::RpcState) -> Result<String, String> {
    if !r.note.is_empty() {
        return Ok(bflink_i18n::trs(format!(
            "RPC уже работает (PID {}, порт {}).",
            r.pid, r.port
        )));
    }
    if !r.running {
        return Err(
            bflink_i18n::tr("rpc-server завершился сразу после запуска. Причина — в журнале RPC на машине \
             (папка llama.cpp, устройство, порт).")
                .into(),
        );
    }
    Ok(bflink_i18n::trs(format!("RPC запущен (PID {}, порт {}).", r.pid, r.port)))
}

/// Действие на машине в фоне; ход и итог видны в карточке машины и в журнале.
fn remote(app: &mut App, m: &Machine, what: &'static str, action: Action) {
    let m = m.clone();
    app.log(format!("{}: {what}…", m.name));
    app.machines
        .actions
        .insert(m.id.clone(), Act::Busy(what, Instant::now()));
    app.tx.spawn(move |tx| {
        let client = AgentClient::for_machine(&m);
        let result = match action {
            // параметры RPC берутся из сохранённых настроек самой машины
            Action::RpcStart => client
                .config()
                .and_then(|v| {
                    let c = &v["config"];
                    let text = |k: &str| c[k].as_str().unwrap_or_default().to_string();
                    let request = RpcStart {
                        rpc_bind: text("rpc_bind"),
                        rpc_port: m.rpc_port,
                        rpc_threads: c["rpc_threads"].as_u64().unwrap_or(8) as u32,
                        rpc_device: text("rpc_device"),
                        rpc_cache: c["rpc_cache"].as_bool().unwrap_or(false),
                    };
                    client.rpc_start(&request)
                })
                .map_err(|e| e.to_string())
                .and_then(|r| rpc_started(&r)),
            Action::RpcStop => client
                .rpc_stop()
                .map(|_| bflink_i18n::tr("RPC остановлен.").to_string())
                .map_err(|e| e.to_string()),
            Action::OpenPort => client.firewall(true, m.rpc_port).map_err(|e| e.to_string()),
        };
        tx.send(Msg::Action(
            m.id.clone(),
            result.map_err(|e| format!("{what} — {e}")),
        ));
    });
}

/// Строка состояния RPC по последнему опросу машины.
fn rpc_line(ui: &mut Ui, s: &bflink_net::AgentStatus) {
    let r = &s.rpc;
    let (color, text) = if r.running {
        (
            theme::OK,
            bflink_i18n::trs(format!("RPC работает: PID {}, порт {}", r.pid, r.port)),
        )
    } else if !r.external.is_empty() || r.port_open {
        (
            theme::OK,
            bflink_i18n::trs(format!("RPC работает (запущен не агентом), порт {}", r.port)),
        )
    } else if !s.agent.rpc_exe {
        (
            theme::WARN,
            bflink_i18n::trs(format!(
                "RPC не запущен: в папке llama.cpp на машине нет rpc-server.exe ({})",
                s.agent.bin_dir
            )),
        )
    } else {
        (theme::TEXT3, bflink_i18n::tr("RPC не запущен.").to_string())
    };
    ui.horizontal(|ui| {
        dot(ui, color);
        ui.label(RichText::new(text).color(if color == theme::TEXT3 { theme::TEXT2 } else { color }));
    });
}

/// Ход или итог последнего действия на машине. Место под строку раскрывается плавно.
fn action_line(app: &App, ui: &mut Ui, id: &str) {
    let act = app.machines.actions.get(id);
    let row = egui::Id::unique("machine-action").with(id);
    reveal(ui, row, act.is_some(), |ui| match act {
        None => {}
        Some(Act::Busy(what, since)) => {
            ui.horizontal(|ui| {
                working(ui);
                ui.label(format!("{what}…"));
            });
            if since.elapsed() >= ASK_HINT_AFTER {
                muted(
                    ui,
                    bflink_i18n::tr("Машина может ждать подтверждения: при праве «Полный доступ» ответьте \
                     в окне bf-agent на ней (до 75 с)."),
                );
            }
        }
        Some(Act::Done(result)) => {
            let (icon, color, text) = match result {
                Ok(text) => (Icon::Check, theme::OK, text),
                Err(e) => (Icon::Warning, theme::ERR, e),
            };
            ui.horizontal(|ui| {
                icon.show(ui, 16.0, color);
                ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
            });
        }
    });
}

#[derive(Clone, Copy)]
enum Action {
    RpcStart,
    RpcStop,
    OpenPort,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let can_save = app.load_error.is_none();
    let add = header(
        ui,
        bflink_i18n::tr("Машины"),
        bflink_i18n::tr("Компьютеры Windows с узлом bf-agent. Этот ПК участвует всегда."),
        |ui| {
            // пустой вкладке хватает одной кнопки — той, что в середине
            !app.cfg.machines.is_empty()
                && primary(ui, can_save, bflink_i18n::tr("+ Добавить машину")).clicked()
        },
    );
    if app.cfg.machines.is_empty() {
        let add = card(ui, |ui| {
            empty(
                ui,
                Icon::Machines,
                bflink_i18n::tr("Других машин пока нет."),
                bflink_i18n::tr("Соберите пакет bf-agent, запустите его на втором компьютере и обменяйтесь \
                 кодами: его видеокарта станет частью общей памяти для модели."),
                can_save.then(|| bflink_i18n::tr("+ Добавить машину")),
            )
        });
        if add {
            open_wizard(app);
        }
        return;
    }
    if add {
        open_wizard(app);
    }
    for m in &app.cfg.machines.clone() {
        card(ui, |ui| machine(app, ui, m));
    }
}

fn machine(app: &mut App, ui: &mut Ui, m: &Machine) {
    let state = app.machine_state(&m.id).cloned();
    ui.horizontal(|ui| {
        section(ui, &m.name);
        state_pill(ui, state.as_ref());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut enabled = m.enabled;
            let label = bflink_i18n::tr("участвует в модели");
            if switch(ui, &mut enabled, label)
                .on_hover_text(bflink_i18n::tr("Действует со следующего запуска модели."))
                .changed()
            {
                if let Some(x) = app.cfg.machines.iter_mut().find(|x| x.id == m.id) {
                    x.enabled = enabled;
                }
                app.save();
            }
            ui.label(RichText::new(label).color(theme::TEXT2));
        });
    });
    ui.add_space(-theme::SPACE_XS);
    ui.label(
        RichText::new(format!("{}:{}  rpc {}", m.host, m.agent_port, m.rpc_port))
            .monospace()
            .color(theme::TEXT3),
    );
    if let Some(MachineState::Error(e)) = &state {
        ui.colored_label(theme::WARN, e);
    }
    let unpaired = m.needs_pairing() || matches!(state, Some(MachineState::NeedPairing));
    if unpaired {
        ui.colored_label(
            theme::WARN,
            if m.needs_pairing() {
                bflink_i18n::tr("Нужно сопряжение: прежний агент с токеном заменён узлом bf-agent.")
            } else {
                bflink_i18n::tr("Машина не знает этот ПК: нужно сопряжение.")
            },
        );
        muted(ui, bflink_i18n::tr(PAIR_HINT));
    }
    let online = matches!(state, Some(MachineState::Online(..)));
    // что уже работает — по последнему опросу; пока идёт действие, кнопки RPC ждут
    let rpc_running = match &state {
        Some(MachineState::Online(s, _)) => {
            rpc_line(ui, s);
            s.rpc.running || !s.rpc.external.is_empty() || s.rpc.port_open
        }
        None => {
            skeleton(ui, 1);
            false
        }
        _ => false,
    };
    let busy = matches!(app.machines.actions.get(&m.id), Some(Act::Busy(..)));
    ui.add_space(theme::SPACE_XS);
    ui.horizontal_wrapped(|ui| {
        // одна кнопка RPC — та, что сейчас имеет смысл
        if unpaired {
            if primary(ui, true, bflink_i18n::tr("Сопряжение…")).clicked() {
                app.machines.wizard = Some(wizard_for(m.clone()));
            }
        } else if rpc_running {
            if ui
                .add_enabled(online && !busy, egui::Button::new(bflink_i18n::tr("Остановить RPC")))
                .on_hover_text(bflink_i18n::tr("Если модель сейчас работает через эту машину, она оборвётся."))
                .on_disabled_hover_text(bflink_i18n::tr("Ждём ответа машины на прошлое действие."))
                .clicked()
            {
                remote(app, m, bflink_i18n::tr("остановка RPC"), Action::RpcStop);
            }
        } else if ui
            .add_enabled(online && !busy, egui::Button::new(bflink_i18n::tr("Запустить RPC")))
            .on_hover_text(bflink_i18n::tr("rpc-server на машине отдаёт видеокарту и память общей модели."))
            .on_disabled_hover_text(if busy {
                bflink_i18n::tr("Ждём ответа машины на прошлое действие.")
            } else {
                bflink_i18n::tr("Машина не на связи.")
            })
            .clicked()
        {
            remote(app, m, bflink_i18n::tr("запуск RPC"), Action::RpcStart);
        }
        if ui
            .add_enabled(
                online && !busy,
                egui::Button::new(bflink_i18n::tr("Открыть порт для этого ПК")),
            )
            .on_hover_text(
                bflink_i18n::tr("Правило брандмауэра на машине только для адреса этого ПК. \
                 Нужны права администратора у bf-agent."),
            )
            .clicked()
        {
            remote(app, m, bflink_i18n::tr("открытие порта"), Action::OpenPort);
        }
        if quiet(ui, true, bflink_i18n::tr("Изменить…")).clicked() {
            app.machines.wizard = Some(wizard_for(m.clone()));
        }
        if app.machines.confirm_remove.as_deref() == Some(&m.id) {
            if ui
                .button(RichText::new(bflink_i18n::tr("Точно убрать")).color(theme::ERR))
                .clicked()
            {
                app.cfg.remove_machine(&m.id);
                app.machines.confirm_remove = None;
                app.save();
            }
            if quiet(ui, true, bflink_i18n::tr("Отмена")).clicked() {
                app.machines.confirm_remove = None;
            }
        } else if quiet(ui, true, bflink_i18n::tr("Убрать…"))
            .on_hover_text(bflink_i18n::tr("Убирает из списка. На самой машине ничего не меняется."))
            .clicked()
        {
            app.machines.confirm_remove = Some(m.id.clone());
        }
    });
    action_line(app, ui, &m.id);
}

fn package_step(app: &mut App, ui: &mut Ui, w: &mut Wizard) {
    section(ui, bflink_i18n::tr("1. Пакет для машины"));
    muted(
        ui,
        bflink_i18n::tr("Новой машине нужны Windows 10/11 и та же сборка llama.cpp. В пакете — bf-agent.exe \
         и батники; секретов в нём нет: доступ даёт сопряжение. Распакуйте его на машине."),
    );
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut w.package_path).desired_width(360.0));
        if ui.button(bflink_i18n::tr("Собрать пакет")).clicked() {
            let path = PathBuf::from(w.package_path.trim());
            w.package_note =
                match build_package(&path, &PackageParams::for_machine(&w.draft), &agent_exe()) {
                    Ok(()) => {
                        app.log(bflink_i18n::trs(format!("Пакет bf-agent сохранён: {}", path.display())));
                        bflink_i18n::tr("Готово. Распакуйте на машине и запустите pair_agent.bat.").into()
                    }
                    Err(e) => e.to_string(),
                };
        }
    });
    if !w.package_note.is_empty() {
        ui.colored_label(theme::SIGNAL, &w.package_note);
    }
}

fn address_step(app: &mut App, ui: &mut Ui, w: &mut Wizard) {
    section(ui, bflink_i18n::tr("2. Код и адрес машины"));
    muted(ui, bflink_i18n::tr(PAIR_HINT));
    egui::Grid::new("wizard-address")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label(bflink_i18n::tr("Имя"));
            ui.text_edit_singleline(&mut w.draft.name);
            ui.end_row();
            ui.label(bflink_i18n::tr("Код машины"));
            ui.add(
                egui::TextEdit::singleline(&mut w.draft.key)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(380.0)
                    .hint_text(bflink_i18n::tr("код из окна pair_agent.bat")),
            )
            .on_hover_text(
                bflink_i18n::tr("Открытый ключ узла bf-agent: по нему Link узнаёт машину, подменить её нельзя."),
            );
            ui.end_row();
            ui.label(bflink_i18n::tr("Адрес"));
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut w.draft.host)
                    .on_hover_text(bflink_i18n::tr("IP-адрес машины в вашей сети, например 192.168.0.84."));
                let ready = !w.locating && !w.draft.needs_pairing();
                if ui
                    .add_enabled(ready, egui::Button::new(bflink_i18n::tr("Найти по коду")))
                    .on_hover_text(
                        bflink_i18n::tr("Спрашивает свою подсеть по UDP: отвечает только узел с этим кодом."),
                    )
                    .clicked()
                {
                    w.locating = true;
                    w.locate_note.clear();
                    let (key, port) = (w.draft.key.trim().to_string(), w.draft.agent_port);
                    app.tx.spawn(move |tx| {
                        let found = identity::this_pc()
                            .and_then(|me| bflink_net::locate(&me, &key, port))
                            .map(|ip| ip.to_string());
                        tx.send(Msg::Located(found));
                    });
                }
                if w.locating {
                    working(ui);
                }
            });
            ui.end_row();
            ui.label(bflink_i18n::tr("Порт bf-agent"));
            ui.add(egui::DragValue::new(&mut w.draft.agent_port).range(1024..=65535));
            ui.end_row();
            ui.label(bflink_i18n::tr("Порт RPC"));
            ui.add(egui::DragValue::new(&mut w.draft.rpc_port).range(1024..=65535));
            ui.end_row();
        });
    if !w.locate_note.is_empty() {
        muted(ui, &w.locate_note);
    }
}

fn pair_step(app: &mut App, ui: &mut Ui, w: &mut Wizard) {
    section(ui, bflink_i18n::tr("3. Сопряжение"));
    match my_code(app) {
        Ok(code) => {
            ui.horizontal(|ui| {
                ui.label(bflink_i18n::tr("Код этого ПК"));
                ui.label(RichText::new(&code).monospace().strong());
                if ui.small_button(bflink_i18n::tr("Копировать")).clicked() {
                    ui.ctx().copy_text(code.clone());
                    toast(ui.ctx(), ToastKind::Done, bflink_i18n::tr("Код скопирован."));
                }
            });
        }
        Err(e) => {
            ui.colored_label(theme::ERR, bflink_i18n::trs(format!("Нет ключа этого ПК: {e}")));
        }
    }
    muted(
        ui,
        bflink_i18n::tr("Нажмите «Отправить запрос». На машине появится код этого ПК — сверьте его с кодом выше \
         и выберите 3 — «владелец»: тогда Link сможет запускать RPC, менять питание и брандмауэр. \
         «Мониторинг» даст только смотреть состояние. Ответить нужно в течение минуты."),
    );
    ui.horizontal(|ui| {
        let ready = !w.pairing
            && !w.draft.host.trim().is_empty()
            && bf_core::wire::decode(&w.draft.key).is_ok();
        if ui
            .add_enabled(ready, egui::Button::new(bflink_i18n::tr("Отправить запрос")))
            .clicked()
        {
            w.pairing = true;
            w.pair_note = None;
            let draft = w.draft.clone();
            app.tx.spawn(move |tx| {
                let r = AgentClient::for_machine(&draft)
                    .pair()
                    .map_err(|e| e.to_string());
                tx.send(Msg::Paired(r));
            });
        }
        if w.pairing {
            working(ui);
            muted(ui, bflink_i18n::tr("ждём ответа человека у машины…"));
        }
    });
    match &w.pair_note {
        Some(Ok(a)) if a == "Owner" => {
            ui.colored_label(theme::OK, bflink_i18n::tr("Сопряжено: право «владелец». Сохраните машину."));
        }
        Some(Ok(a)) => {
            ui.colored_label(
                theme::WARN,
                bflink_i18n::trs(format!(
                    "Сопряжено, но право «{}»: действия на машине (RPC, питание, брандмауэр) \
                     будут отклоняться. Нужно право «владелец».",
                    access_label(a)
                )),
            );
        }
        Some(Err(e)) => {
            ui.colored_label(theme::ERR, e);
        }
        None => {}
    }
}

fn check_step(app: &mut App, ui: &mut Ui, w: &mut Wizard) {
    section(ui, bflink_i18n::tr("4. Проверка связи"));
    ui.horizontal(|ui| {
        let ready = !w.checking && !w.draft.host.trim().is_empty();
        if ui
            .add_enabled(ready, egui::Button::new(bflink_i18n::tr("Проверить")))
            .on_hover_text(bflink_i18n::tr("Только читает состояние машины, ничего на ней не меняет."))
            .clicked()
        {
            w.checking = true;
            w.checks.clear();
            let draft = w.draft.clone();
            app.tx.spawn(move |tx| tx.send(Msg::Checks(check(&draft))));
        }
        if w.checking {
            working(ui);
        }
    });
    for c in &w.checks {
        let (mark, color) = match c.level {
            Level::Ok => ("●", theme::OK),
            Level::Warn => ("!", theme::WARN),
            Level::Bad => ("×", theme::ERR),
        };
        ui.colored_label(color, format!("{mark} {}", c.text));
        if !c.fix.is_empty() {
            muted(ui, format!("    → {}", c.fix));
        }
    }
}

pub fn wizard_window(app: &mut App, ctx: &egui::Context) {
    let Some(mut w) = app.machines.wizard.take() else {
        return;
    };
    let mut open = true;
    let mut done = false;
    let heading = if app.cfg.machine(&w.draft.id).is_some() {
        bflink_i18n::tr("Изменить машину")
    } else {
        bflink_i18n::tr("Новая машина")
    };
    // все шаги видны сразу, если окно программы это позволяет
    let height = (ctx.content_rect().height() - 140.0).clamp(240.0, 760.0);
    egui::Window::new(heading)
        .open(&mut open)
        .collapsible(false)
        .default_width(600.0)
        .default_height(height)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height(height)
                .show(ui, |ui| {
                    package_step(app, ui, &mut w);
                    ui.separator();
                    address_step(app, ui, &mut w);
                    ui.separator();
                    pair_step(app, ui, &mut w);
                    ui.separator();
                    check_step(app, ui, &mut w);
                    ui.separator();
                    let errors = problems(&app.cfg, &w.draft);
                    for e in &errors {
                        ui.colored_label(theme::WARN, e);
                    }
                    ui.horizontal(|ui| {
                        if primary(ui, errors.is_empty(), bflink_i18n::tr("Сохранить")).clicked() {
                            match bflink_setup::save(&mut app.cfg, w.draft.clone()) {
                                Ok(_) => {
                                    app.save();
                                    done = true;
                                }
                                Err(e) => app.log(e.join(" ")),
                            }
                        }
                        if ui.button(bflink_i18n::tr("Отмена")).clicked() {
                            done = true;
                        }
                    });
                });
        });
    if open && !done {
        app.machines.wizard = Some(w);
    }
}

#[cfg(test)]
mod tests {
    use super::rpc_started;
    use bflink_net::RpcState;

    #[test]
    fn already_running_is_reported_not_hidden() {
        let r = RpcState {
            running: true,
            pid: 24728,
            port: 50052,
            note: "Уже запущен.".into(),
            ..Default::default()
        };
        assert_eq!(
            rpc_started(&r).unwrap(),
            "RPC уже работает (PID 24728, порт 50052)."
        );
    }

    #[test]
    fn ok_without_live_process_is_an_error() {
        let r = RpcState {
            running: false,
            port: 50052,
            ..Default::default()
        };
        assert!(rpc_started(&r).unwrap_err().contains("завершился сразу"));
    }

    #[test]
    fn fresh_start_names_pid_and_port() {
        let r = RpcState {
            running: true,
            pid: 7,
            port: 50052,
            ..Default::default()
        };
        assert_eq!(rpc_started(&r).unwrap(), "RPC запущен (PID 7, порт 50052).");
    }
}
