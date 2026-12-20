//! `--screenshot <папка>`: пройти по вкладкам, снять каждую в PNG и выйти.
//! С `--run <вопрос>` ещё запускает выбранную модель, задаёт вопрос и останавливает её.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app::{App, Tab, TABS};
use crate::views;

/// Пауза перед первым снимком: должны прийти результаты опроса.
const WARMUP: Duration = Duration::from_secs(8);
const PER_TAB: Duration = Duration::from_millis(600);

type Slot = Arc<Mutex<Option<Arc<egui::ColorImage>>>>;

enum Step {
    Shot(Tab, &'static str, Duration),
    Do(Box<dyn FnOnce(&mut App)>),
    /// Ждать условия; по истечении срока — прервать сценарий.
    Until(fn(&App) -> bool, Duration, &'static str),
}

pub struct Shots {
    dir: PathBuf,
    steps: VecDeque<Step>,
    since: Instant,
    pending: Option<Slot>,
    number: usize,
}

fn act(f: impl FnOnce(&mut App) + 'static) -> Step {
    Step::Do(Box::new(f))
}

/// Останавливаем только то, что запустил этот же прогон.
fn stop_own(app: &mut App) {
    if app.server.started.is_some() {
        views::server::stop(app);
    }
}

impl Shots {
    pub fn new(dir: PathBuf, question: Option<String>) -> Self {
        let mut steps: VecDeque<Step> = TABS
            .iter()
            .enumerate()
            .map(|(i, &(tab, _, name))| {
                Step::Shot(tab, name, if i == 0 { WARMUP } else { PER_TAB })
            })
            .collect();
        steps.push_back(act(views::machines::open_wizard));
        steps.push_back(Step::Shot(Tab::Machines, "wizard", PER_TAB));
        steps.push_back(act(views::machines::close_wizard));
        // окно «?» у параметра и вкладка «Запуск» для своего движка
        steps.push_back(act(|app| {
            if let Some(p) = bflink_engines::params::find("n_cpu_moe") {
                crate::widgets::open_help(&app.tx.ctx, bflink_i18n::tr(p.label), bflink_i18n::tr(p.help));
            }
        }));
        steps.push_back(Step::Shot(Tab::Launch, "launch-help", PER_TAB));
        steps.push_back(act(|app| crate::widgets::close_help(&app.tx.ctx)));
        // все группы параметров раскрыты, вкладка прокручена вниз
        steps.push_back(act(|app| app.launch.expand_all = true));
        for (i, y) in [(0, 0.0), (1, 900.0), (2, 1800.0), (3, 2700.0), (4, 3600.0)] {
            let name = [
                "launch-all-0",
                "launch-all-1",
                "launch-all-2",
                "launch-all-3",
                "launch-all-4",
            ][i];
            steps.push_back(act(move |app| app.scroll_to = Some(y)));
            steps.push_back(Step::Shot(Tab::Launch, name, PER_TAB));
        }
        steps.push_back(act(|app| {
            app.launch.expand_all = false;
            app.scroll_to = Some(0.0);
        }));
        // движок меняется только в памяти и возвращается: файл настроек не трогаем
        let engine = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let keep = engine.clone();
        steps.push_back(act(move |app| {
            *keep.borrow_mut() = app.cfg.launch.engine.clone();
            app.cfg.launch.engine = bflink_engines::bfmoe::ENGINE.into();
        }));
        steps.push_back(act(|app| app.launch.expand_all = true));
        steps.push_back(Step::Shot(Tab::Launch, "launch-bfmoe", PER_TAB));
        steps.push_back(act(|app| app.scroll_to = Some(900.0)));
        steps.push_back(Step::Shot(Tab::Launch, "launch-bfmoe-params", PER_TAB));
        steps.push_back(act(|app| {
            app.launch.expand_all = false;
            app.scroll_to = Some(0.0);
        }));
        steps.push_back(act(move |app| {
            app.cfg.launch.engine = engine.borrow().clone();
        }));
        // Дополнительные снимки всех док-панелей новой вкладки BFCode
        steps.push_back(act(|app| {
            app.tab = Tab::Code;
            app.code.show_sidebar = true;
            app.code.show_inspector = true;
            app.code.dock_tab = views::code::DockTab::Files;
        }));
        steps.push_back(Step::Shot(Tab::Code, "code-files", PER_TAB));
        steps.push_back(act(|app| {
            app.code.dock_tab = views::code::DockTab::Terminal;
        }));
        steps.push_back(Step::Shot(Tab::Code, "code-terminal", PER_TAB));
        steps.push_back(act(|app| {
            app.code.dock_tab = views::code::DockTab::Browser;
        }));
        steps.push_back(Step::Shot(Tab::Code, "code-browser", PER_TAB));
        steps.push_back(act(|app| {
            app.code.dock_tab = views::code::DockTab::Git;
        }));
        steps.push_back(Step::Shot(Tab::Code, "code-git", PER_TAB));
        steps.push_back(act(|app| {
            app.code.dock_tab = views::code::DockTab::Extensions;
        }));
        steps.push_back(Step::Shot(Tab::Code, "code-extensions", PER_TAB));
        steps.push_back(act(|app| {
            app.code.dock_tab = views::code::DockTab::More;
        }));
        steps.push_back(Step::Shot(Tab::Code, "code-more", PER_TAB));
        if let Some(question) = question {
            steps.extend([
                act(|app| views::server::start(app, false)),
                Step::Until(
                    |a| {
                        a.server.started.is_some()
                            && a.poll.server.is_some()
                            && views::server::health(a) == bflink_engines::Health::Ready
                    },
                    // первый запуск RustingStrata компилирует ядра CUDA несколько минут
                    Duration::from_secs(360),
                    bflink_i18n::tr("модель не стала готовой"),
                ),
                act(move |app| {
                    app.tab = Tab::Chat;
                    app.chat.input = question;
                    views::chat::send(app);
                }),
                Step::Until(
                    |a| !a.chat.busy,
                    Duration::from_secs(180),
                    bflink_i18n::tr("нет ответа в чате"),
                ),
                Step::Shot(Tab::Chat, "chat-answer", PER_TAB),
                Step::Shot(Tab::Launch, "launch-running", PER_TAB),
                act(stop_own),
                Step::Until(
                    |a| !a.server.busy && a.poll.server.is_none(),
                    Duration::from_secs(30),
                    bflink_i18n::tr("сервер не остановился"),
                ),
                Step::Shot(Tab::Overview, "overview-stopped", WARMUP / 2),
            ]);
        }
        Self {
            dir,
            steps,
            since: Instant::now(),
            pending: None,
            number: 0,
        }
    }

    fn next(&mut self) {
        self.steps.pop_front();
        self.since = Instant::now();
    }

    pub fn step(&mut self, ctx: &egui::Context, app: &mut App) {
        ctx.request_repaint_after(Duration::from_millis(50));
        let Some(step) = self.steps.front_mut() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        match step {
            Step::Do(_) => {
                if let Some(Step::Do(f)) = self.steps.pop_front() {
                    f(app);
                }
                self.since = Instant::now();
            }
            Step::Until(done, limit, what) => {
                if done(app) {
                    self.next();
                } else if self.since.elapsed() > *limit {
                    eprintln!("прогон прерван: {what}. {}", app.server.note);
                    self.steps.clear();
                    self.steps.push_back(act(stop_own));
                    self.steps.push_back(Step::Until(
                        |a| !a.server.busy,
                        Duration::from_secs(30),
                        bflink_i18n::tr("остановка"),
                    ));
                    self.since = Instant::now();
                }
            }
            Step::Shot(tab, name, wait) => {
                app.tab = *tab;
                if let Some(slot) = &self.pending {
                    let image = slot.lock().ok().and_then(|mut s| s.take());
                    if let Some(image) = image {
                        self.number += 1;
                        let file = format!("{}-{name}.png", self.number);
                        if let Err(e) = save_png(&self.dir.join(&file), &image) {
                            eprintln!("{file}: {e}");
                        }
                        self.pending = None;
                        self.next();
                    }
                } else if self.since.elapsed() >= *wait {
                    let slot: Slot = Arc::default();
                    let target = slot.clone();
                    ctx.request_screenshot(move |image| {
                        if let Ok(mut s) = target.lock() {
                            *s = Some(image);
                        }
                    });
                    self.pending = Some(slot);
                }
            }
        }
    }
}

fn save_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_array()).collect();
    encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(&bytes))
        .map_err(|e| e.to_string())
}
