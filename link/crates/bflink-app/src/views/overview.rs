//! «Обзор»: модель, этот ПК и машины одним взглядом.

use std::collections::BTreeMap;

use bflink_core::Snapshot;
use bflink_i18n::{tr, trs};
use eframe::egui::{self, Id, RichText, Ui};

use crate::app::{App, Tab};
use crate::icons::Icon;
use crate::theme;
use crate::widgets::{card, dot, muted, pill, reveal, section, stats, title, Stat, TRACE_LEN};
use crate::worker::{MachineState, Poll};

/// Последние показания каждого прибора в долях шкалы: «машина/показатель» → значения.
#[derive(Default)]
pub struct History(BTreeMap<String, Vec<f32>>);

impl History {
    /// Запомнить очередной опрос. Машина, которая не ответила, пропускает точку.
    pub fn push(&mut self, poll: &Poll) {
        self.add("", &poll.pc);
        for (id, state) in &poll.machines {
            if let MachineState::Online(s, _) = state {
                self.add(id, &s.system);
            }
        }
    }

    fn add(&mut self, machine: &str, s: &Snapshot) {
        let mut put = |what: String, v: f64| {
            let line = self.0.entry(format!("{machine}/{what}")).or_default();
            line.push(v.clamp(0.0, 1.0) as f32);
            let extra = line.len().saturating_sub(TRACE_LEN);
            line.drain(..extra);
        };
        put("cpu".into(), s.cpu_load / 100.0);
        if s.ram.total_gb > 0.0 {
            put("ram".into(), 1.0 - s.ram.free_gb / s.ram.total_gb);
        }
        for (i, g) in s.gpus.iter().enumerate() {
            if let (Some(used), Some(total)) = (g.mem_used_mb, g.mem_total_mb.filter(|t| *t > 0.0)) {
                put(format!("gpu{i}"), used / total);
            }
        }
    }

    fn of(&self, machine: &str, what: &str) -> &[f32] {
        self.0
            .get(&format!("{machine}/{what}"))
            .map_or(&[], Vec::as_slice)
    }
}

/// Показания машины. `machine` пустой — этот ПК.
pub fn hardware(ui: &mut Ui, s: &Snapshot, history: &History, machine: &str) {
    let used = s.ram.total_gb - s.ram.free_gb;
    let mut items = vec![
        Stat {
            label: tr("Процессор"),
            value: Some(s.cpu_load as f32),
            unit: "%".into(),
            fraction: Some((s.cpu_load / 100.0) as f32),
            note: s.cpu_name.trim().to_string(),
            trace: history.of(machine, "cpu"),
            ..Default::default()
        },
        Stat {
            label: tr("ОЗУ"),
            value: Some(used as f32),
            digits: 1,
            unit: trs(format!("из {:.1} ГБ", s.ram.total_gb)),
            fraction: (s.ram.total_gb > 0.0).then(|| (used / s.ram.total_gb) as f32),
            note: trs(format!("свободно {:.1} ГБ", s.ram.free_gb)),
            trace: history.of(machine, "ram"),
            ..Default::default()
        },
    ];
    let names: Vec<String> = s
        .gpus
        .iter()
        .map(|g| g.name.replace("NVIDIA GeForce ", ""))
        .collect();
    for (i, g) in s.gpus.iter().enumerate() {
        let (used, total) = (g.mem_used_mb.unwrap_or(0.0), g.mem_total_mb.unwrap_or(0.0));
        let mut note = Vec::new();
        if let Some(u) = g.util {
            note.push(trs(format!("загрузка {u:.0}%")));
        }
        if let Some(w) = g.power_w {
            note.push(trs(format!("{w:.0} Вт")));
        }
        items.push(Stat {
            label: &names[i],
            aside: g.temp_c.map(|t| format!("{t:.0} °C")).unwrap_or_default(),
            value: g.mem_used_mb.map(|_| (used / 1024.0) as f32),
            digits: 1,
            unit: trs(format!("из {:.1} ГБ", total / 1024.0)),
            fraction: (total > 0.0).then(|| (used / total) as f32),
            note: note.join(" · "),
            trace: history.of(machine, &format!("gpu{i}")),
        });
    }
    stats(ui, Id::unique("hardware").with(machine), &items);
}

/// Те же места, пока первый опрос не закончился: числа потом появятся ровно здесь.
fn hardware_pending(ui: &mut Ui, machine: &str) {
    let item = |label| Stat { label, fraction: Some(0.0), note: tr("опрос…").into(), ..Default::default() };
    stats(
        ui,
        Id::unique("hardware").with(machine),
        &[item(tr("Процессор")), item(tr("ОЗУ")), item(tr("Видеокарта"))],
    );
}

pub fn state_pill(ui: &mut Ui, state: Option<&MachineState>) {
    match state {
        None => pill(ui, theme::TEXT3, tr("опрос…")),
        Some(MachineState::Online(_, ms)) => pill(ui, theme::OK, &trs(format!("на связи, {ms:.0} мс"))),
        Some(MachineState::NeedPairing) => pill(ui, theme::WARN, tr("нужно сопряжение")),
        Some(MachineState::Error(_)) => pill(ui, theme::WARN, tr("агент отвечает ошибкой")),
        Some(MachineState::Offline) => pill(ui, theme::ERR, tr("нет связи")),
    }
}

/// Значок и имя — одинаковая шапка у этого ПК и у машин.
fn heading(ui: &mut Ui, name: &str, host: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(30.0);
        Icon::Machines.show(ui, 18.0, theme::TEXT3);
        section(ui, name);
        ui.label(RichText::new(host).size(theme::T_NOTE).color(theme::TEXT3));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

fn rpc_note(ui: &mut Ui, s: Option<&bflink_net::AgentStatus>) {
    let (color, text) = match s {
        None => (theme::TEXT3, tr("опрос…")),
        Some(s) if s.rpc.running => (theme::OK, tr("запущен")),
        Some(s) if s.rpc.port_open => (theme::OK, tr("работает (запущен не агентом)")),
        Some(_) => (theme::TEXT3, tr("не запущен")),
    };
    ui.horizontal(|ui| {
        dot(ui, color);
        muted(ui, trs(format!("RPC-сервер: {text}")));
    });
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(ui, tr("Обзор"), tr("Этот ПК, подключённые машины и модель."));

    crate::views::server::controls(app, ui);

    card(ui, |ui| {
        heading(ui, tr("Этот ПК"), &app.poll.pc.host, |_| {});
        if app.poll.taken.is_none() {
            hardware_pending(ui, "");
        } else {
            hardware(ui, &app.poll.pc, &app.history, "");
        }
    });

    if app.cfg.machines.is_empty() {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                Icon::Plus.show(ui, 18.0, theme::TEXT3);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(tr("Других машин пока нет."));
                    muted(ui, tr("Вторая видеокарта в сети даёт место для модели побольше."));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr("Добавить машину…")).clicked() {
                        app.tab = Tab::Machines;
                        crate::views::machines::open_wizard(app);
                    }
                });
            });
        });
    }
    for m in &app.cfg.machines {
        card(ui, |ui| {
            let state = app.machine_state(&m.id);
            heading(ui, &m.name, &m.host, |ui| {
                state_pill(ui, state);
                if !m.enabled {
                    pill(ui, theme::TEXT3, tr("не в схеме"));
                }
            });
            // место под показания занято с самого начала: машина ответит — ничего не прыгнет,
            // а не ответит — карточка плавно свернётся
            let known = match state {
                Some(MachineState::Online(s, _)) => Some(s),
                _ => None,
            };
            reveal(ui, Id::unique("machine").with(&m.id), known.is_some() || state.is_none(), |ui| {
                match known {
                    Some(s) => hardware(ui, &s.system, &app.history, &m.id),
                    None => hardware_pending(ui, &m.id),
                }
                rpc_note(ui, known.map(|s| &**s));
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_bounded_and_skips_silent_machines() {
        let mut h = History::default();
        let mut poll = Poll::default();
        poll.pc.cpu_load = 50.0;
        poll.machines.push(("a".into(), MachineState::Offline));
        for _ in 0..TRACE_LEN + 20 {
            h.push(&poll);
        }
        assert_eq!(h.of("", "cpu").len(), TRACE_LEN);
        assert_eq!(h.of("", "cpu")[0], 0.5);
        assert!(h.of("", "ram").is_empty(), "объём памяти ещё неизвестен");
        assert!(h.of("a", "cpu").is_empty());
    }
}
