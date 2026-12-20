//! Вкладки «Сеть», «Журнал», «Справка».

use bflink_net::AgentClient;
use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, code, muted, section, title};
use crate::worker::{LinkReport, Msg};

fn mbit(r: &Result<f64, String>) -> String {
    match r {
        Ok(v) => bflink_i18n::trs(format!("{v:.0} Мбит/с")),
        Err(e) => e.clone(),
    }
}

pub fn net(app: &mut App, ui: &mut Ui) {
    title(
        ui,
        bflink_i18n::tr("Сеть"),
        bflink_i18n::tr("Задержка и скорость между этим ПК и каждой машиной."),
    );
    if app.cfg.machines.is_empty() {
        muted(ui, bflink_i18n::tr("Нет машин для замера."));
    }
    for m in app.cfg.machines.clone() {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section(ui, &bflink_i18n::trs(format!("ПК ↔ {}", m.name)));
                let busy = matches!(app.links.get(&m.id), Some(None));
                if ui
                    .add_enabled(!busy, egui::Button::new(bflink_i18n::tr("Замерить")))
                    .on_hover_text(bflink_i18n::tr("20 проб задержки и по 20 МБ в обе стороны."))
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
                if busy {
                    ui.spinner();
                }
            });
            if let Some(Some(r)) = app.links.get(&m.id) {
                let l = &r.latency;
                let line = if l.ok() {
                    bflink_i18n::trs(format!(
                        "задержка {:.1} мс (мин {:.1}, макс {:.1}, разброс {:.1}), потеряно {}/{}",
                        l.avg, l.min, l.max, l.jitter, l.lost, l.sent
                    ))
                } else {
                    bflink_i18n::tr("машина не отвечает или не сопряжена").to_string()
                };
                ui.label(RichText::new(line).monospace());
                ui.label(RichText::new(bflink_i18n::trs(format!("ПК → машина: {}", mbit(&r.up_mbit)))).monospace());
                ui.label(RichText::new(bflink_i18n::trs(format!("машина → ПК: {}", mbit(&r.down_mbit)))).monospace());
            }
        });
    }
}

pub fn log(app: &mut App, ui: &mut Ui) {
    title(ui, bflink_i18n::tr("Журнал"), bflink_i18n::tr("Действия этой программы."));
    code(ui, &app.journal.join("\n"));
}

pub fn help(ui: &mut Ui) {
    title(
        ui,
        bflink_i18n::tr("Справка"),
        bflink_i18n::tr("Подсказки также появляются при наведении мыши."),
    );
    for (name, text) in [
        (bflink_i18n::tr("Обзор"), bflink_i18n::tr("Загрузка этого ПК и машин, состояние модели.")),
        (
            bflink_i18n::tr("Машины"),
            bflink_i18n::tr("Добавление машин: пакет bf-agent и сопряжение (pair_agent.bat на машине), \
             включение их в схему, RPC-сервер и порт."),
        ),
        (
            bflink_i18n::tr("Модели"),
            bflink_i18n::tr("GGUF-файлы на диске и скачивание с Hugging Face с докачкой и проверкой sha256."),
        ),
        (
            bflink_i18n::tr("Движки"),
            bflink_i18n::tr("llama.cpp, Ollama, LM Studio: что установлено и что работает."),
        ),
        (
            bflink_i18n::tr("Запуск"),
            bflink_i18n::tr("Параметры, доли модели по машинам, запуск и остановка llama-server."),
        ),
        (
            bflink_i18n::tr("Чат"),
            bflink_i18n::tr("Переписка с запущенной моделью. Ctrl+Enter — отправить."),
        ),
        (
            "BFCode",
            bflink_i18n::tr("Универсальная графическая оболочка (аналог Claude Code Desktop) для кодинга, редактирования документов (DOCX/PDF/PPTX/MD), текстов, таблиц (XLSX/CSV), фото/картинок и архивов (ZIP/TAR). \
             Сессии с папкой и без папки (временные), группы, закрепление, архив, поиск, экспорт и Split view (перетащите сессию или ПКМ). \
             Панели: Diff, Файлы (переход к строке :N и редактор), Терминал, Задачи/Артефакты, Браузер (launch.json + скриншот/DOM/viewport), Git/PR (/ship, /steward, worktree), Расширения (MCP stdio, скиллы, субагенты, хуки, плагины, BFCODE.md/CLAUDE.md, память) и Remote Control с телефона (QR-код). \
             В терминале: bfcode \"задача\" --root ПАПКА."),
        ),
        (bflink_i18n::tr("Сеть"), bflink_i18n::tr("Задержка и скорость до каждой машины.")),
    ] {
        card(ui, |ui| {
            ui.label(RichText::new(name).strong().color(theme::ACCENT));
            ui.label(text);
        });
    }
}
