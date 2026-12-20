use bflink_engines::Health;
use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, help, muted, pill, section, title};

/// Адреса движков, которые запускаются своими программами: их можно только указать.
fn external(app: &mut App, ui: &mut Ui) {
    let mut changed = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, bflink_i18n::tr("Адреса внешних движков"));
            help(
                ui,
                bflink_i18n::tr("Внешние движки"),
                bflink_i18n::tr("Ollama, LM Studio и другие OpenAI-совместимые серверы запускаются и \
                 настраиваются в своих программах — модель, контекст и видеокарту выбирают там. \
                 BlackFox Link только проверяет, отвечают ли они, и показывает их модели. Здесь \
                 можно указать, по какому адресу их искать, если он не стандартный (например, \
                 сервер на другом компьютере)."),
            );
        });
        let e = &mut app.cfg.external;
        egui::Grid::new("external")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                for (label, value, hint, text) in [
                    (
                        "Ollama",
                        &mut e.ollama_url,
                        "http://127.0.0.1:11434",
                        bflink_i18n::tr("Адрес сервера Ollama. Стандартный — http://127.0.0.1:11434 (Ollama на \
                         этом ПК). Модели и их параметры настраиваются в самой Ollama."),
                    ),
                    (
                        "LM Studio",
                        &mut e.lmstudio_url,
                        "http://127.0.0.1:1234",
                        bflink_i18n::tr("Адрес сервера LM Studio (вкладка Developer → Start Server в LM \
                         Studio). Стандартный — http://127.0.0.1:1234. Модель, контекст и \
                         выгрузку на видеокарту выбирают в LM Studio."),
                    ),
                    (
                        bflink_i18n::tr("Другой OpenAI-совместимый"),
                        &mut e.openai_url,
                        bflink_i18n::tr("пусто — не проверять"),
                        bflink_i18n::tr("Любой сервер с OpenAI-совместимым API (vLLM, text-generation-webui, \
                         llama-server на другом ПК…), например http://192.168.0.10:8000/v1. \
                         Пусто — не проверять. Программа только смотрит, отвечает ли он и какие \
                         модели отдаёт."),
                    ),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(label);
                        help(ui, label, text);
                    });
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(value)
                                .hint_text(hint)
                                .desired_width(320.0),
                        )
                        .changed();
                    ui.end_row();
                }
            });
    });
    if changed {
        app.save_soon();
    }
}

/// ik_llama.cpp, RustingStrata, QuestWend и ExLlamaV3: найдена ли программа, свой путь.
fn runtimes_card(app: &mut App, ui: &mut Ui) {
    use bflink_engines::runtimes::{self, EXL3};
    let mut changed = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, bflink_i18n::tr("Другие движки"));
            help(
                ui,
                bflink_i18n::tr("Другие движки"),
                bflink_i18n::tr("Те же движки, что умеет запускать хаб BlackFox. Программа ищет их сама: в \
                 папке %LOCALAPPDATA%\\BlackFox\\runtimes (туда их ставит кнопка установки \
                 в хабе), в переменной BLACKFOX_ENGINE_<ИМЯ> и в PATH. Если движок лежит в \
                 другом месте, укажите его программу или папку в поле. Скачивать их нужно \
                 самому — по ссылке у каждого. Выбираются и настраиваются они на вкладке \
                 «Запуск»."),
            );
        });
        for r in runtimes::ALL.iter() {
            ui.add_space(6.0);
            let found = app.engine_path(r.id).map(|p| p.display().to_string());
            ui.horizontal(|ui| {
                ui.label(RichText::new(r.title).strong());
                match &found {
                    Some(_) => pill(ui, theme::OK, bflink_i18n::tr("найден")),
                    None => pill(ui, theme::TEXT3, bflink_i18n::tr("не найден")),
                }
                ui.hyperlink_to(bflink_i18n::tr("где взять"), r.home);
            });
            muted(ui, r.about);
            if let Some(path) = &found {
                ui.label(RichText::new(path).monospace().color(theme::TEXT3));
            }
            let hint = if r.id == EXL3 {
                bflink_i18n::tr("путь к main.py из TabbyAPI (пусто — искать самому)")
            } else {
                bflink_i18n::tr("путь к программе или папке движка (пусто — искать самому)")
            };
            let value = app.cfg.pc.engine_paths.entry(r.id.to_string()).or_default();
            changed |= ui
                .add(
                    egui::TextEdit::singleline(value)
                        .hint_text(hint)
                        .desired_width(520.0),
                )
                .changed();
        }
        app.cfg.pc.engine_paths.retain(|_, v| !v.trim().is_empty());
    });
    if changed {
        app.save_soon();
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(
        ui,
        bflink_i18n::tr("Движки"),
        bflink_i18n::tr("Чем запускать модели на этом ПК: состояние движков и адреса внешних."),
    );
    for e in &app.poll.engines {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(e.title).strong().size(15.0));
                match (&e.status.health, e.status.installed) {
                    (Health::Ready, _) => pill(ui, theme::OK, bflink_i18n::tr("работает")),
                    (Health::Loading, _) => pill(ui, theme::WARN, bflink_i18n::tr("загружается")),
                    (Health::Down, true) => pill(ui, theme::TEXT3, bflink_i18n::tr("установлен, не запущен")),
                    (Health::Down, false) => pill(ui, theme::TEXT3, bflink_i18n::tr("не найден")),
                }
                if e.distributed {
                    pill(ui, theme::SIGNAL, bflink_i18n::tr("раскладывает по машинам"));
                }
            });
            ui.label(RichText::new(&e.endpoint).monospace().color(theme::TEXT3));
            muted(ui, &e.status.detail);
            let own = app.poll.server.as_ref().is_some_and(|r| r.name == "bfmoe");
            if own && e.distributed {
                muted(
                    ui,
                    bflink_i18n::tr("Сейчас на этом порту отвечает ваш bfmoe, а не llama.cpp."),
                );
            }
            for m in e.status.models.iter().take(12) {
                ui.label(format!("• {m}"));
            }
        });
    }
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("BlackFox MoE (bfmoe)").strong().size(15.0));
            if bflink_engines::bfmoe::exe().is_some() {
                pill(ui, theme::OK, bflink_i18n::tr("собран"));
            } else {
                pill(ui, theme::TEXT3, bflink_i18n::tr("не собран"));
            }
            pill(ui, theme::WARN, bflink_i18n::tr("прототип"));
        });
        muted(
            ui,
            bflink_i18n::tr("Свой движок, выбирается на вкладке «Запуск». Только этот ПК (видеокарта NVIDIA или \
             процессор); модели Qwen (qwen2, qwen3, qwen3moe), llama и gpt-oss. Все его \
             настройки — на вкладке «Запуск»."),
        );
    });
    runtimes_card(app, ui);
    external(app, ui);
}
