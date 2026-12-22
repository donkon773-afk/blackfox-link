//! Вкладки «Сеть», «Журнал», «Справка».

use bflink_i18n::{tr, trs};
use bflink_net::AgentClient;
use eframe::egui::{self, Id, RichText, Ui};

use crate::app::{App, TABS};
use crate::icons::Icon;
use crate::theme;
use crate::widgets::{card, empty, header, muted, section, stats, title, toast, working, Stat, ToastKind};
use crate::worker::{LinkReport, Msg};

fn speed<'a>(label: &'a str, r: &Result<f64, String>) -> Stat<'a> {
    Stat {
        label,
        value: r.as_ref().ok().map(|v| *v as f32),
        unit: tr("Мбит/с").into(),
        note: r.as_ref().err().cloned().unwrap_or_default(),
        ..Default::default()
    }
}

pub fn net(app: &mut App, ui: &mut Ui) {
    title(ui, tr("Сеть"), tr("Задержка и скорость между этим ПК и каждой машиной."));
    if app.cfg.machines.is_empty() {
        let add = card(ui, |ui| {
            empty(
                ui,
                Icon::Network,
                tr("Нет машин для замера."),
                tr("Добавьте машину — здесь появятся задержка и скорость до неё."),
                Some(tr("Добавить машину…")),
            )
        });
        if add {
            app.tab = crate::app::Tab::Machines;
            crate::views::machines::open_wizard(app);
        }
        return;
    }
    for m in app.cfg.machines.clone() {
        card(ui, |ui| {
            let busy = matches!(app.links.get(&m.id), Some(None));
            ui.horizontal(|ui| {
                section(ui, &trs(format!("ПК ↔ {}", m.name)));
                if busy {
                    working(ui);
                    muted(ui, tr("идёт замер…"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!busy, egui::Button::new(tr("Замерить")))
                        .on_hover_text(tr("20 проб задержки и по 20 МБ в обе стороны."))
                        .clicked()
                    {
                        app.links.insert(m.id.clone(), None);
                        let m = m.clone();
                        app.tx.spawn(move |tx| {
                            let client = AgentClient::for_machine(&m);
                            let report = LinkReport {
                                latency: client.latency(20),
                                up_mbit: client.speed_up(20).map_err(|e| e.to_string()),
                                down_mbit: client.speed_down(20).map_err(|e| e.to_string()),
                            };
                            tx.send(Msg::Link(m.id.clone(), report));
                        });
                    }
                });
            });
            // места под показания заняты и до замера: карточка не меняет высоту
            let id = Id::unique("link").with(&m.id);
            let report = app.links.get(&m.id).and_then(Option::as_ref);
            let latency = Stat {
                label: tr("Задержка"),
                digits: 1,
                unit: tr("мс").into(),
                ..Default::default()
            };
            let (up, down) = (tr("ПК → машина"), tr("машина → ПК"));
            match report {
                Some(r) => {
                    let l = &r.latency;
                    let latency = Stat {
                        value: l.ok().then_some(l.avg as f32),
                        note: if l.ok() {
                            trs(format!(
                                "мин {:.1}, макс {:.1}, разброс {:.1}, потеряно {}/{}",
                                l.min, l.max, l.jitter, l.lost, l.sent
                            ))
                        } else {
                            tr("машина не отвечает или не сопряжена").into()
                        },
                        ..latency
                    };
                    stats(ui, id, &[latency, speed(up, &r.up_mbit), speed(down, &r.down_mbit)]);
                }
                None => {
                    let none = |label| Stat { label, ..Default::default() };
                    stats(ui, id, &[latency, none(up), none(down)]);
                }
            }
        });
    }
}

/// Больше строк на экране не прочитать, а раскладывать их пришлось бы в каждом кадре.
const LOG_LINES: usize = 400;

pub fn log(app: &mut App, ui: &mut Ui) {
    let copy = header(ui, tr("Журнал"), tr("Действия этой программы."), |ui| {
        ui.button(tr("Копировать")).clicked()
    });
    if copy {
        ui.ctx().copy_text(app.journal.join("\n"));
        toast(ui.ctx(), ToastKind::Done, tr("Журнал скопирован."));
    }
    card(ui, |ui| {
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let part = |color| egui::TextFormat { font_id: mono.clone(), color, line_height: Some(19.0), ..Default::default() };
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = ui.available_width();
        for (i, line) in app.journal[app.journal.len().saturating_sub(LOG_LINES)..].iter().enumerate() {
            if i > 0 {
                job.append("\n", 0.0, part(theme::TEXT));
            }
            // время тише текста: глаз ищет событие, а не секунды
            let (time, text) = line.split_once("  ").unwrap_or(("", line));
            job.append(time, 0.0, part(theme::TEXT3));
            job.append("  ", 0.0, part(theme::TEXT3));
            job.append(text, 0.0, part(theme::TEXT));
        }
        ui.add(egui::Label::new(job).selectable(true));
    });
}

pub fn help(ui: &mut Ui) {
    title(
        ui,
        tr("Справка"),
        tr("Подсказки также появляются при наведении мыши."),
    );
    card(ui, |ui| {
        let rows = TABS.iter().filter(|(_, _, name)| *name != "help");
        for (i, (_, label, name)) in rows.enumerate() {
            if i > 0 {
                ui.separator();
            }
            let text = if *name == "code" {
                tr("Универсальная графическая оболочка (аналог Claude Code Desktop) для кодинга, редактирования документов (DOCX/PDF/PPTX/MD), текстов, таблиц (XLSX/CSV), фото/картинок и архивов (ZIP/TAR). \
             Сессии с папкой и без папки (временные), группы, закрепление, архив, поиск, экспорт и Split view (перетащите сессию или ПКМ). \
             Панели: Diff, Файлы (переход к строке :N и редактор), Терминал, Задачи/Артефакты, Браузер (launch.json + скриншот/DOM/viewport), Git/PR (/ship, /steward, worktree), Расширения (MCP stdio, скиллы, субагенты, хуки, плагины, BFCODE.md/CLAUDE.md, память) и Remote Control с телефона (QR-код). \
             В терминале: bfcode \"задача\" --root ПАПКА.")
            } else {
                crate::rail::about(name)
            };
            ui.horizontal_top(|ui| {
                Icon::for_tab(name).show(ui, 20.0, theme::TEXT2);
                ui.add_space(theme::SPACE_XS);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(theme::bold(tr(label), theme::T_BODY));
                    ui.label(RichText::new(text).color(theme::TEXT2));
                });
            });
        }
    });
}
