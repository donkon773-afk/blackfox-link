//! Чат с запущенной моделью.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bflink_engines::chat::{stream, Message, Piece, Sampling, Summary};
use bflink_engines::Health;
use eframe::egui::{self, CornerRadius, Id, Key, Margin, Modifiers, RichText, Stroke, Ui};

use crate::app::{App, Tab};
use crate::icons::Icon;
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{card, empty, header, muted, pill, primary, quiet, typing_dots};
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
    /// Номер переписки: после «Очистить» новые сообщения снова появляются плавно.
    talk: usize,
}

pub fn send(app: &mut App) {
    let text = app.chat.input.trim().to_string();
    if text.is_empty() || app.chat.busy {
        return;
    }
    let Some(base) = app
        .poll
        .main()
        .filter(|e| e.status.health == Health::Ready)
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
        let key = bflink_code::providers::local_key(&base);
        let done = stream(&base, key.as_deref(), &messages, sampling, &cancel, |p| {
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
    ui.collapsing(bflink_i18n::tr("Настройки ответа"), |ui| {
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

/// Реплика: вопрос на своей подложке, ответ — просто текст, его больше всего и читают.
/// Ход времени виден сразу: своё справа не прячется, а выделено фоном.
fn message(ui: &mut Ui, id: Id, mine: bool, text: &str) {
    let shown = motion::enter(ui.ctx(), id, Dur::Slow);
    let (who, color) = if mine {
        (bflink_i18n::tr("Вы"), theme::ACCENT)
    } else {
        (bflink_i18n::tr("Модель"), theme::SIGNAL)
    };
    ui.scope(|ui| {
        ui.multiply_opacity(shown);
        egui::Frame::new()
            .fill(if mine { theme::BG2 } else { egui::Color32::TRANSPARENT })
            .corner_radius(CornerRadius::same(theme::RADIUS_S))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = theme::SPACE_XS;
                ui.label(theme::bold(who, theme::T_CAPTION + 0.5).color(color));
                // длинную строку глаз теряет: текст не шире страницы книги
                ui.set_max_width(ui.available_width().min(780.0));
                ui.add(egui::Label::new(RichText::new(text).line_height(Some(20.0))).wrap());
            });
    });
}

fn input(app: &mut App, ui: &mut Ui) {
    // строка под итог занята всегда: ответ пришёл — поле ввода не подскочило
    ui.horizontal(|ui| {
        ui.set_min_height(18.0);
        if app.chat.busy {
            typing_dots(ui, theme::SIGNAL);
            muted(ui, bflink_i18n::tr("Модель отвечает"));
        } else {
            muted(ui, app.chat.note.clone());
        }
    });
    // Ctrl+Enter забираем раньше поля ввода, иначе оно вставит перевод строки
    let enter = ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Enter));
    let field = Id::unique("chat-field");
    let focus = motion::toggle(ui.ctx(), field.with("focus"), ui.memory(|m| m.has_focus(field)), Dur::Fast);
    egui::Frame::new()
        .fill(theme::BG_INPUT)
        .stroke(Stroke::new(1.0, crate::widgets::mix(theme::LINE2, theme::ACCENT, 0.8 * focus)))
        .corner_radius(CornerRadius::same(theme::RADIUS))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut app.chat.input)
                    .id(field)
                    .frame(egui::Frame::new().inner_margin(Margin::symmetric(4, 2)))
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text(bflink_i18n::tr("Сообщение модели. Ctrl+Enter — отправить.")),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if app.chat.busy {
                    if ui.button(bflink_i18n::tr("Остановить")).clicked() {
                        app.chat.cancel.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                let ready = !app.chat.input.trim().is_empty();
                if primary(ui, ready, bflink_i18n::tr("Отправить")).clicked() || (enter && ready) {
                    send(app);
                }
            });
        });
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let model_ready = app
        .poll
        .engines
        .iter()
        .any(|e| e.main && e.status.health == Health::Ready);
    let clear = header(ui, bflink_i18n::tr("Чат"), "", |ui| {
        let has = !app.chat.history.is_empty() && !app.chat.busy;
        let clear = quiet(ui, has, bflink_i18n::tr("Очистить")).clicked();
        if model_ready {
            pill(ui, theme::OK, bflink_i18n::tr("Модель готова к работе"));
        } else {
            pill(ui, theme::TEXT3, bflink_i18n::tr("Модель не запущена"));
        }
        clear
    });
    if clear {
        app.chat.history.clear();
        app.chat.reasoning.clear();
        app.chat.note.clear();
        app.chat.talk += 1;
    }
    settings(app, ui);
    egui::Panel::bottom("chat-input")
        .frame(egui::Frame::new().fill(theme::BG))
        .show_separator_line(false)
        .show(ui, |ui| input(app, ui));
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            if app.chat.history.is_empty() && !app.chat.busy {
                let go = card(ui, |ui| {
                    empty(
                        ui,
                        Icon::Chat,
                        if model_ready {
                            bflink_i18n::tr("Спросите модель")
                        } else {
                            bflink_i18n::tr("Модель не запущена")
                        },
                        bflink_i18n::tr("Переписка пуста. Она не сохраняется после закрытия программы."),
                        (!model_ready).then(|| bflink_i18n::tr("К запуску модели")),
                    )
                });
                if go {
                    app.tab = Tab::Launch;
                }
                return;
            }
            let talk = Id::unique("chat").with(app.chat.talk);
            let thinking = |ui: &mut Ui| {
                if !app.chat.reasoning.is_empty() {
                    egui::Frame::new().inner_margin(Margin::symmetric(12, 0)).show(ui, |ui| {
                        ui.label(
                            RichText::new(&app.chat.reasoning)
                                .italics()
                                .color(theme::TEXT3),
                        );
                    });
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
                message(ui, talk.with(i), m.role == "user", &m.content);
            }
            if answer.is_none() {
                thinking(ui);
            }
            if !app.chat.reply.is_empty() {
                // тот же номер, что получит готовый ответ: при завершении он не мигает
                message(ui, talk.with(app.chat.history.len()), false, &app.chat.reply);
            }
        });
}
