//! Чат с запущенной моделью.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bflink_engines::chat::{stream, Message, Piece, Sampling, Summary};
use bflink_engines::Health;
use eframe::egui::{self, Key, Modifiers, RichText, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{card, muted, primary, title};
use crate::worker::Msg;

#[derive(Default)]
pub struct State {
    pub history: Vec<Message>,
    /// Ответ, который сейчас приходит.
    reply: String,
    reasoning: String,
    pub input: String,
    pub busy: bool,
    cancel: Arc<AtomicBool>,
    pub note: String,
}

pub fn send(app: &mut App) {
    let text = app.chat.input.trim().to_string();
    if text.is_empty() || app.chat.busy {
        return;
    }
    let Some(base) = app
        .poll
        .engines
        .iter()
        .find(|e| e.distributed && e.status.health == Health::Ready)
        .map(|e| e.endpoint.clone())
    else {
        app.chat.note = bflink_i18n::tr("Модель ещё не готова: запустите её и дождитесь «готова к работе».").into();
        return;
    };
    app.chat.input.clear();
    app.chat.note.clear();
    app.chat.reply.clear();
    app.chat.reasoning.clear();
    app.chat.history.push(Message {
        role: "user",
        content: text,
    });
    let mut messages = Vec::new();
    if !app.cfg.chat.system.trim().is_empty() {
        messages.push(Message {
            role: "system",
            content: app.cfg.chat.system.clone(),
        });
    }
    messages.extend(app.chat.history.iter().cloned());
    let sampling = Sampling {
        temperature: app.cfg.chat.temperature,
        max_tokens: app.cfg.chat.max_tokens,
    };
    app.chat.busy = true;
    app.chat.cancel = Arc::new(AtomicBool::new(false));
    let cancel = app.chat.cancel.clone();
    app.tx.spawn(move |tx| {
        let done = stream(&base, &messages, sampling, &cancel, |p| {
            tx.send(Msg::ChatPiece(p))
        });
        tx.send(Msg::ChatDone(done));
    });
}

pub fn on_piece(app: &mut App, piece: Piece) {
    match piece {
        Piece::Text(t) => app.chat.reply.push_str(&t),
        Piece::Reasoning(t) => app.chat.reasoning.push_str(&t),
    }
}

pub fn on_done(app: &mut App, done: Result<Summary, String>) {
    app.chat.busy = false;
    let reply = std::mem::take(&mut app.chat.reply);
    let answered = !reply.is_empty();
    if answered {
        app.chat.history.push(Message {
            role: "assistant",
            content: reply,
        });
    } else if let Some(question) = app.chat.history.pop() {
        // без ответа вопрос возвращаем в поле, чтобы в истории не было двух подряд
        app.chat.input = question.content;
    }
    app.chat.note = match done {
        Ok(s) if s.cancelled => bflink_i18n::tr("Остановлено.").into(),
        Ok(s) if s.tokens > 0 => bflink_i18n::trs(format!(
            "{:.1} ток/с · {} токенов · до первого слова {:.1} с{}",
            s.tokens_per_second,
            s.tokens,
            s.first_token_secs,
            if answered {
                ""
            } else {
                bflink_i18n::tr(" · текста ответа нет, поднимите максимум токенов")
            }
        )),
        Ok(_) => bflink_i18n::tr("Модель вернула пустой ответ.").into(),
        Err(e) => {
            app.log(bflink_i18n::trs(format!("Чат: {e}")));
            e
        }
    };
}

fn settings(app: &mut App, ui: &mut Ui) {
    let mut save = false;
    ui.collapsing(bflink_i18n::tr("Настройки"), |ui| {
        let c = &mut app.cfg.chat;
        ui.label(bflink_i18n::tr("Системная инструкция"));
        save |= ui
            .add(
                egui::TextEdit::multiline(&mut c.system)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            )
            .lost_focus();
        ui.horizontal(|ui| {
            ui.label(bflink_i18n::tr("Температура"));
            let t = ui.add(egui::Slider::new(&mut c.temperature, 0.0..=2.0));
            save |= t.drag_stopped() || t.lost_focus();
            ui.label(bflink_i18n::tr("Максимум токенов"));
            let m = ui.add(
                egui::DragValue::new(&mut c.max_tokens)
                    .range(16..=32768)
                    .speed(16),
            );
            save |= m.drag_stopped() || m.lost_focus();
        });
    });
    if save {
        app.save();
    }
}

fn message(ui: &mut Ui, who: &str, color: egui::Color32, text: &str) {
    ui.label(RichText::new(who).strong().small().color(color));
    ui.add(egui::Label::new(text).wrap());
    ui.add_space(6.0);
}

pub fn show(app: &mut App, ui: &mut Ui) {
    title(ui, bflink_i18n::tr("Чат"), "");
    settings(app, ui);
    egui::Panel::bottom("chat-input")
        .frame(egui::Frame::new().fill(theme::BG))
        .show(ui, |ui| {
            if !app.chat.note.is_empty() {
                muted(ui, app.chat.note.clone());
            }
            // Ctrl+Enter забираем раньше поля ввода, иначе оно вставит перевод строки
            let enter = ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Enter));
            ui.add(
                egui::TextEdit::multiline(&mut app.chat.input)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text(bflink_i18n::tr("Сообщение модели. Ctrl+Enter — отправить.")),
            );
            ui.horizontal(|ui| {
                let ready = !app.chat.busy && !app.chat.input.trim().is_empty();
                if primary(ui, ready, bflink_i18n::tr("Отправить")).clicked() || (enter && ready) {
                    send(app);
                }
                if ui
                    .add_enabled(app.chat.busy, egui::Button::new(bflink_i18n::tr("Остановить")))
                    .clicked()
                {
                    app.chat.cancel.store(true, Ordering::Relaxed);
                }
                if ui
                    .add_enabled(!app.chat.busy, egui::Button::new(bflink_i18n::tr("Очистить")))
                    .clicked()
                {
                    app.chat.history.clear();
                    app.chat.reasoning.clear();
                    app.chat.note.clear();
                }
                if app.chat.busy {
                    ui.spinner();
                }
            });
        });
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            card(ui, |ui| {
                if app.chat.history.is_empty() && !app.chat.busy {
                    muted(
                        ui,
                        bflink_i18n::tr("Переписка пуста. Она не сохраняется после закрытия программы."),
                    );
                }
                let thinking = |ui: &mut Ui| {
                    if !app.chat.reasoning.is_empty() {
                        ui.label(
                            RichText::new(&app.chat.reasoning)
                                .italics()
                                .color(theme::TEXT3),
                        );
                    }
                };
                // рассуждения относятся к последнему ответу и стоят перед ним
                let answer = app
                    .chat
                    .history
                    .last()
                    .filter(|m| m.role == "assistant")
                    .map(|_| app.chat.history.len() - 1);
                for (i, m) in app.chat.history.iter().enumerate() {
                    if answer == Some(i) {
                        thinking(ui);
                    }
                    if m.role == "user" {
                        message(ui, bflink_i18n::tr("Вы"), theme::ACCENT, &m.content);
                    } else {
                        message(ui, bflink_i18n::tr("Модель"), theme::SIGNAL, &m.content);
                    }
                }
                if answer.is_none() {
                    thinking(ui);
                }
                if !app.chat.reply.is_empty() {
                    message(ui, bflink_i18n::tr("Модель"), theme::SIGNAL, &app.chat.reply);
                }
            });
        });
}
