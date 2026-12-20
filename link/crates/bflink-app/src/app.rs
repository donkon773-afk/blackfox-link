//! Состояние приложения, боковая навигация и разбор сообщений фоновых задач.

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bflink_core::{paths, TerminalConfig};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};

use crate::shots::Shots;
use crate::worker::{start_polling, MachineState, Msg, Poll, Tx};
use crate::{theme, views};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Machines,
    Models,
    Engines,
    Launch,
    Chat,
    Code,
    Net,
    Log,
    Settings,
    Help,
}

pub const TABS: [(Tab, &str, &str); 11] = [
    (Tab::Overview, "Обзор", "overview"),
    (Tab::Machines, "Машины", "machines"),
    (Tab::Models, "Модели", "models"),
    (Tab::Engines, "Движки", "engines"),
    (Tab::Launch, "Запуск", "launch"),
    (Tab::Chat, "Чат", "chat"),
    (Tab::Code, "BFCode", "code"),
    (Tab::Net, "Сеть", "net"),
    (Tab::Log, "Журнал", "log"),
    (Tab::Settings, "Настройки", "settings"),
    (Tab::Help, "Справка", "help"),
];

pub struct App {
    pub tab: Tab,
    pub cfg: TerminalConfig,
    /// Файл настроек испорчен: ничего не сохраняем, чтобы не затереть его.
    pub load_error: Option<String>,
    shared: Arc<Mutex<TerminalConfig>>,
    file_time: Option<SystemTime>,
    pub tx: Tx,
    rx: Receiver<Msg>,
    wake: Sender<()>,
    pub poll: Poll,
    pub journal: Vec<String>,
    pub machines: views::machines::State,
    pub models: views::models::State,
    pub links: BTreeMap<String, Option<crate::worker::LinkReport>>,
    pub server: views::server::State,
    pub chat: views::chat::State,
    pub code: views::code::State,
    pub launch: views::launch::State,
    /// Ключи найденной сборки `llama-server`; `None` — ещё не прочитаны или её нет.
    pub llama_flags: Option<bflink_engines::llama::Flags>,
    /// Для какой папки llama.cpp прочитаны ключи.
    flags_dir: Option<String>,
    /// Прокрутить вкладку к этой высоте в следующем кадре (снимки экрана).
    pub scroll_to: Option<f32>,
    shots: Option<Shots>,
    /// Когда настройки поменяли последний раз, а на диск они ещё не записаны.
    dirty: Option<Instant>,
    /// Что из настроек видел фоновый опрос: будим его, только если это изменилось.
    polled: PollInputs,
    /// `BFLINK_FRAME_STATS=1`: время построения кадра по вкладкам в журнал раз в 2 с.
    frames: Option<FrameStats>,
}

/// Через сколько после последней правки записывать настройки на диск.
const SAVE_DELAY: Duration = Duration::from_millis(600);

/// Поля настроек, от которых зависит фоновый опрос (машины, движки, их адреса).
#[derive(PartialEq, Default)]
struct PollInputs {
    machines: Vec<bflink_core::Machine>,
    bin_dir: String,
    server_port: u16,
    external: bflink_core::config::ExternalConfig,
    engine_paths: std::collections::BTreeMap<String, String>,
}

impl PollInputs {
    fn of(cfg: &TerminalConfig) -> Self {
        Self {
            machines: cfg.machines.clone(),
            bin_dir: cfg.pc.bin_dir.clone(),
            server_port: cfg.pc.server_port,
            external: cfg.external.clone(),
            engine_paths: cfg.pc.engine_paths.clone(),
        }
    }
}

struct FrameStats {
    tab: Tab,
    since: Instant,
    count: u32,
    total: Duration,
    worst: Duration,
}

fn file_time() -> Option<SystemTime> {
    std::fs::metadata(paths::terminal_path())
        .and_then(|m| m.modified())
        .ok()
}

fn load() -> (TerminalConfig, Option<String>) {
    match TerminalConfig::load(&paths::terminal_path()) {
        Ok(c) => (c, None),
        Err(e) => (TerminalConfig::default(), Some(e.to_string())),
    }
}

impl App {
    pub fn new(ctx: egui::Context, shots: Option<Shots>) -> Self {
        let (cfg, load_error) = load();
        let shared = Arc::new(Mutex::new(cfg.clone()));
        let (tx, rx) = channel();
        let (wake, wake_rx) = channel();
        let tx = Tx { tx, ctx };
        start_polling(tx.clone(), shared.clone(), wake_rx);
        let mut app = Self {
            tab: Tab::Overview,
            cfg,
            load_error,
            shared,
            file_time: file_time(),
            tx,
            rx,
            wake,
            poll: Poll::default(),
            journal: Vec::new(),
            machines: Default::default(),
            models: Default::default(),
            links: BTreeMap::new(),
            server: Default::default(),
            chat: Default::default(),
            code: Default::default(),
            launch: Default::default(),
            llama_flags: None,
            flags_dir: None,
            scroll_to: None,
            shots,
            dirty: None,
            polled: PollInputs::default(),
            frames: std::env::var_os("BFLINK_FRAME_STATS").map(|_| FrameStats {
                tab: Tab::Overview,
                since: Instant::now(),
                count: 0,
                total: Duration::ZERO,
                worst: Duration::ZERO,
            }),
        };
        app.polled = PollInputs::of(&app.cfg);
        app.log(bflink_i18n::tr("BlackFox Link запущен."));
        views::models::rescan(&mut app);
        app
    }

    pub fn log(&mut self, message: impl AsRef<str>) {
        let secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() % 86_400);
        self.journal.push(format!(
            "{:02}:{:02}:{:02} UTC  {}",
            secs / 3600,
            secs / 60 % 60,
            secs % 60,
            message.as_ref()
        ));
        let extra = self.journal.len().saturating_sub(2000);
        self.journal.drain(..extra);
    }

    pub fn refresh(&self) {
        let _ = self.wake.send(());
    }

    /// Правка, которая повторяется на каждом кадре (число тянут мышью, текст набирают):
    /// запишем на диск, когда пользователь остановится.
    pub fn save_soon(&mut self) {
        self.dirty = Some(Instant::now());
    }

    /// Отложенная запись, если её время пришло.
    fn save_if_due(&mut self, ctx: &egui::Context) {
        let Some(at) = self.dirty else { return };
        let left = SAVE_DELAY.saturating_sub(at.elapsed());
        if left.is_zero() && !ctx.input(|i| i.pointer.any_down()) {
            self.save();
        } else {
            ctx.request_repaint_after(left.max(Duration::from_millis(50)));
        }
    }

    /// Сохраняет настройки сразу и отдаёт их опросу.
    pub fn save(&mut self) {
        self.dirty = None;
        if self.load_error.is_some() {
            self.log(bflink_i18n::tr("Настройки не сохранены: файл terminal.json не читается."));
            return;
        }
        if let Err(e) = self.cfg.save(&paths::terminal_path()) {
            self.log(bflink_i18n::trs(format!("Не удалось сохранить настройки: {e}")));
        }
        self.file_time = file_time();
        self.publish();
    }

    fn publish(&mut self) {
        if let Ok(mut shared) = self.shared.lock() {
            *shared = self.cfg.clone();
        }
        // опрос запускает nvidia-smi и стучится к машинам и движкам — только если есть зачем
        let now = PollInputs::of(&self.cfg);
        if now != self.polled {
            self.polled = now;
            self.refresh();
        }
    }

    /// Файл могла изменить другая программа или другой экземпляр — подхватываем правки.
    fn reload_if_changed(&mut self) {
        let now = file_time();
        if now != self.file_time && self.dirty.is_none() {
            self.file_time = now;
            let (cfg, error) = load();
            if error.is_none() {
                self.cfg = cfg;
                self.log(bflink_i18n::tr("Настройки изменены другой программой — перечитаны."));
                self.publish();
            }
            self.load_error = error;
        }
    }

    /// Перечитывает ключи `llama-server`, если сменилась папка llama.cpp.
    fn check_flags(&mut self) {
        // у ik_llama.cpp свой llama-server — его ключи и сверяем (путь нашёл фоновый опрос:
        // искать его здесь — читать диск в каждом кадре)
        let dir = &if self.cfg.launch.engine == bflink_engines::runtimes::IK {
            match self.engine_path(bflink_engines::runtimes::IK) {
                Some(p) => p
                    .parent()
                    .map_or_else(String::new, |d| d.to_string_lossy().into_owned()),
                None => return,
            }
        } else {
            self.cfg.pc.bin_dir.clone()
        };
        if self.flags_dir.as_ref() == Some(dir) {
            return;
        }
        self.flags_dir = Some(dir.clone());
        // ключи прежней сборки к новой не относятся
        self.llama_flags = None;
        let dir = dir.clone();
        self.tx.spawn(move |tx| {
            let flags = bflink_engines::llama::detect_flags(&dir);
            tx.send(Msg::LlamaFlags(dir, flags));
        });
    }

    /// Найдена ли программа другого движка (по последнему опросу).
    pub fn engine_found(&self, id: &str) -> bool {
        self.engine_path(id).is_some()
    }

    pub fn engine_path(&self, id: &str) -> Option<&std::path::Path> {
        self.poll
            .runtimes
            .iter()
            .find(|(r, _)| r == id)
            .and_then(|(_, p)| p.as_deref())
    }

    pub fn machine_state(&self, id: &str) -> Option<&MachineState> {
        self.poll
            .machines
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s)
    }

    fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Poll(p) => {
                    let was = self.poll.server.is_some();
                    let (taken, is) = (p.taken, p.server.is_some());
                    self.poll = p;
                    if let Some(taken) = taken {
                        views::server::on_poll(self, taken, was, is);
                    }
                    self.reload_if_changed();
                }
                Msg::Checks(c) => views::machines::on_checks(self, c),
                Msg::Located(r) => views::machines::on_located(self, r),
                Msg::Paired(r) => views::machines::on_paired(self, r),
                Msg::Action(id, r) => views::machines::on_action(self, id, r),
                Msg::Link(id, report) => {
                    self.links.insert(id, Some(report));
                }
                Msg::Models(rows) => views::models::on_models(self, rows),
                Msg::Exl3(found) => self.models.exl3 = found,
                Msg::HfModels(r) => views::models::on_hf_models(self, r),
                Msg::HfFiles(repo, r) => views::models::on_hf_files(self, repo, r),
                Msg::HfProgress(name, p) => self.models.progress = Some((name, p)),
                Msg::HfDone(r) => views::models::on_hf_done(self, r),
                Msg::Server(o) => views::server::on_outcome(self, o),
                Msg::ChatPiece(p) => views::chat::on_piece(self, p),
                Msg::ChatDone(r) => views::chat::on_done(self, r),
                Msg::Command(key, errors, notes, text) => {
                    views::launch::on_command(self, key, errors, notes, text)
                }
                Msg::CodeLine(line) => views::code::on_line(self, line),
                Msg::CodeAsk(ask) => views::code::on_ask(self, ask),
                Msg::CodeDone(done) => views::code::on_done(self, done),
                Msg::CodeEvent(sid, ev) => views::code::on_event(self, sid, ev),
                Msg::CodeTurnDone(sid, done) => views::code::on_turn_done(self, sid, done),
                Msg::CodeBrowser(res) => views::code::on_browser(self, &self.tx.ctx.clone(), res),
                Msg::CodeMcpTools(srv, res) => views::code::on_mcp_tools(self, srv, res),
                Msg::CodeTerminalOut(tid, text) => views::code::on_terminal_out(self, tid, text),
                Msg::CodePrStatus(sid, res) => views::code::on_pr_status(self, sid, res),
                Msg::LlamaFlags(dir, flags) => {
                    if self.flags_dir.as_ref() == Some(&dir) {
                        self.llama_flags = flags;
                    }
                }
            }
        }
    }

    fn rail(&mut self, ui: &mut egui::Ui) {
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            // значок рисуем сами: в шрифтах Windows и egui нужного символа нет
            let (mark, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter().rect_filled(mark, 3.0, theme::ACCENT);
            ui.label(RichText::new("BlackFox Link").strong().size(16.0));
        });
        ui.label(
            RichText::new(bflink_i18n::tr("терминал машин"))
                .monospace()
                .small()
                .color(theme::TEXT3),
        );
        ui.add_space(8.0);
        language_picker(ui);
        ui.add_space(10.0);
        for (tab, label, _) in TABS {
            let active = self.tab == tab;
            let button = egui::Button::new(RichText::new(bflink_i18n::tr(label)).color(if active {
                theme::TEXT
            } else {
                theme::TEXT2
            }))
            .fill(if active {
                theme::accent_soft()
            } else {
                egui::Color32::TRANSPARENT
            })
            .stroke(Stroke::new(
                1.0,
                if active {
                    theme::ACCENT.gamma_multiply(0.4)
                } else {
                    egui::Color32::TRANSPARENT
                },
            ))
            .corner_radius(CornerRadius::same(9))
            .right_text("")
            .min_size(egui::vec2(ui.available_width(), 32.0));
            let response = ui.add(button);
            if active {
                let r = response.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(r.left() - 8.0, r.top() + 7.0),
                        egui::vec2(3.0, r.height() - 14.0),
                    ),
                    2.0,
                    theme::ACCENT,
                );
            }
            if response.clicked() {
                self.tab = tab;
            }
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive();
        self.check_flags();
        self.save_if_due(ctx);
        views::code::tick(self, ctx);
        if let Some(mut shots) = self.shots.take() {
            shots.step(ctx, self);
            self.shots = Some(shots);
        }
    }

    fn on_exit(&mut self) {
        if self.dirty.is_some() {
            self.save();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let (tab, started) = (self.tab, Instant::now());
        self.draw(ui);
        if let Some(f) = &mut self.frames {
            let spent = started.elapsed();
            if f.tab != tab || f.since.elapsed() >= Duration::from_secs(2) {
                let line = bflink_i18n::trs(format!(
                    "кадр ({:?}): {} шт., в среднем {:.2} мс, худший {:.2} мс",
                    f.tab,
                    f.count,
                    f.total.as_secs_f64() * 1e3 / f.count as f64,
                    f.worst.as_secs_f64() * 1e3
                ));
                if f.count > 0 {
                    eprintln!("{line}");
                }
                *f = FrameStats {
                    tab,
                    since: Instant::now(),
                    count: 0,
                    total: Duration::ZERO,
                    worst: Duration::ZERO,
                };
            }
            f.count += 1;
            f.total += spent;
            f.worst = f.worst.max(spent);
        }
    }
}

impl App {
    fn draw(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("rail")
            .resizable(false)
            .exact_size(190.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG1)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| self.rail(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin::same(18)))
            .show(ui, |ui| {
                if let Some(e) = &self.load_error {
                    ui.colored_label(
                        theme::ERR,
                        bflink_i18n::trs(format!(
                            "Файл {} не читается ({e}). Изменения не сохраняются, пока он не исправлен.",
                            paths::terminal_path().display()
                        )),
                    );
                }
                // у чата и BFCode своя прокрутка и поле ввода внизу
                if self.tab == Tab::Chat {
                    views::chat::show(self, ui);
                    return;
                }
                if self.tab == Tab::Code {
                    views::code::show(self, ui);
                    return;
                }
                let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if let Some(y) = self.scroll_to.take() {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(ui, |ui| match self.tab {
                        Tab::Overview => views::overview::show(self, ui),
                        Tab::Machines => views::machines::show(self, ui),
                        Tab::Models => views::models::show(self, ui),
                        Tab::Engines => views::engines::show(self, ui),
                        Tab::Launch => views::launch::show(self, ui),
                        Tab::Chat | Tab::Code => {}
                        Tab::Net => views::other::net(self, ui),
                        Tab::Log => views::other::log(self, ui),
                        Tab::Settings => views::settings::show(self, ui),
                        Tab::Help => views::other::help(ui),
                    });
            });
        views::machines::wizard_window(self, ui.ctx());
        views::code::approval(self, ui.ctx());
        crate::widgets::help_window(ui.ctx());
    }
}

/// Interface language: English, Ukrainian, Russian. The choice is saved.
pub fn language_picker(ui: &mut egui::Ui) {
    let current = bflink_i18n::lang();
    egui::ComboBox::from_id_salt("ui_language")
        .selected_text(current.native_name())
        .width(ui.available_width().min(160.0))
        .show_ui(ui, |ui| {
            for l in bflink_i18n::Lang::ALL {
                if ui.selectable_label(l == current, l.native_name()).clicked() && l != current {
                    bflink_i18n::set(l);
                }
            }
        });
}
