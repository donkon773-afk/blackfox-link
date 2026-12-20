//! Правая док-панель BFCode с 8 вкладками:
//! Diff, Файлы (с переходом к строке, редактором и предпросмотром медиа/документов/таблиц/архивов),
//! Терминал (мульти-вкладки), Задачи/Артефакты, Браузер (`launch.json` + живой скриншот/DOM/viewport/theme),
//! Git/PR (`/ship`, `/steward`, `/code-review`, `/security-review`, Worktrees),
//! Расширения (MCP stdio, скиллы, субагенты, хуки, плагины, `BFCODE.md`/`CLAUDE.md`, память),
//! Ещё (Настройки, Облако/API, SSH, Пресеты, Remote Control + QR, Computer Use, `/schedule`, `/loop`, токены и диск).

use std::fs;
use std::path::{Path, PathBuf};

use bflink_code::attachments::{
    extract_archive, extract_document_text, list_archive, read_spreadsheet_preview,
};
use bflink_code::automation::{
    cleanup_orphan_scratch, cookies_path, disk_usage, list_windows,
    load_launch_targets, open_external, write_launch_template, AppAccessLevel, ScheduleJob, Viewport,
};
use bflink_code::git_ops;
use bflink_code::providers::{EnvPreset, SshProfile};
use bflink_code::session::{Effort, OutputStyle, PermissionMode, WorkMode};
use bflink_code::util::{bfcode_home, decode_text_bytes, fmt_bytes, format_ts, new_id};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Ui};

use super::DockTab;
use crate::app::App;
use crate::theme;
use crate::widgets::{muted, pill, primary, segmented};

pub fn show(app: &mut App, ui: &mut Ui) {
    let mut tab = app.code.dock_tab;
    if segmented(
        ui,
        "bfcode-dock-tabs",
        &mut tab,
        &[
            (DockTab::Diff, "Diff"),
            (DockTab::Files, bflink_i18n::tr("Файлы")),
            (DockTab::Terminal, bflink_i18n::tr("Терминал")),
            (DockTab::Tasks, bflink_i18n::tr("Задачи")),
            (DockTab::Browser, bflink_i18n::tr("Браузер")),
            (DockTab::Git, "Git/PR"),
            (DockTab::Extensions, bflink_i18n::tr("Расширения")),
            (DockTab::More, bflink_i18n::tr("Ещё")),
        ],
    ) {
        app.code.dock_tab = tab;
        if tab == DockTab::Diff || tab == DockTab::Git {
            app.code.refresh_git();
        } else if tab == DockTab::Files && app.code.file_list.is_empty() {
            app.code.refresh_files();
        }
    }
    ui.add_space(6.0);

    match app.code.dock_tab {
        DockTab::Diff => show_diff(app, ui),
        DockTab::Files => show_files(app, ui),
        DockTab::Terminal => show_terminal(app, ui),
        DockTab::Tasks => show_tasks_artifacts(app, ui),
        DockTab::Browser => show_browser(app, ui),
        DockTab::Git => show_git(app, ui),
        DockTab::Extensions => show_extensions(app, ui),
        DockTab::More => show_more(app, ui),
    }
}

fn show_diff(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if ui.small_button(bflink_i18n::tr("Обновить")).clicked() {
            app.code.refresh_git();
        }
        let st = bflink_code::diff_stats(&app.code.git_diff_text);
        muted(ui, bflink_i18n::trs(format!("{} файл · +{} / -{}", st.files, st.added, st.removed)));
    });
    let active_id = app.code.active_id.clone();
    let changes = app
        .code
        .store
        .get(&active_id)
        .map(|s| s.changes.clone())
        .unwrap_or_default();
    let work_dir = app.code.active_working_dir();

    egui::ScrollArea::vertical()
        .id_salt("bfcode-diff-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if !changes.is_empty() {
                ui.label(RichText::new(bflink_i18n::tr("Изменения сессии")).strong().small().color(theme::ACCENT));
                for ch in changes.iter().rev() {
                    ui.collapsing(format!("{} · {}", ch.action, ch.path), |ui| {
                        render_diff(ui, &ch.diff);
                        if ui.small_button(bflink_i18n::tr("Откатить файл (git)")).clicked() {
                            if let Err(e) = git_ops::revert_file(&work_dir, &ch.path) {
                                app.code.note = e;
                            } else {
                                app.code.refresh_git();
                            }
                        }
                    });
                }
                ui.separator();
            }
            ui.label(RichText::new("Git diff").strong().small().color(theme::SIGNAL));
            if app.code.git_diff_text.trim().is_empty() {
                muted(ui, bflink_i18n::tr("Нет незакоммиченных изменений."));
            } else {
                render_diff(ui, &app.code.git_diff_text);
            }
        });
}

fn render_diff(ui: &mut Ui, diff: &str) {
    egui::Frame::new()
        .fill(theme::BG_INPUT)
        .inner_margin(Margin::same(6))
        .corner_radius(CornerRadius::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for line in diff.lines().take(500) {
                let color = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") || line.starts_with("diff ") {
                    theme::SIGNAL
                } else if line.starts_with('+') {
                    theme::OK
                } else if line.starts_with('-') {
                    theme::ERR
                } else {
                    theme::TEXT2
                };
                ui.add(egui::Label::new(RichText::new(line).monospace().small().color(color)).wrap());
            }
        });
}

fn show_files(app: &mut App, ui: &mut Ui) {
    let work_dir = app.code.active_working_dir();
    ui.horizontal(|ui| {
        if ui.small_button(bflink_i18n::tr("Обновить")).clicked() {
            app.code.refresh_files();
        }
        ui.add(
            egui::TextEdit::singleline(&mut app.code.file_filter)
                .desired_width(140.0)
                .hint_text(bflink_i18n::tr("Фильтр…")),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.code.file_goto_line)
                .desired_width(52.0)
                .hint_text(bflink_i18n::tr(":стр")),
        );
        if ui.small_button("→").on_hover_text(bflink_i18n::tr("Перейти к строке")).clicked() {
            if let Ok(n) = app.code.file_goto_line.trim().trim_start_matches(':').parse::<usize>() {
                app.code.file_target_line = Some(n);
            }
        }
    });
    let filter = app.code.file_filter.to_lowercase();
    egui::ScrollArea::vertical()
        .id_salt("bfcode-files-list")
        .max_height(180.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let list = app.code.file_list.clone();
            for rel in list.iter().filter(|f| filter.is_empty() || f.to_lowercase().contains(&filter)).take(250) {
                let sel = app.code.selected_file.as_deref() == Some(rel.as_str());
                if ui.selectable_label(sel, RichText::new(rel).small().monospace()).clicked() {
                    let full = work_dir.join(rel);
                    open_file_preview(app, rel, &full);
                }
            }
            if list.is_empty() {
                muted(ui, bflink_i18n::tr("Папка пуста или не просканирована."));
            }
        });
    ui.separator();

    if let Some(rel) = app.code.selected_file.clone() {
        let full = work_dir.join(&rel);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&rel).strong().small().color(theme::ACCENT));
            if ui.small_button(bflink_i18n::tr("Открыть внешне")).clicked() {
                let _ = open_external(&full.to_string_lossy());
            }
            if app.code.file_is_text && ui.small_button(bflink_i18n::tr("Сохранить")).clicked() {
                if let Err(e) = fs::write(&full, app.code.file_editor.as_bytes()) {
                    app.code.note = bflink_i18n::trs(format!("Ошибка сохранения: {e}"));
                } else {
                    app.code.note = bflink_i18n::trs(format!("Сохранён {rel}"));
                    app.code.refresh_git();
                }
            }
        });
        let (kind, _) = bflink_code::attachments::classify(&full);
        match kind {
            bflink_code::attachments::AttachmentKind::Image => {
                if let Some(tex) = app.code.get_or_load_thumb(ui.ctx(), &full, 420) {
                    ui.add(egui::Image::new(&tex).max_width(ui.available_width()).max_height(320.0));
                } else {
                    muted(ui, bflink_i18n::tr("Не удалось декодировать изображение."));
                }
            }
            bflink_code::attachments::AttachmentKind::Archive => {
                if ui.small_button(bflink_i18n::tr("Распаковать в папку extracted/")).clicked() {
                    match extract_archive(&full, &work_dir.join("extracted")) {
                        Ok(n) => {
                            app.code.note = bflink_i18n::trs(format!("Распаковано {n} файлов"));
                            app.code.refresh_files();
                        }
                        Err(e) => app.code.note = e,
                    }
                }
                egui::ScrollArea::vertical().id_salt("bfcode-arch").show(ui, |ui| {
                    for line in app.code.file_editor.lines() {
                        ui.label(RichText::new(line).monospace().small());
                    }
                });
            }
            _ => {
                let target_line = app.code.file_target_line.take();
                egui::ScrollArea::both()
                    .id_salt("bfcode-file-view")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if app.code.file_is_text {
                            ui.add(
                                egui::TextEdit::multiline(&mut app.code.file_editor)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(18),
                            );
                        } else {
                            for (i, line) in app.code.file_editor.lines().enumerate() {
                                let ln = i + 1;
                                let mark = target_line == Some(ln);
                                let resp = ui.label(
                                    RichText::new(format!("{ln:>4}  {line}"))
                                        .monospace()
                                        .small()
                                        .color(if mark { theme::ACCENT } else { theme::TEXT2 }),
                                );
                                if mark {
                                    resp.scroll_to_me(Some(egui::Align::Center));
                                }
                            }
                        }
                    });
            }
        }
    } else {
        muted(ui, bflink_i18n::tr("Выберите файл для просмотра, правки или предпросмотра."));
    }
}

pub(super) fn open_file_preview(app: &mut App, rel: &str, full: &Path) {
    app.code.selected_file = Some(rel.to_string());
    let (kind, _) = bflink_code::attachments::classify(full);
    match kind {
        bflink_code::attachments::AttachmentKind::Text => {
            app.code.file_is_text = true;
            app.code.file_editor = fs::read(full)
                .map(|b| decode_text_bytes(&b))
                .unwrap_or_else(|e| bflink_i18n::trs(format!("Ошибка: {e}")));
        }
        bflink_code::attachments::AttachmentKind::Spreadsheet => {
            app.code.file_is_text = false;
            app.code.file_editor = match read_spreadsheet_preview(full, None, 150) {
                Ok(sh) => {
                    let mut out = bflink_i18n::trs(format!("Листы: {} | Всего строк: {}\n\n", sh.sheets.join(", "), sh.total_rows));
                    for r in sh.rows {
                        out.push_str(&r.join(" | "));
                        out.push('\n');
                    }
                    out
                }
                Err(e) => e,
            };
        }
        bflink_code::attachments::AttachmentKind::Document => {
            app.code.file_is_text = false;
            app.code.file_editor = extract_document_text(full, 20_000).unwrap_or_else(|e| e);
        }
        bflink_code::attachments::AttachmentKind::Archive => {
            app.code.file_is_text = false;
            app.code.file_editor = match list_archive(full) {
                Ok(entries) => entries
                    .iter()
                    .map(|e| format!("{} ({})", e.name, fmt_bytes(e.size)))
                    .collect::<Vec<_>>()
                    .join("\n"),
                Err(e) => e,
            };
        }
        _ => {
            app.code.file_is_text = false;
            app.code.file_editor = bflink_i18n::tr("Предпросмотр двоичного файла недоступен.").into();
        }
    }
}

fn show_terminal(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let active_idx = app.code.active_term_tab;
        for (i, t) in app.code.terminals.iter().enumerate() {
            if ui.selectable_label(i == active_idx, &t.title).clicked() {
                app.code.active_term_tab = i;
            }
        }
        if ui.small_button("+").on_hover_text(bflink_i18n::tr("Новая вкладка терминала")).clicked() {
            let n = app.code.terminals.len() + 1;
            app.code.terminals.push(super::TerminalTab {
                id: n,
                title: format!("PS #{n}"),
                cmd_input: String::new(),
                output: String::new(),
                running: false,
            });
            app.code.active_term_tab = app.code.terminals.len() - 1;
        }
    });
    let idx = app.code.active_term_tab.min(app.code.terminals.len().saturating_sub(1));
    let cwd = app.code.active_working_dir();
    let mut spawn_cmd: Option<(usize, String)> = None;
    let mut ask_error: Option<String> = None;
    let mut do_clear = false;
    if let Some(tab) = app.code.terminals.get_mut(idx) {
        let tab_id = tab.id;
        let running = tab.running;
        let output_copy = tab.output.clone();
        ui.horizontal(|ui| {
            let enter = ui
                .add(
                    egui::TextEdit::singleline(&mut tab.cmd_input)
                        .desired_width(ui.available_width() - 95.0)
                        .hint_text(bflink_i18n::tr("Команда PowerShell…")),
                )
                .lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let cmd_text = tab.cmd_input.trim().to_string();
            if (ui.add_enabled(!running && !cmd_text.is_empty(), egui::Button::new("Run")).clicked() || enter)
                && !running
                && !cmd_text.is_empty()
            {
                tab.running = true;
                tab.output.push_str(&format!("> {cmd_text}\n"));
                tab.cmd_input.clear();
                spawn_cmd = Some((tab_id, cmd_text));
            }
            if running {
                ui.spinner();
            }
        });
        ui.horizontal(|ui| {
            if ui.small_button(bflink_i18n::tr("Спросить агента об ошибке")).clicked() && !output_copy.trim().is_empty() {
                let tail: String = output_copy
                    .chars()
                    .rev()
                    .take(2000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                ask_error = Some(tail);
            }
            if ui.small_button(bflink_i18n::tr("Очистить")).clicked() {
                do_clear = true;
            }
        });
        egui::ScrollArea::vertical()
            .id_salt(("bfcode-term-out", tab_id))
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(theme::BG_INPUT)
                    .inner_margin(Margin::same(8))
                    .corner_radius(CornerRadius::same(6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(if output_copy.is_empty() {
                                    bflink_i18n::tr("Готов. Введите команду PowerShell.")
                                } else {
                                    &output_copy
                                })
                                .monospace()
                                .small(),
                            )
                            .wrap(),
                        );
                    });
            });
    }
    if do_clear {
        if let Some(t) = app.code.terminals.get_mut(idx) {
            t.output.clear();
        }
    }
    if let Some(tail) = ask_error {
        let active_id = app.code.active_id.clone();
        super::run_quick_prompt(
            app,
            &active_id,
            bflink_i18n::trs(format!("Что за ошибка у меня в терминале? Помоги исправить:\n```\n{tail}\n```")),
        );
    }
    if let Some((tab_id, cmd_text)) = spawn_cmd {
        app.tx.spawn(move |tx| {
            let res = bflink_code::util::run_cmd(
                "powershell",
                &["-NoProfile".into(), "-Command".into(), cmd_text],
                Some(&cwd),
                None,
                std::time::Duration::from_secs(90),
                None,
            );
            let text = match res {
                Ok(o) => format!("{}\n[exit={}]\n", o.combined(), o.code),
                Err(e) => bflink_i18n::trs(format!("Ошибка: {e}\n")),
            };
            tx.send(crate::worker::Msg::CodeTerminalOut(tab_id, text));
        });
    }
}

fn show_tasks_artifacts(app: &mut App, ui: &mut Ui) {
    let active_id = app.code.active_id.clone();
    let Some(s) = app.code.store.get(&active_id).cloned() else {
        return;
    };
    egui::ScrollArea::vertical()
        .id_salt("bfcode-tasks-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(RichText::new(bflink_i18n::tr("Задачи (Task list)")).strong().small().color(theme::ACCENT));
            if s.tasks.is_empty() {
                muted(ui, bflink_i18n::tr("Список задач пока пуст."));
            } else {
                for t in &s.tasks {
                    ui.label(RichText::new(format!("{} {}", t.status.marker(), t.title)).small());
                }
            }
            ui.separator();
            ui.label(RichText::new(bflink_i18n::tr("Артефакты (приватные по умолчанию)")).strong().small().color(theme::SIGNAL));
            if s.artifacts.is_empty() {
                muted(ui, bflink_i18n::tr("Нет опубликованных HTML/MD/документ-артефактов."));
            } else {
                let mut open_url = None;
                let mut browser_url = None;
                let mut install_id = None;
                for art in &s.artifacts {
                    egui::Frame::new()
                        .fill(theme::BG2)
                        .stroke(Stroke::new(1.0, theme::LINE))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&art.title).strong().small());
                            muted(ui, format!("{} · {}", art.kind, if art.private { bflink_i18n::tr("приватный") } else { bflink_i18n::tr("общий") }));
                            if let Some(ref sc) = art.installed_shortcut {
                                muted(ui, bflink_i18n::trs(format!("Ярлык: {sc}")));
                            }
                            ui.horizontal_wrapped(|ui| {
                                if ui.small_button(bflink_i18n::tr("Открыть")).clicked() {
                                    open_url = Some(art.path.clone());
                                }
                                if ui.small_button(bflink_i18n::tr("В Browser")).clicked() {
                                    browser_url = Some(art.path.clone());
                                }
                                if ui.small_button(bflink_i18n::tr("Как приложение Windows")).clicked() {
                                    install_id = Some(art.id.clone());
                                }
                            });
                        });
                    ui.add_space(4.0);
                }
                if let Some(u) = open_url {
                    let _ = open_external(&u);
                }
                if let Some(u) = browser_url {
                    app.code.browser_url = u;
                    app.code.dock_tab = DockTab::Browser;
                    super::refresh_browser(app);
                }
                if let Some(aid) = install_id {
                    super::install_artifact(app, &active_id, &aid);
                }
            }
            ui.separator();
            ui.label(RichText::new(bflink_i18n::tr("Активные сессии (ListAgents / SendMessage)")).strong().small().color(theme::OK));
            for other in app.code.store.sessions.iter().filter(|x| x.id != active_id && !x.archived).take(10) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&other.title).small());
                    if ui.small_button(bflink_i18n::tr("Открыть")).clicked() {
                        app.code.split_id = Some(other.id.clone());
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut app.code.peer_msg_text).desired_width(150.0).hint_text(bflink_i18n::tr("Сообщение в Split-сессию…")));
                if ui.small_button(bflink_i18n::tr("Отправить")).clicked() {
                    if let Some(target) = app.code.split_id.clone() {
                        let txt = std::mem::take(&mut app.code.peer_msg_text);
                        if !txt.trim().is_empty() {
                            if let Some(ts) = app.code.store.get_mut(&target) {
                                let idx = ts.push(bflink_code::session::EntryKind::AgentMessage, txt);
                                ts.entries[idx].agent_from = Some(s.title.clone());
                                ts.unread = true;
                            }
                            let _ = app.code.store.save_by_id(&target);
                        }
                    } else {
                        app.code.note = bflink_i18n::tr("Откройте целевую сессию в Split view").into();
                    }
                }
            });
        });
}

fn show_browser(app: &mut App, ui: &mut Ui) {
    let work_dir = app.code.active_working_dir();
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.code.browser_url)
                .desired_width(ui.available_width() - 70.0)
                .hint_text(bflink_i18n::tr("http://127.0.0.1:8000 или путь.html")),
        );
        if ui
            .add_enabled(!app.code.browser_busy, egui::Button::new("Go"))
            .clicked()
        {
            super::refresh_browser(app);
        }
    });
    ui.horizontal_wrapped(|ui| {
        for vp in [Viewport::Desktop, Viewport::Tablet, Viewport::Mobile] {
            if ui.selectable_label(app.code.browser_viewport == vp, vp.label()).clicked() {
                app.code.browser_viewport = vp;
            }
        }
        ui.toggle_value(&mut app.code.browser_dark, "Dark");
        if ui.small_button("Chrome/Edge").clicked() {
            let _ = open_external(&app.code.browser_url);
        }
        if ui.small_button("Cookies").clicked() {
            let p = cookies_path();
            let _ = open_external(&p.parent().unwrap_or(&p).to_string_lossy());
        }
    });
    // launch.json dev-серверы
    let targets = load_launch_targets(&work_dir);
    ui.horizontal_wrapped(|ui| {
        for t in targets {
            if ui.small_button(format!("> {}", t.name)).clicked() {
                app.code.browser_url = t.url.clone();
                match bflink_code::automation::RunningLaunch::start(t, &work_dir) {
                    Ok(proc_h) => {
                        app.code.running_launch = Some(proc_h);
                        app.code.note = bflink_i18n::tr("Dev-сервер запущен").into();
                    }
                    Err(e) => app.code.note = e,
                }
            }
        }
        if app.code.running_launch.is_some() && ui.small_button(bflink_i18n::tr("Стоп сервер")).clicked() {
            app.code.running_launch = None;
        }
        if ui.small_button("launch.json").on_hover_text(bflink_i18n::tr("Создать шаблон .bfcode/launch.json")).clicked() {
            if let Ok(p) = write_launch_template(&work_dir) {
                app.code.note = bflink_i18n::trs(format!("Создан {}", p.display()));
            }
        }
    });
    ui.horizontal(|ui| {
        for (i, label) in [bflink_i18n::tr("Превью"), "DOM", bflink_i18n::tr("Консоль"), bflink_i18n::tr("Сеть")].iter().enumerate() {
            if ui.selectable_label(app.code.browser_subtab == i, *label).clicked() {
                app.code.browser_subtab = i;
            }
        }
        if app.code.browser_busy {
            ui.spinner();
        }
    });
    ui.separator();
    match app.code.browser_subtab {
        0 => {
            if let Some(tex) = app.code.browser_tex.clone() {
                egui::ScrollArea::both().id_salt("bfcode-br-img").show(ui, |ui| {
                    ui.add(egui::Image::new(&tex).max_width(ui.available_width()));
                });
            } else {
                muted(ui, bflink_i18n::tr("Нажмите Go, чтобы снять живой скриншот страницы через Chrome/Edge headless."));
            }
        }
        1 => {
            egui::ScrollArea::vertical().id_salt("bfcode-br-dom").show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(&app.code.browser_dom).monospace().small()).wrap());
            });
        }
        2 => {
            ui.add(egui::Label::new(RichText::new(&app.code.browser_console).monospace().small()).wrap());
        }
        _ => {
            ui.add(egui::Label::new(RichText::new(&app.code.browser_network).monospace().small()).wrap());
        }
    }
}

fn show_git(app: &mut App, ui: &mut Ui) {
    let work_dir = app.code.active_working_dir();
    let active_id = app.code.active_id.clone();
    egui::ScrollArea::vertical()
        .id_salt("bfcode-git-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let info = app.code.git_info.clone();
            if !info.is_repo {
                muted(ui, bflink_i18n::tr("Эта папка не является git-репозиторием."));
                return;
            }
            ui.horizontal_wrapped(|ui| {
                pill(ui, theme::OK, &info.branch);
                muted(ui, bflink_i18n::trs(format!("+{}/-{} · {} изм.", info.ahead, info.behind, info.files.len())));
                if ui.small_button(bflink_i18n::tr("Обновить")).clicked() {
                    app.code.refresh_git();
                }
            });
            ui.add(egui::TextEdit::singleline(&mut app.code.commit_msg).desired_width(f32::INFINITY).hint_text(bflink_i18n::tr("Сообщение коммита…")));
            ui.horizontal_wrapped(|ui| {
                if primary(ui, !app.code.commit_msg.trim().is_empty(), "Commit").clicked() {
                    match git_ops::stage_and_commit(&work_dir, &app.code.commit_msg) {
                        Ok(out) => {
                            app.code.commit_msg.clear();
                            app.code.note = format!("Commit: {}", out.lines().next().unwrap_or("ok"));
                            app.code.refresh_git();
                        }
                        Err(e) => app.code.note = e,
                    }
                }
                if ui.button("Push").clicked() {
                    match git_ops::push(&work_dir, Some(&info.branch)) {
                        Ok(_) => app.code.note = bflink_i18n::tr("Push выполнен").into(),
                        Err(e) => app.code.note = e,
                    }
                }
                if ui.button("Create PR").clicked() {
                    let title = app
                        .code
                        .store
                        .get(&active_id)
                        .map(|s| s.title.clone())
                        .unwrap_or_else(|| info.branch.clone());
                    match git_ops::pr_create(&work_dir, &title, bflink_i18n::tr("Создано из BFCode (BlackFox Link)"), false) {
                        Ok(pr) => {
                            if let Some(s) = app.code.store.get_mut(&active_id) {
                                s.pr_number = Some(pr.number);
                                s.pr_watch = true;
                            }
                            let _ = app.code.store.save_by_id(&active_id);
                            app.code.note = bflink_i18n::trs(format!("PR #{} создан: {}", pr.number, pr.url));
                        }
                        Err(e) => app.code.note = e,
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("/ship").clicked() {
                    super::run_quick_prompt(app, &active_id, "/ship".into());
                }
                if ui.small_button("/steward").clicked() {
                    super::run_quick_prompt(app, &active_id, "/steward".into());
                }
                if ui.small_button("/code-review").clicked() {
                    super::run_quick_prompt(app, &active_id, "/code-review".into());
                }
                if ui.small_button("/security-review").clicked() {
                    let findings = git_ops::security_scan_diff(&app.code.git_diff_text);
                    app.code.note = if findings.is_empty() {
                        bflink_i18n::tr("Security scan: явных проблем в diff не найдено.").into()
                    } else {
                        bflink_i18n::trs(format!("Security scan: найдено {} замечаний!", findings.len()))
                    };
                    super::run_quick_prompt(app, &active_id, "/security-review".into());
                }
            });
            if let Some(s) = app.code.store.get_mut(&active_id) {
                ui.checkbox(&mut s.pr_watch, bflink_i18n::tr("Следить за PR (CI/конфликты/ревью)"));
                let prev = s.auto_merge;
                ui.checkbox(&mut s.auto_merge, bflink_i18n::tr("Auto-merge (только по вашей просьбе)"));
                if s.auto_merge && !prev {
                    if let Some(num) = s.pr_number {
                        let _ = git_ops::pr_enable_auto_merge(&work_dir, num);
                    }
                }
            }
            ui.separator();
            ui.label(RichText::new("Worktrees").strong().small().color(theme::SIGNAL));
            ui.horizontal(|ui| {
                if ui.small_button("+ Worktree").clicked() {
                    app.code.worktree_modal = Some((active_id.clone(), String::new()));
                }
                if ui.small_button(bflink_i18n::tr("Очистить старые")).clicked() {
                    match git_ops::worktree_cleanup_stale(&work_dir) {
                        Ok(m) => app.code.note = m,
                        Err(e) => app.code.note = e,
                    }
                }
            });
            for wt in git_ops::worktree_list(&work_dir) {
                ui.label(
                    RichText::new(format!(
                        "{} {} ({})",
                        if wt.is_main { "●" } else { "○" },
                        wt.branch,
                        fmt_bytes(wt.size_bytes)
                    ))
                    .small()
                    .monospace(),
                );
            }
        });
}

fn show_extensions(app: &mut App, ui: &mut Ui) {
    super::extensions::show(app, ui);
}

fn show_more(app: &mut App, ui: &mut Ui) {
    let active_id = app.code.active_id.clone();
    egui::ScrollArea::vertical()
        .id_salt("bfcode-more-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Remote Control (управление с телефона)
            ui.label(RichText::new(bflink_i18n::tr("Remote Control (телефон)")).strong().small().color(theme::ACCENT));
            let lan_ip = app.cfg.pc.pc_lan_ip.clone();
            if let Some(srv) = &app.code.remote_server {
                let url = srv.url(if app.code.settings.remote_control_lan { &lan_ip } else { "127.0.0.1" });
                ui.add(egui::Label::new(RichText::new(&url).monospace().small().color(theme::OK)).wrap());
                if let Some(mat) = bflink_code::qr::encode_matrix(&url) {
                    draw_qr(ui, &mat, 140.0);
                }
                if ui.button(bflink_i18n::tr("Выключить Remote Control")).clicked() {
                    app.code.remote_server = None;
                }
            } else {
                ui.checkbox(&mut app.code.settings.remote_control_lan, bflink_i18n::tr("Доступ из LAN / Tailscale"));
                if ui.button(bflink_i18n::tr("Включить Remote Control")).clicked() {
                    super::start_remote_control(app);
                }
            }

            ui.separator();
            // Настройки Code
            ui.label(RichText::new(bflink_i18n::tr("Настройки BFCode")).strong().small().color(theme::SIGNAL));
            let mut s_changed = false;
            s_changed |= ui.checkbox(&mut app.code.settings.include_claude_files, bflink_i18n::tr("Подхватывать .claude/ и CLAUDE.md")).changed();
            s_changed |= ui.checkbox(&mut app.code.settings.keep_awake_default, bflink_i18n::tr("Keep awake по умолчанию")).changed();
            s_changed |= ui.checkbox(&mut app.code.settings.notify_on_done, bflink_i18n::tr("Уведомлять о завершении хода")).changed();
            s_changed |= ui.checkbox(&mut app.code.settings.allow_remote_providers, bflink_i18n::tr("Разрешить облачные/внешние API")).changed();
            ui.horizontal(|ui| {
                muted(ui, bflink_i18n::tr("Префикс веток:"));
                s_changed |= ui.add(egui::TextEdit::singleline(&mut app.code.settings.branch_prefix).desired_width(90.0)).changed();
            });
            ui.horizontal(|ui| {
                muted(ui, bflink_i18n::tr("Авто-архив (дней):"));
                s_changed |= ui.add(egui::DragValue::new(&mut app.code.settings.auto_archive_days).range(0..=365)).changed();
            });
            ui.horizontal(|ui| {
                muted(ui, "Status line:");
                s_changed |= ui.add(egui::TextEdit::singleline(&mut app.code.settings.custom_status_line).desired_width(120.0)).changed();
            });
            if s_changed {
                let _ = app.code.settings.save();
            }

            ui.separator();
            // SSH-профили
            ui.label(RichText::new(bflink_i18n::tr("SSH-подключения")).strong().small().color(theme::OK));
            for p in &app.code.env.ssh_profiles {
                ui.label(RichText::new(format!("{} ({}@{}:{})", p.label, p.user, p.host, p.port)).small().monospace());
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut app.code.new_ssh_label).desired_width(60.0).hint_text(bflink_i18n::tr("имя")));
                ui.add(egui::TextEdit::singleline(&mut app.code.new_ssh_host).desired_width(90.0).hint_text("host"));
                ui.add(egui::TextEdit::singleline(&mut app.code.new_ssh_user).desired_width(55.0).hint_text("user"));
                if ui.small_button("+").clicked() && !app.code.new_ssh_host.trim().is_empty() {
                    let lbl = std::mem::take(&mut app.code.new_ssh_label);
                    let host = std::mem::take(&mut app.code.new_ssh_host);
                    let user = std::mem::take(&mut app.code.new_ssh_user);
                    app.code.env.ssh_profiles.push(SshProfile {
                        id: new_id("ssh"),
                        label: if lbl.is_empty() { host.clone() } else { lbl },
                        host,
                        port: 22,
                        user,
                        key_path: String::new(),
                        remote_dir: String::new(),
                    });
                    let _ = app.code.env.save();
                }
            });

            ui.separator();
            // Presets
            ui.label(RichText::new(bflink_i18n::tr("Пресеты окружений")).strong().small());
            if ui.small_button(bflink_i18n::tr("Сохранить текущую сессию как пресет")).clicked() {
                if let Some(s) = app.code.store.get(&active_id) {
                    app.code.env.presets.push(EnvPreset {
                        id: new_id("pre"),
                        name: format!("{} ({})", s.title, s.work_mode.label()),
                        root_dir: s.root_dir.clone().unwrap_or_default(),
                        work_mode: s.work_mode.clone(),
                        provider_id: s.provider_id.clone(),
                        model: s.model.clone(),
                        effort: s.effort,
                        fast_mode: s.fast_mode,
                        output_style: s.output_style,
                        permission_mode: s.permission_mode,
                        temperature: s.temperature,
                    });
                    let _ = app.code.env.save();
                    app.code.note = bflink_i18n::tr("Пресет сохранён.").into();
                }
            }

            ui.separator();
            // Расписания (/schedule) и /loop
            ui.label(RichText::new(bflink_i18n::tr("Расписание (/schedule и /loop)")).strong().small().color(theme::WARN));
            for job in &app.code.schedules.jobs {
                ui.label(RichText::new(format!("{} [{}] · {}", if job.enabled { "●" } else { "○" }, job.cron, job.name)).small());
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut app.code.new_sched_cron).desired_width(70.0).hint_text("0 9 * * *"));
                ui.add(egui::TextEdit::singleline(&mut app.code.new_sched_prompt).desired_width(110.0).hint_text(bflink_i18n::tr("задача")));
                if ui.small_button("+").clicked() && !app.code.new_sched_prompt.trim().is_empty() {
                    let cron = std::mem::take(&mut app.code.new_sched_cron);
                    let prompt = std::mem::take(&mut app.code.new_sched_prompt);
                    app.code.schedules.jobs.push(ScheduleJob {
                        id: new_id("job"),
                        name: prompt.chars().take(24).collect(),
                        prompt,
                        cron: if cron.is_empty() { "0 9 * * *".into() } else { cron },
                        run_at_unix: 0,
                        root_dir: app.code.active_working_dir().to_string_lossy().into_owned(),
                        enabled: true,
                        last_run: 0,
                        last_minute_key: 0,
                        runs: 0,
                    });
                    let _ = app.code.schedules.save();
                }
            });

            ui.separator();
            // Computer Use политика
            ui.label(RichText::new(bflink_i18n::tr("Computer Use (уровни доступа)")).strong().small().color(theme::ERR));
            let mut pol_dirty = false;
            let keys: Vec<String> = app.code.computer_policy.rules.keys().cloned().collect();
            for k in keys {
                if let Some(level) = app.code.computer_policy.rules.get_mut(&k) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&k).small().monospace());
                        egui::ComboBox::from_id_salt(("cu", &k))
                            .selected_text(level.label())
                            .width(120.0)
                            .show_ui(ui, |ui| {
                                for lv in AppAccessLevel::ALL {
                                    if ui.selectable_label(*level == lv, lv.label()).clicked() {
                                        *level = lv;
                                        pol_dirty = true;
                                    }
                                }
                            });
                    });
                }
            }
            if pol_dirty {
                let _ = app.code.computer_policy.save();
            }
            if ui.small_button(bflink_i18n::tr("Показать открытые окна")).clicked() {
                match list_windows() {
                    Ok(ws) => app.code.note = bflink_i18n::trs(format!("Окон: {}", ws.len())),
                    Err(e) => app.code.note = e,
                }
            }

            ui.separator();
            // Расход токенов и место на диске
            ui.label(RichText::new(bflink_i18n::tr("Обслуживание (/explain-usage)")).strong().small());
            let (total, by_model) = app.code.store.usage_report();
            muted(
                ui,
                bflink_i18n::trs(format!(
                    "Всего токенов: {} (вход {}, выход {}) · ходов: {} · сжатий: {}",
                    total.total(),
                    total.prompt_tokens,
                    total.completion_tokens,
                    total.turns,
                    total.compactions
                )),
            );
            for (m, u) in by_model {
                muted(ui, bflink_i18n::trs(format!("  {m}: {} ток.", u.total())));
            }
            let du = disk_usage();
            muted(
                ui,
                bflink_i18n::trs(format!(
                    "Диск: {} (сессии {}, scratch {}, worktree {}, арт. {}, браузер {})",
                    fmt_bytes(du.total()),
                    fmt_bytes(du.sessions_bytes),
                    fmt_bytes(du.scratch_bytes),
                    fmt_bytes(du.worktrees_bytes),
                    fmt_bytes(du.artifacts_bytes),
                    fmt_bytes(du.browser_bytes),
                )),
            );
            if ui.small_button(bflink_i18n::tr("Очистить сиротские scratch-папки")).clicked() {
                let ids: Vec<String> = app.code.store.sessions.iter().map(|s| s.id.clone()).collect();
                let n = cleanup_orphan_scratch(&ids);
                app.code.note = bflink_i18n::trs(format!("Очищено папок: {n}"));
            }
            let _ = (Effort::Low, OutputStyle::Standard, PermissionMode::Ask, WorkMode::Local, bfcode_home, format_ts, PathBuf::new);
        });
}

fn draw_qr(ui: &mut Ui, mat: &[Vec<bool>], side_px: f32) {
    let n = mat.len();
    if n == 0 {
        return;
    }
    let quiet = 2usize;
    let total = n + quiet * 2;
    let cell = side_px / total as f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side_px, side_px), egui::Sense::hover());
    ui.painter().rect_filled(rect, 4.0, Color32::WHITE);
    for (r, row) in mat.iter().enumerate() {
        for (c, &dark) in row.iter().enumerate() {
            if dark {
                let min = egui::pos2(
                    rect.left() + (c + quiet) as f32 * cell,
                    rect.top() + (r + quiet) as f32 * cell,
                );
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(min, egui::vec2(cell + 0.3, cell + 0.3)),
                    0.0,
                    Color32::BLACK,
                );
            }
        }
    }
}
