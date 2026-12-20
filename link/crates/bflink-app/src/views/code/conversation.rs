//! Центральная область переписки с поддержкой Split view (2 сессии рядом),
//! оглавления (Chapters), закреплённого Task list, утверждения Plan,
//! Insight-блоков (`Explanatory`), миниатюр вложений, карточек Side sessions,
//! предложения «Сохранить файлы в постоянное место…» и Next-step box.

use std::path::Path;

use bflink_code::session::{EntryKind, Session, SideSessionCard};
use bflink_code::util::format_ts;
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{
    appear, chip, elevated, glow_button, live_pill, mix, muted, pill, typing_dots,
};

pub enum ConvAction {
    RunPrompt(String, String), // (session_id, prompt)
    ApprovePlan(String),
    RejectPlan(String),
    SpawnSide(String, SideSessionCard),
    DoSideInline(String, String, String), // (session_id, card_id, prompt)
    OpenSaveScratch(String),
    PickFolder(String),
    CreateBranch(String, String),
    SwapSplit,
    CloseSplit,
    FocusSession(String),
    AddChapter(String),
}

pub fn show(app: &mut App, ui: &mut Ui) {
    // Приёмник перетаскивания сессии из sidebar -> включает Split view.
    let active_id = app.code.active_id.clone();
    let split_id = app.code.split_id.clone();
    let mut actions = Vec::new();

    if let Some(payload) = ui
        .ctx()
        .input(|i| i.pointer.any_released())
        .then(|| egui::DragAndDrop::payload::<String>(ui.ctx()))
        .flatten()
    {
        if *payload != active_id {
            app.code.split_id = Some((*payload).clone());
            egui::DragAndDrop::clear_payload(ui.ctx());
        }
    }

    if let Some(sid) = split_id.filter(|id| app.code.store.get(id).is_some()) {
        let total_w = ui.available_width();
        let half = (total_w - 10.0).max(240.0) * 0.5;
        ui.horizontal_top(|ui| {
            ui.allocate_ui(egui::vec2(half, ui.available_height()), |ui| {
                draw_pane(app, ui, &active_id, true, true, &mut actions);
            });
            ui.separator();
            ui.allocate_ui(egui::vec2(half, ui.available_height()), |ui| {
                draw_pane(app, ui, &sid, false, true, &mut actions);
            });
        });
    } else {
        draw_pane(app, ui, &active_id, true, false, &mut actions);
    }

    for act in actions {
        apply_action(app, act);
    }
}

fn draw_pane(
    app: &mut App,
    ui: &mut Ui,
    session_id: &str,
    is_primary: bool,
    in_split: bool,
    actions: &mut Vec<ConvAction>,
) {
    let Some(session) = app.code.store.get(session_id).cloned() else {
        muted(ui, bflink_i18n::tr("Выберите или создайте сессию слева."));
        return;
    };
    let busy = app.code.is_busy(session_id);
    let stream_text = app
        .code
        .streams
        .get(session_id)
        .map(|s| s.text.clone())
        .unwrap_or_default();
    let stream_reason = app
        .code
        .streams
        .get(session_id)
        .map(|s| s.reasoning.clone())
        .unwrap_or_default();

    // Шапка сессии: название, папка, режим, ветка/PR, оглавление (Chapters), кнопки split.
    egui::Frame::new()
        .fill(theme::BG1)
        .stroke(Stroke::new(
            1.0,
            if is_primary && in_split {
                theme::ACCENT.gamma_multiply(0.45)
            } else {
                theme::LINE
            },
        ))
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        egui::Label::new(RichText::new(&session.title).strong().color(
                            if is_primary {
                                theme::TEXT
                            } else {
                                theme::TEXT2
                            },
                        ))
                        .sense(egui::Sense::click()),
                    )
                    .clicked()
                    && !is_primary
                {
                    actions.push(ConvAction::FocusSession(session.id.clone()));
                }
                pill(ui, theme::SIGNAL, &session.work_mode.label());
                if !session.branch.is_empty() {
                    pill(ui, theme::OK, &session.branch);
                }
                if let Some(pr) = session.pr_number {
                    pill(ui, theme::ACCENT, &format!("PR #{pr}"));
                }
                if session.keep_awake {
                    pill(ui, theme::WARN, "Keep awake");
                }
                if app.code.remote_server.is_some() {
                    pill(ui, theme::OK, "Remote ON");
                }
                if session.is_scratch() {
                    if ui.small_button(bflink_i18n::tr("Выбрать папку…")).clicked() {
                        actions.push(ConvAction::PickFolder(session.id.clone()));
                    }
                    if session.has_scratch_files() && ui.small_button(bflink_i18n::tr("Сохранить файлы…")).clicked()
                    {
                        actions.push(ConvAction::OpenSaveScratch(session.id.clone()));
                    }
                }
                if busy {
                    live_pill(ui, theme::SIGNAL, bflink_i18n::tr("работает"), true);
                }
                if in_split {
                    if ui
                        .small_button("↔")
                        .on_hover_text(bflink_i18n::tr("Поменять местами"))
                        .clicked()
                    {
                        actions.push(ConvAction::SwapSplit);
                    }
                    if !is_primary
                        && ui
                            .small_button("×")
                            .on_hover_text(bflink_i18n::tr("Закрыть Split view"))
                            .clicked()
                    {
                        actions.push(ConvAction::CloseSplit);
                    }
                }
            });

            // Оглавление (Chapters)
            if !session.chapters.is_empty() || is_primary {
                ui.horizontal_wrapped(|ui| {
                    muted(ui, bflink_i18n::tr("Оглавление:"));
                    for ch in &session.chapters {
                        if ui.small_button(&ch.title).clicked() {
                            app.code.jump_to_entry = Some(ch.entry_index);
                        }
                    }
                    if is_primary && ui.small_button(bflink_i18n::tr("+ Глава")).clicked() {
                        actions.push(ConvAction::AddChapter(session.id.clone()));
                    }
                });
            }
        });

    // Предложение имени ветки перед первой правкой.
    if let Some(ref sug) = session.suggested_branch {
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(theme::WARN.gamma_multiply(0.10))
            .stroke(Stroke::new(1.0, theme::WARN.gamma_multiply(0.4)))
            .corner_radius(CornerRadius::same(theme::RADIUS_S))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(bflink_i18n::trs(format!("Предлагаемая ветка для правок: {sug}")))
                            .small()
                            .color(theme::WARN),
                    );
                    if ui.small_button(bflink_i18n::tr("Создать ветку")).clicked() {
                        actions.push(ConvAction::CreateBranch(session.id.clone(), sug.clone()));
                    }
                });
            });
    }

    // Баннер утверждения плана (Plan mode).
    if let Some(ref plan) = session.pending_plan {
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(theme::SIGNAL.gamma_multiply(0.10))
            .stroke(Stroke::new(1.0, theme::SIGNAL.gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(theme::RADIUS_S))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(bflink_i18n::tr("План готов к утверждению"))
                        .strong()
                        .color(theme::SIGNAL),
                );
                ui.add(egui::Label::new(RichText::new(plan).small()).wrap());
                ui.horizontal(|ui| {
                    if glow_button(ui, !busy, bflink_i18n::tr("Утвердить и выполнить")).clicked()
                    {
                        actions.push(ConvAction::ApprovePlan(session.id.clone()));
                    }
                    if ui.button(bflink_i18n::tr("Отклонить план")).clicked() {
                        actions.push(ConvAction::RejectPlan(session.id.clone()));
                    }
                });
            });
    }

    // Закреплённый Task list (под шапкой / над лентой).
    if !session.tasks.is_empty() {
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(theme::BG2)
            .stroke(Stroke::new(1.0, theme::LINE))
            .corner_radius(CornerRadius::same(theme::RADIUS_S))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                let done = session
                    .tasks
                    .iter()
                    .filter(|t| t.status == bflink_code::session::TaskStatus::Done)
                    .count();
                ui.label(
                    RichText::new(bflink_i18n::trs(format!("План задачи ({done}/{})", session.tasks.len())))
                        .small()
                        .strong()
                        .color(theme::TEXT2),
                );
                ui.horizontal_wrapped(|ui| {
                    for t in &session.tasks {
                        let color = match t.status {
                            bflink_code::session::TaskStatus::Done => theme::OK,
                            bflink_code::session::TaskStatus::InProgress => theme::ACCENT,
                            bflink_code::session::TaskStatus::Failed => theme::ERR,
                            bflink_code::session::TaskStatus::Pending => theme::TEXT3,
                        };
                        ui.label(
                            RichText::new(format!("{} {}", t.status.marker(), t.title))
                                .small()
                                .color(color),
                        );
                    }
                });
            });
    }

    ui.add_space(4.0);

    // Лента переписки.
    egui::ScrollArea::vertical()
        .id_salt(("bfcode-conv-scroll", session_id))
        .auto_shrink([false, false])
        .stick_to_bottom(!busy || app.code.jump_to_entry.is_none())
        .show(ui, |ui| {
            if session.entries.is_empty() && !busy {
                welcome_card(ui, &session, actions);
            }
            for (idx, e) in session.entries.iter().enumerate() {
                let jump_target = app.code.jump_to_entry == Some(idx);
                let resp = draw_entry(app, ui, &session, e, actions);
                if jump_target && is_primary {
                    resp.scroll_to_me(Some(egui::Align::TOP));
                    app.code.jump_to_entry = None;
                }
            }

            // Текущий ход: рассуждения (тусклым курсивом) и ответ, который ещё печатается.
            // Один «живой» пузырь на ход: id зависит от числа записей, поэтому новый ход
            // снова плавно появляется, а поток внутри хода не мигает.
            if busy {
                let live_id = egui::Id::unique(("bfcode-live", session_id, session.entries.len()));
                elevated(ui, live_id, theme::SIGNAL, theme::BG1, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("BFCode")
                                .strong()
                                .small()
                                .color(theme::SIGNAL),
                        );
                        let what = if !stream_text.is_empty() {
                            bflink_i18n::tr("печатает")
                        } else if !stream_reason.is_empty() {
                            bflink_i18n::tr("рассуждает")
                        } else {
                            bflink_i18n::tr("думает")
                        };
                        ui.label(RichText::new(what).small().color(theme::TEXT3));
                        typing_dots(ui, theme::SIGNAL);
                    });
                    if !stream_reason.is_empty() {
                        let tail: String = {
                            let n = stream_reason.chars().count();
                            stream_reason.chars().skip(n.saturating_sub(600)).collect()
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(tail).small().italics().color(theme::TEXT3),
                            )
                            .wrap(),
                        );
                    }
                    if !stream_text.is_empty() {
                        render_rich_text(ui, &stream_text);
                    }
                });
            }

            // Next-step box в конце хода.
            if !busy {
                if let Some(ref ns) = session.next_steps {
                    ui.add_space(4.0);
                    let ns_id =
                        egui::Id::unique(("bfcode-next", session_id, session.entries.len()));
                    elevated(ui, ns_id, theme::ACCENT, theme::BG2, |ui| {
                        ui.label(
                            RichText::new(&ns.summary)
                                .small()
                                .strong()
                                .color(theme::TEXT),
                        );
                        ui.horizontal_wrapped(|ui| {
                            for (i, btn) in ns.actions.iter().enumerate() {
                                let clicked = if i == 0 {
                                    glow_button(ui, true, &btn.label).clicked()
                                } else {
                                    chip(ui, &btn.label, false).clicked()
                                };
                                if clicked {
                                    actions.push(ConvAction::RunPrompt(
                                        session.id.clone(),
                                        btn.prompt.clone(),
                                    ));
                                }
                            }
                        });
                    });
                }
            }
        });
}

fn welcome_card(ui: &mut Ui, s: &Session, actions: &mut Vec<ConvAction>) {
    ui.add_space(8.0);
    elevated(
        ui,
        egui::Id::unique(("bfcode-welcome", &s.id)),
        theme::ACCENT,
        theme::BG1,
        |ui| {
            ui.label(
                RichText::new("BFCode")
                    .strong()
                    .size(20.0)
                    .color(theme::ACCENT),
            );
            ui.label(
            RichText::new(bflink_i18n::tr("Агент для кода, документов, таблиц, текстов, картинок и архивов — на ваших локальных моделях."))
                .color(theme::TEXT2),
        );
            if s.is_scratch() {
                ui.add_space(2.0);
                muted(ui, bflink_i18n::tr("Сессия без папки (временная): при удалении сессии папка тоже удаляется. Файлы можно сохранить в постоянное место."));
            }
            ui.add_space(8.0);
            // быстрые старты: каждый — готовый запрос, который запускает подходящий скилл и инструменты
            let starters: [(&str, &str, &str); 6] = [
            (bflink_i18n::tr("Обзор проекта"), bflink_i18n::tr("Объясни устройство проекта"), bflink_i18n::tr("Сделай обзор проекта: tree, outline главных файлов, стек и точки входа. Коротко.")),
            (bflink_i18n::tr("Найти TODO"), bflink_i18n::tr("Метки TODO/FIXME"), "/todo-report"),
            (bflink_i18n::tr("Что изменилось"), bflink_i18n::tr("Последние коммиты"), "/what-changed"),
            (bflink_i18n::tr("Состояние ПК"), bflink_i18n::tr("ЦП, память, GPU, диски"), "/pc-health"),
            (bflink_i18n::tr("Модели GGUF"), bflink_i18n::tr("Подобрать параметры llama.cpp"), "/llm-tune"),
            (bflink_i18n::tr("Ошибки Arma 3"), bflink_i18n::tr("Разбор свежего RPT"), "/rpt"),
        ];
            let gap = 8.0;
            let full = ui.available_width();
            let cols = if full > 640.0 { 3 } else { 2 };
            let w = ((full - gap * (cols as f32 - 1.0)) / cols as f32).floor();
            // явные ряды: в horizontal_wrapped элементы разной высоты встают «лесенкой»
            for (row, chunk) in starters.chunks(cols).enumerate() {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
                    for (j, (title, hint, prompt)) in chunk.iter().enumerate() {
                        let i = row * cols + j;
                        let tile_id = egui::Id::unique(("bfcode-starter", &s.id, i));
                        let r = ui
                            .allocate_ui_with_layout(
                                egui::vec2(w, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_width(w);
                                    elevated(ui, tile_id, theme::SIGNAL, theme::BG2, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(*title).strong().color(theme::TEXT),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(*hint).small().color(theme::TEXT3),
                                            )
                                            .truncate(),
                                        );
                                    })
                                },
                            )
                            .inner;
                        if ui
                            .interact(r.response.rect, tile_id.with("click"), egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            actions
                                .push(ConvAction::RunPrompt(s.id.clone(), (*prompt).to_string()));
                        }
                    }
                });
            }
            ui.add_space(6.0);
            muted(ui, bflink_i18n::tr("/ — команды и скиллы, @путь — файл в запрос, Ctrl+Enter — отправить. Файлы можно перетащить в окно."));
        },
    );
}

fn draw_entry(
    app: &mut App,
    ui: &mut Ui,
    session: &Session,
    e: &bflink_code::session::TranscriptEntry,
    actions: &mut Vec<ConvAction>,
) -> egui::Response {
    let ts = format_ts(e.timestamp);
    let id = egui::Id::unique(("bfcode-entry", &session.id, &e.id));
    let r = match e.kind {
        EntryKind::Chapter => {
            ui.add_space(8.0);
            let shown = appear(ui.ctx(), id, 0.3);
            let resp = ui
                .horizontal(|ui| {
                    ui.multiply_opacity(shown);
                    let w = ((ui.available_width() - 160.0) * 0.5).max(10.0) * shown;
                    let (line, _) =
                        ui.allocate_exact_size(egui::vec2(w, 12.0), egui::Sense::hover());
                    ui.painter().hline(
                        line.x_range(),
                        line.center().y,
                        Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.4)),
                    );
                    ui.label(RichText::new(&e.text).strong().small().color(theme::ACCENT));
                    let (line, _) =
                        ui.allocate_exact_size(egui::vec2(w, 12.0), egui::Sense::hover());
                    ui.painter().hline(
                        line.x_range(),
                        line.center().y,
                        Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.4)),
                    );
                })
                .response;
            ui.add_space(4.0);
            resp
        }
        EntryKind::User => {
            elevated(ui, id, theme::ACCENT, theme::BG1, |ui| {
                speaker(ui, bflink_i18n::tr("Вы"), theme::ACCENT, &ts);
                if !e.attachments.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for att in &e.attachments {
                            draw_att_chip(app, ui, att);
                        }
                    });
                }
                render_rich_text(ui, &e.text);
            })
            .response
        }
        EntryKind::Assistant => {
            elevated(ui, id, theme::SIGNAL, theme::BG1, |ui| {
                speaker(ui, "BFCode", theme::SIGNAL, &ts);
                render_rich_text(ui, &e.text);
                if e.offer_save_scratch && session.is_scratch() {
                    ui.add_space(4.0);
                    if chip(ui, bflink_i18n::tr("Сохранить файлы в постоянное место…"), false).clicked()
                    {
                        actions.push(ConvAction::OpenSaveScratch(session.id.clone()));
                    }
                }
            })
            .response
        }
        EntryKind::Insight => {
            elevated(
                ui,
                id,
                theme::WARN,
                mix(theme::BG1, theme::WARN, 0.05),
                |ui| {
                    ui.label(
                        RichText::new("● Insight")
                            .strong()
                            .small()
                            .color(theme::WARN),
                    );
                    ui.add(egui::Label::new(RichText::new(&e.text).color(theme::TEXT)).wrap());
                },
            )
            .response
        }
        EntryKind::Step => step_row(ui, id, &e.text),
        EntryKind::Reasoning => {
            ui.collapsing(
                RichText::new(bflink_i18n::tr("Рассуждения")).small().color(theme::TEXT3),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&e.text).small().italics().color(theme::TEXT3),
                        )
                        .wrap(),
                    );
                },
            )
            .header_response
        }
        EntryKind::Error => {
            elevated(
                ui,
                id,
                theme::ERR,
                mix(theme::BG1, theme::ERR, 0.07),
                |ui| {
                    ui.label(RichText::new(bflink_i18n::tr("Ошибка")).strong().small().color(theme::ERR));
                    ui.add(egui::Label::new(RichText::new(&e.text).color(theme::TEXT)).wrap());
                },
            )
            .response
        }
        EntryKind::CompactMarker | EntryKind::System => {
            let shown = appear(ui.ctx(), id, 0.25);
            ui.scope(|ui| {
                ui.multiply_opacity(shown);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("· {}", e.text))
                            .small()
                            .italics()
                            .color(theme::TEXT3),
                    )
                    .wrap(),
                )
            })
            .inner
        }
        EntryKind::AgentMessage => {
            elevated(ui, id, theme::OK, theme::BG2, |ui| {
                let from = e.agent_from.as_deref().unwrap_or(bflink_i18n::tr("агент"));
                ui.label(
                    RichText::new(bflink_i18n::trs(format!("Отчёт от сессии {from}")))
                        .small()
                        .strong()
                        .color(theme::OK),
                );
                ui.add(egui::Label::new(&e.text).wrap());
            })
            .response
        }
        EntryKind::SideSession => {
            if let Some(ref card) = e.side_card {
                elevated(ui, id, theme::ACCENT, theme::BG2, |ui| {
                    ui.label(
                        RichText::new(bflink_i18n::trs(format!("Новая задача: {}", card.title)))
                            .strong()
                            .color(theme::ACCENT),
                    );
                    if !card.reason.is_empty() {
                        muted(ui, &card.reason);
                    }
                    ui.add(
                        egui::Label::new(RichText::new(&card.prompt).small().color(theme::TEXT2))
                            .wrap(),
                    );
                    if let Some(ref rep) = card.report {
                        ui.label(
                            RichText::new(bflink_i18n::trs(format!("Отчёт: {rep}")))
                                .small()
                                .color(theme::OK),
                        );
                    }
                    ui.horizontal(|ui| {
                        if card.status == "suggested" {
                            if glow_button(ui, true, bflink_i18n::tr("Запустить отдельно")).clicked()
                            {
                                actions
                                    .push(ConvAction::SpawnSide(session.id.clone(), card.clone()));
                            }
                            if ui.button(bflink_i18n::tr("Сделай здесь")).clicked() {
                                actions.push(ConvAction::DoSideInline(
                                    session.id.clone(),
                                    card.id.clone(),
                                    card.prompt.clone(),
                                ));
                            }
                        } else {
                            pill(ui, theme::SIGNAL, &card.status);
                        }
                    });
                })
                .response
            } else {
                ui.add(egui::Label::new(&e.text).wrap())
            }
        }
    };
    ui.add_space(6.0);
    r
}

/// Подпись автора сообщения: цветная метка, имя и время.
fn speaker(ui: &mut Ui, name: &str, color: egui::Color32, ts: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.5, color);
        ui.painter()
            .circle_filled(dot.center(), 6.5, color.gamma_multiply(0.15));
        ui.label(RichText::new(name).strong().small().color(color));
        ui.label(RichText::new(ts).small().color(theme::TEXT3));
    });
}

/// Шаг агента: строка с меткой слева, плавно проявляется.
fn step_row(ui: &mut Ui, id: egui::Id, text: &str) -> egui::Response {
    let shown = appear(ui.ctx(), id, 0.22);
    ui.scope(|ui| {
        ui.multiply_opacity(shown);
        ui.horizontal(|ui| {
            ui.add_space(14.0 + (1.0 - shown) * 12.0);
            let (rail, _) = ui.allocate_exact_size(egui::vec2(3.0, 16.0), egui::Sense::hover());
            ui.painter().rect_filled(
                rail,
                CornerRadius::same(2),
                theme::SIGNAL.gamma_multiply(0.55),
            );
            egui::Frame::new()
                .fill(theme::BG1)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(text).monospace().small().color(theme::TEXT2),
                        )
                        .wrap(),
                    );
                });
        })
        .response
    })
    .inner
}

fn draw_att_chip(app: &mut App, ui: &mut Ui, att: &bflink_code::session::AttachmentRef) {
    egui::Frame::new()
        .fill(theme::BG2)
        .stroke(Stroke::new(1.0, theme::LINE2))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                if att.kind == "image" {
                    if let Some(tex) =
                        app.code
                            .get_or_load_thumb(ui.ctx(), Path::new(&att.path), 140)
                    {
                        ui.add(
                            egui::Image::new(&tex)
                                .max_size(egui::vec2(140.0, 96.0))
                                .corner_radius(CornerRadius::same(4)),
                        );
                    }
                }
                ui.label(RichText::new(&att.name).small().strong().color(theme::TEXT));
                if !att.summary.is_empty() {
                    muted(ui, &att.summary);
                }
            });
        });
}

/// Простой рендер Markdown: заголовки, цитаты и огороженные блоки кода ```...```.
fn render_rich_text(ui: &mut Ui, text: &str) {
    let mut in_code = false;
    let mut code_buf = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if in_code {
                egui::Frame::new()
                    .fill(theme::BG_INPUT)
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(code_buf.trim_end()).monospace().small(),
                            )
                            .wrap(),
                        );
                    });
                code_buf.clear();
                in_code = false;
            } else {
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_buf.push_str(line);
            code_buf.push('\n');
        } else if let Some(h) = line.strip_prefix("### ") {
            ui.label(RichText::new(h).strong().color(theme::TEXT));
        } else if let Some(h) = line.strip_prefix("## ") {
            ui.label(RichText::new(h).strong().size(14.5).color(theme::TEXT));
        } else if let Some(h) = line.strip_prefix("# ") {
            ui.label(RichText::new(h).strong().size(16.0).color(theme::ACCENT));
        } else if let Some(q) = line.strip_prefix("> ") {
            ui.label(
                RichText::new(format!("| {q}"))
                    .italics()
                    .color(theme::TEXT2),
            );
        } else {
            ui.add(egui::Label::new(RichText::new(line).color(theme::TEXT)).wrap());
        }
    }
    if in_code && !code_buf.is_empty() {
        egui::Frame::new()
            .fill(theme::BG_INPUT)
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(RichText::new(code_buf.trim_end()).monospace().small()).wrap(),
                );
            });
    }
}

fn apply_action(app: &mut App, act: ConvAction) {
    match act {
        ConvAction::RunPrompt(id, prompt) => {
            app.code.select_session(&id);
            super::run_quick_prompt(app, &id, prompt);
        }
        ConvAction::ApprovePlan(id) => super::approve_plan(app, &id),
        ConvAction::RejectPlan(id) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                s.pending_plan = None;
                s.push(EntryKind::System, bflink_i18n::tr("План отклонён."));
            }
            let _ = app.code.store.save_by_id(&id);
        }
        ConvAction::SpawnSide(parent_id, card) => super::spawn_side_session(app, &parent_id, card),
        ConvAction::DoSideInline(id, card_id, prompt) => {
            if let Some(s) = app.code.store.get_mut(&id) {
                for e in &mut s.entries {
                    if let Some(ref mut c) = e.side_card {
                        if c.id == card_id {
                            c.status = "inline".into();
                        }
                    }
                }
            }
            let _ = app.code.store.save_by_id(&id);
            super::run_quick_prompt(app, &id, prompt);
        }
        ConvAction::OpenSaveScratch(id) => {
            app.code.save_scratch_modal = Some(id);
        }
        ConvAction::PickFolder(id) => {
            if let Some(dir) = rfd::FileDialog::new()
                .set_title(bflink_i18n::tr("Выберите папку проекта"))
                .pick_folder()
            {
                if let Some(s) = app.code.store.get_mut(&id) {
                    s.root_dir = Some(dir.to_string_lossy().into_owned());
                    s.updated_at = bflink_code::util::now_unix();
                }
                let _ = app.code.store.save_by_id(&id);
                app.code.refresh_git();
            }
        }
        ConvAction::CreateBranch(id, branch) => {
            if let Some(dir) = app.code.store.get(&id).map(|s| s.working_dir()) {
                match bflink_code::git_ops::create_branch(&dir, &branch) {
                    Ok(_) => {
                        if let Some(s) = app.code.store.get_mut(&id) {
                            s.branch = branch.clone();
                            s.suggested_branch = None;
                            s.push(
                                EntryKind::System,
                                bflink_i18n::trs(format!("Создана и активна ветка {branch}")),
                            );
                        }
                        let _ = app.code.store.save_by_id(&id);
                        app.code.refresh_git();
                    }
                    Err(e) => app.code.note = e,
                }
            }
        }
        ConvAction::SwapSplit => {
            if let Some(sid) = app.code.split_id.take() {
                let old = std::mem::replace(&mut app.code.active_id, sid);
                app.code.split_id = Some(old);
            }
        }
        ConvAction::CloseSplit => app.code.split_id = None,
        ConvAction::FocusSession(id) => app.code.select_session(&id),
        ConvAction::AddChapter(id) => {
            app.code.chapter_modal = Some((id, String::new()));
        }
    }
}
