use bflink_core::Snapshot;
use eframe::egui::{RichText, Ui};

use crate::app::{App, Tab};
use crate::theme;
use crate::widgets::{card, meter, muted, pill, title};
use crate::worker::MachineState;

pub fn hardware(ui: &mut Ui, s: &Snapshot) {
    meter(
        ui,
        bflink_i18n::tr("Процессор"),
        s.cpu_load,
        100.0,
        format!("{:.0}%  {}", s.cpu_load, s.cpu_name),
    );
    let used = s.ram.total_gb - s.ram.free_gb;
    meter(
        ui,
        bflink_i18n::tr("ОЗУ"),
        used,
        s.ram.total_gb,
        bflink_i18n::trs(format!("{used:.1} из {:.1} ГБ", s.ram.total_gb)),
    );
    for g in &s.gpus {
        let (used, total) = (g.mem_used_mb.unwrap_or(0.0), g.mem_total_mb.unwrap_or(0.0));
        let temp = g.temp_c.map(|t| format!(", {t:.0} °C")).unwrap_or_default();
        let name = g.name.replace("NVIDIA GeForce ", "");
        meter(
            ui,
            &name,
            used,
            total,
            bflink_i18n::trs(format!("{:.1} из {:.1} ГБ{temp}", used / 1024.0, total / 1024.0)),
        );
    }
}

pub fn state_pill(ui: &mut Ui, state: Option<&MachineState>) {
    match state {
        None => pill(ui, theme::TEXT3, bflink_i18n::tr("опрос…")),
        Some(MachineState::Online(_, ms)) => pill(ui, theme::OK, &bflink_i18n::trs(format!("на связи, {ms:.0} мс"))),
        Some(MachineState::NeedPairing) => pill(ui, theme::WARN, bflink_i18n::tr("нужно сопряжение")),
        Some(MachineState::Error(_)) => pill(ui, theme::WARN, bflink_i18n::tr("агент отвечает ошибкой")),
        Some(MachineState::Offline) => pill(ui, theme::ERR, bflink_i18n::tr("нет связи")),
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(ui, bflink_i18n::tr("Обзор"), bflink_i18n::tr("Этот ПК, подключённые машины и модель."));

    crate::views::server::controls(app, ui);

    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(bflink_i18n::tr("Этот ПК")).strong());
            muted(ui, app.poll.pc.host.clone());
        });
        hardware(ui, &app.poll.pc);
    });

    if app.cfg.machines.is_empty() {
        card(ui, |ui| {
            ui.label(bflink_i18n::tr("Других машин пока нет."));
            if ui.button(bflink_i18n::tr("Добавить машину…")).clicked() {
                app.tab = Tab::Machines;
                crate::views::machines::open_wizard(app);
            }
        });
    }
    for m in &app.cfg.machines {
        card(ui, |ui| {
            let state = app.machine_state(&m.id);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&m.name).strong());
                muted(ui, &m.host);
                state_pill(ui, state);
                if !m.enabled {
                    pill(ui, theme::TEXT3, bflink_i18n::tr("не в схеме"));
                }
            });
            if let Some(MachineState::Online(s, _)) = state {
                hardware(ui, &s.system);
                muted(
                    ui,
                    bflink_i18n::trs(format!(
                        "RPC-сервер: {}",
                        if s.rpc.running {
                            bflink_i18n::tr("запущен")
                        } else if s.rpc.port_open {
                            bflink_i18n::tr("работает (запущен не агентом)")
                        } else {
                            bflink_i18n::tr("не запущен")
                        }
                    )),
                );
            }
        });
    }
}
