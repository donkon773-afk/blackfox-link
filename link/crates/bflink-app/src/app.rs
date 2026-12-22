//! Состояние приложения, боковая навигация и разбор сообщений фоновых задач.

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bflink_core::{paths, TerminalConfig};
use eframe::egui::{self, epaint::ClippedShape, Id, Margin};

use crate::frames::FrameStats;
use crate::motion::{self, Dur};
use crate::shots::Shots;
use crate::widgets::{toast, ToastKind};
use crate::worker::{start_polling, MachineState, Msg, Poll, Tx};
use crate::{rail, theme, views, widgets};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Apps,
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

pub const TABS: [(Tab, &str, &str); 12] = [
    (Tab::Overview, "Обзор", "overview"),
    (Tab::Apps, "Приложения", "apps"),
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
    pub apps: views::apps::State,
    pub machines: views::machines::State,
    pub models: views::models::State,
    pub engines: views::engines::State,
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
    /// То же для настроек BFCode: у них свой файл.
    code_dirty: Option<Instant>,
    /// Что из настроек видел фоновый опрос: будим его, только если это изменилось.
    polled: PollInputs,
    /// `BFLINK_FRAME_STATS`: сколько кадров, во что они обходятся и кто их заказал.
    pub frames: Option<FrameStats>,
    /// Прошлые показания машин для следов на вкладке «Обзор».
    pub history: views::overview::History,
    /// Снимки с учебными данными: настоящий опрос их не перезаписывает.
    pub demo: bool,
    /// Вкладка, нарисованная в прошлом кадре, и её прощальный вид, пока он гаснет.
    shown: Tab,
    ghost: Vec<ClippedShape>,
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
        let (mut app, wake) = Self::assemble(ctx, shots);
        start_polling(app.tx.clone(), app.shared.clone(), wake);
        motion::switch(&app.tx.ctx, views::settings::motion_level(&app.cfg));
        app.log(bflink_i18n::tr("BlackFox Link запущен."));
        views::models::rescan(&mut app);
        app
    }

    /// Для проверок: без фонового опроса, поиска моделей и настоящего профиля.
    #[cfg(test)]
    pub fn idle() -> Self {
        static HOME: std::sync::Once = std::sync::Once::new();
        HOME.call_once(|| {
            if !crate::shots::own_profile() {
                let dir = std::env::temp_dir().join(format!("bflink-app-test-{}", std::process::id()));
                std::env::set_var("BFLINK_HOME", dir);
            }
        });
        Self::assemble(egui::Context::default(), None).0
    }

    /// Собирает состояние; второе значение — сигналы для фонового опроса.
    fn assemble(ctx: egui::Context, shots: Option<Shots>) -> (Self, Receiver<()>) {
        let (cfg, load_error) = load();
        let shared = Arc::new(Mutex::new(cfg.clone()));
        let (tx, rx) = channel();
        let (wake, wake_rx) = channel();
        let tx = Tx { tx, ctx };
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
            apps: Default::default(),
            machines: Default::default(),
            models: Default::default(),
            engines: Default::default(),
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
            code_dirty: None,
            polled: PollInputs::default(),
            frames: FrameStats::from_env(),
            history: Default::default(),
            demo: false,
            shown: Tab::Overview,
            ghost: Vec::new(),
        };
        app.polled = PollInputs::of(&app.cfg);
        (app, wake_rx)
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

    pub fn save_code_soon(&mut self) {
        self.code_dirty = Some(Instant::now());
    }

    /// Отложенная запись, если её время пришло.
    fn save_if_due(&mut self, ctx: &egui::Context) {
        let due = |at: Instant| {
            let left = SAVE_DELAY.saturating_sub(at.elapsed());
            if left.is_zero() && !ctx.input(|i| i.pointer.any_down()) {
                return true;
            }
            ctx.request_repaint_after(left.max(Duration::from_millis(50)));
            false
        };
        if self.dirty.is_some_and(due) {
            self.save();
        }
        if self.code_dirty.is_some_and(due) {
            self.save_code();
        }
    }

    fn save_code(&mut self) {
        self.code_dirty = None;
        if self.demo {
            return;
        }
        if let Err(e) = self.code.settings.save() {
            let text = bflink_i18n::trs(format!("Не удалось сохранить настройки BFCode: {e}"));
            toast(&self.tx.ctx, ToastKind::Error, text.clone());
            self.log(text);
        }
    }

    /// Сохраняет настройки сразу и отдаёт их опросу.
    pub fn save(&mut self) {
        self.dirty = None;
        if self.demo {
            return; // учебные машины не должны попасть в файл настроек
        }
        if self.load_error.is_some() {
            self.log(bflink_i18n::tr("Настройки не сохранены: файл terminal.json не читается."));
            return;
        }
        if let Err(e) = self.cfg.save(&paths::terminal_path()) {
            let text = bflink_i18n::trs(format!("Не удалось сохранить настройки: {e}"));
            toast(&self.tx.ctx, ToastKind::Error, text.clone());
            self.log(text);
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
                Msg::Poll(_) | Msg::Exl3(_) if self.demo => {}
                Msg::Poll(p) => {
                    self.history.push(&p);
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
                Msg::Models(rows) => {
                    let rows = if self.demo { std::mem::take(&mut self.models.rows) } else { rows };
                    views::models::on_models(self, rows);
                }
                Msg::Exl3(found) => self.models.exl3 = found,
                // на учебных снимках настоящих моделей быть не должно
                Msg::Strata(packs) => self.models.strata = if self.demo { Vec::new() } else { packs },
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
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        if let Some(shots) = &mut self.shots {
            shots.drive(input);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let started = Instant::now();
        self.receive();
        self.check_flags();
        self.save_if_due(ctx);
        views::code::tick(self, ctx);
        if let Some(mut shots) = self.shots.take() {
            shots.step(ctx, self);
            self.shots = Some(shots);
        }
        if let Some(f) = &mut self.frames {
            f.logic(started.elapsed());
        }
    }

    fn on_exit(&mut self) {
        if self.dirty.is_some() {
            self.save();
        }
        if self.code_dirty.is_some() {
            self.save_code();
        }
        bflink_code::background::shutdown();
        bflink_code::mcp::shutdown();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let (tab, started) = (self.tab, Instant::now());
        self.draw(ui);
        if let Some(shots) = &mut self.shots {
            shots.painted();
        }
        // замер в снимках сам решает, когда подвести итог
        let measuring = self.shots.as_ref().is_some_and(Shots::measuring);
        if let Some(f) = &mut self.frames {
            if measuring {
                f.add(ui.ctx(), started.elapsed());
            } else {
                f.ui(ui.ctx(), tab, started.elapsed());
            }
        }
    }
}

/// Сколько фигур уже нарисовано на слое: по этой отметке прощальный вид вкладки отделяется
/// от остального.
fn drawn(ui: &egui::Ui) -> usize {
    ui.ctx()
        .graphics(|g| g.get(ui.layer_id()).map_or(0, |l| l.next_idx().0))
}

impl App {
    fn draw(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("rail")
            .resizable(false)
            .exact_size(rail::width(rail::openness(ui.ctx())))
            .frame(
                egui::Frame::new()
                    .fill(theme::BG1)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| rail::show(self, ui));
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
                self.crossfade(ui);
            });
        views::machines::wizard_window(self, ui.ctx());
        views::code::approval(self, ui.ctx());
        widgets::help_window(ui.ctx());
        widgets::toasts(ui.ctx());
        widgets::focus_ring(ui.ctx());
    }

    /// Смена вкладки: прежняя гаснет, новая проявляется следом. Вкладку меняют из многих
    /// мест, поэтому перемена замечается здесь: старый вид рисуется ещё раз и запоминается
    /// фигурами — держать живыми две вкладки сразу не нужно.
    fn crossfade(&mut self, ui: &mut egui::Ui) {
        let id = Id::unique("tab-fade");
        if self.tab != self.shown {
            let wanted = std::mem::replace(&mut self.tab, self.shown);
            let from = drawn(ui);
            self.content(ui);
            if self.tab == self.shown {
                self.tab = wanted;
            }
            self.shown = self.tab;
            self.ghost = if motion::level() == motion::Level::Off {
                Vec::new()
            } else {
                ui.ctx().graphics(|g| {
                    g.get(ui.layer_id())
                        .map_or_else(Vec::new, |l| l.all_entries().skip(from).cloned().collect())
                })
            };
            motion::reset(ui.ctx(), id);
            ui.ctx().request_repaint();
            return;
        }
        let t = motion::enter(ui.ctx(), id, Dur::Slow);
        let fade = 1.0 - t * 1.6;
        if fade > 0.0 {
            let mut p = ui.painter().clone();
            p.set_opacity(fade);
            for s in &self.ghost {
                p.set_clip_rect(s.clip_rect);
                p.add(s.shape.clone());
            }
        } else {
            self.ghost.clear();
        }
        ui.set_opacity(((t - 0.3) / 0.7).max(0.0));
        self.content(ui);
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let name = TABS.iter().find(|(t, ..)| *t == self.tab).map_or("", |t| t.2);
        widgets::begin_page(ui.ctx(), name);
        // у чата и BFCode своя прокрутка и поле ввода внизу
        if self.tab == Tab::Chat {
            views::chat::show(self, ui);
            return;
        }
        if self.tab == Tab::Code {
            views::code::show(self, ui);
            return;
        }
        // своя прокрутка у каждой вкладки: вернулись — и она там же, где её оставили
        let mut area = egui::ScrollArea::vertical()
            .id_salt(name)
            .auto_shrink([false, false]);
        if let Some(y) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(y);
        }
        area.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = theme::SPACE_M;
            match self.tab {
                Tab::Overview => views::overview::show(self, ui),
                Tab::Apps => views::apps::show(self, ui),
                Tab::Machines => views::machines::show(self, ui),
                Tab::Models => views::models::show(self, ui),
                Tab::Engines => views::engines::show(self, ui),
                Tab::Launch => views::launch::show(self, ui),
                Tab::Chat | Tab::Code => {}
                Tab::Net => views::other::net(self, ui),
                Tab::Log => views::other::log(self, ui),
                Tab::Settings => views::settings::show(self, ui),
                Tab::Help => views::other::help(ui),
            }
            // последняя карточка не прилипает к краю окна
            ui.add_space(theme::SPACE_L);
        });
    }
}

/// Interface language: English, Ukrainian, Russian. The choice is saved.
pub fn language_picker(ui: &mut egui::Ui) {
    let current = bflink_i18n::lang();
    egui::ComboBox::from_id_salt("ui_language")
        .selected_text(current.native_name())
        .width(ui.available_width().min(176.0))
        .show_ui(ui, |ui| {
            for l in bflink_i18n::Lang::ALL {
                if ui.selectable_label(l == current, l.native_name()).clicked() && l != current {
                    bflink_i18n::set(l);
                }
            }
        });
}
