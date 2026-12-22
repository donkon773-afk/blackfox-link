use bflink_engines::strata::{self, State as Strata};
use bflink_engines::Health;
use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, help, muted, pill, primary, section, title};

#[derive(Default)]
pub struct State {
    /// Ключ чужой Strata, пока его вводят.
    key: String,
    note: String,
}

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

/// ik_llama.cpp, RustingStrata, QuestWend, ExLlamaV3 и Strata: найдена ли программа, свой путь.
fn runtimes_card(app: &mut App, ui: &mut Ui) {
    use bflink_engines::runtimes::{self, EXL3};
    let mut changed = false;
    let mut strata_moved = false;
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
            muted(ui, bflink_i18n::tr(r.about));
            if let Some(path) = &found {
                ui.label(RichText::new(path).monospace().color(theme::TEXT3));
            }
            let hint = if r.id == EXL3 {
                bflink_i18n::tr("путь к main.py из TabbyAPI (пусто — искать самому)")
            } else if r.id == strata::ENGINE {
                bflink_i18n::tr("папка Strata (пусто — искать самому)")
            } else {
                bflink_i18n::tr("путь к программе или папке движка (пусто — искать самому)")
            };
            let value = app.cfg.pc.engine_paths.entry(r.id.to_string()).or_default();
            let edit = ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(520.0),
            );
            changed |= edit.changed();
            strata_moved |= edit.lost_focus() && r.id == strata::ENGINE;
        }
        app.cfg.pc.engine_paths.retain(|_, v| !v.trim().is_empty());
    });
    if changed {
        app.save_soon();
    }
    if strata_moved {
        crate::views::models::rescan_strata(app);
    }
}

/// Ключ Strata, запущенной не через Link. Хранится там же, где ключи провайдеров BF-Code, и
/// отправляется только на этот адрес.
fn strata_key(app: &mut App, ui: &mut Ui, s: &strata::Live) {
    muted(
        ui,
        if s.gateway {
            bflink_i18n::tr("Приложение Strata отдаёт модель по ключу. Введите ключ из его раздела Serving.")
        } else {
            bflink_i18n::tr("Этот сервер запущен не через Link и закрыт ключом. Введите ключ API, с которым его запускали.")
        },
    );
    muted(
        ui,
        bflink_i18n::tr("Link сохранит ключ отдельно от остальных настроек и будет отправлять только на этот адрес."),
    );
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.engines.key)
                .password(true)
                .hint_text(bflink_i18n::tr("ключ API"))
                .desired_width(320.0),
        );
        let ready = !app.engines.key.trim().is_empty();
        if primary(ui, ready, bflink_i18n::tr("Сохранить ключ")).clicked() {
            let key = std::mem::take(&mut app.engines.key).trim().to_string();
            let id = app.code.env.set_strata(&s.base());
            app.code.secrets.provider_keys.insert(id.into(), key);
            let saved = app.code.env.save().and_then(|()| app.code.secrets.save());
            app.engines.note = match saved {
                Ok(()) => bflink_i18n::tr("Ключ сохранён, проверяю.").into(),
                Err(e) => bflink_i18n::trs(format!("Ключ не сохранён: {e}")),
            };
            app.refresh();
        }
    });
    if !app.engines.note.is_empty() {
        muted(ui, app.engines.note.clone());
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(
        ui,
        bflink_i18n::tr("Движки"),
        bflink_i18n::tr("Чем запускать модели на этом ПК: состояние движков и адреса внешних."),
    );
    let live = app.poll.strata.clone();
    for e in &app.poll.engines.clone() {
        card(ui, |ui| {
            let strata = live.as_ref().filter(|_| e.id == strata::ENGINE);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&e.title).strong().size(15.0));
                match (&e.status.health, e.status.installed) {
                    _ if strata.is_some_and(|s| s.state == Strata::KeyRequired) => {
                        pill(ui, theme::WARN, bflink_i18n::tr("нужен ключ"))
                    }
                    _ if strata.is_some_and(|s| s.state == Strata::Unloaded) => {
                        pill(ui, theme::TEXT3, bflink_i18n::tr("модель выгружена"))
                    }
                    (Health::Ready, _) => pill(ui, theme::OK, bflink_i18n::tr("работает")),
                    (Health::Loading, _) => pill(ui, theme::WARN, bflink_i18n::tr("загружается")),
                    (Health::Down, true) => pill(ui, theme::TEXT3, bflink_i18n::tr("установлен, не запущен")),
                    (Health::Down, false) => pill(ui, theme::TEXT3, bflink_i18n::tr("не найден")),
                }
                if bflink_engines::launch::distributed(e.id) {
                    pill(ui, theme::SIGNAL, bflink_i18n::tr("раскладывает по машинам"));
                }
                if strata.is_some_and(|s| !s.ours) {
                    pill(ui, theme::SIGNAL, bflink_i18n::tr("запущена не этой программой"));
                }
            });
            ui.label(RichText::new(&e.endpoint).monospace().color(theme::TEXT3));
            muted(ui, &e.status.detail);
            for m in e.status.models.iter().take(12) {
                ui.label(format!("• {m}"));
            }
            if let Some(s) = strata {
                if s.ctx > 0 {
                    let images = if s.images { bflink_i18n::tr(", видит изображения") } else { "" };
                    muted(ui, format!("{}{images}", bflink_i18n::trs(format!("Контекст: {} токенов", s.ctx))));
                }
                if s.state == Strata::KeyRequired {
                    strata_key(app, ui, s);
                }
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
