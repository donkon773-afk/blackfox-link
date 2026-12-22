//! `--screenshot <папка>`: пройти по вкладкам, снять каждую в PNG и выйти.
//!
//! - `--hidden` — окно не показывается вовсе: кадры рисуются в скрытом окне.
//! - `--demo` — учебные данные вместо настоящих машин; нужен свой `BFLINK_HOME`.
//! - `--only overview,settings` — только снимки (и замеры), чьё имя начинается так.
//! - `--run <вопрос>` — ещё запускает выбранную модель, задаёт вопрос и останавливает её.
//!
//! `--measure <папка>` считает кадры в покое и под нагрузкой и пишет `frames.txt`.
//!
//! Время в снимках своё: каждый кадр двигает часы ровно на шаг, поэтому снимок одного и того
//! же момента анимации всегда одинаков, как бы ни был занят компьютер.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bflink_i18n::Lang;
use eframe::egui::{self, vec2, Pos2, Vec2};

use crate::app::{App, Tab, TABS};
use crate::frames::FrameStats;
use crate::widgets::{self, ToastKind};
use crate::{demo, views};

/// Пауза перед первым снимком: должны прийти результаты опроса.
const WARMUP: Duration = Duration::from_secs(8);
/// Дать проявиться вкладке. Меряется часами снимков, а не настоящими.
const PER_TAB: f64 = 1.2;
const STEP: f64 = 0.1;

type Slot = Arc<Mutex<Option<Arc<egui::ColorImage>>>>;
type Action = Box<dyn FnOnce(&mut App)>;

enum Step {
    Shot {
        tab: Tab,
        name: String,
        scroll: Option<f32>,
    },
    Do(Action),
    /// Дать настоящему опросу закончиться.
    Sleep(Duration),
    /// Ждать условия; по истечении срока — прервать сценарий.
    Until(fn(&App) -> bool, Duration, &'static str),
    /// Одно движение в разные моменты: действие и миллисекунды после него.
    Moments {
        name: &'static str,
        action: Option<Action>,
        at: VecDeque<u32>,
    },
    Resize(Vec2),
    Pointer(Option<Pos2>),
    /// Нажать клавишу (кольцо фокуса ходит по Tab).
    Press(egui::Key),
    Measure {
        tab: Tab,
        name: &'static str,
        focused: bool,
        secs: Duration,
    },
}

pub struct Shots {
    dir: PathBuf,
    steps: VecDeque<Step>,
    since: Instant,
    pending: Option<Slot>,
    number: usize,
    hidden: bool,
    /// Часы снимков; `None` — идёт замер, время настоящее.
    clock: Option<f64>,
    /// Когда по этим часам начался шаг и сколько кадров с тех пор нарисовано. Проходов
    /// `logic` больше: скрытое окно рисуют не чаще десяти раз в секунду.
    began: f64,
    frames: u32,
    /// На сколько сдвинуть часы перед следующим кадром.
    advance: f64,
    focused: bool,
    measuring: bool,
    events: Vec<egui::Event>,
}

/// Что снимать — из командной строки.
#[derive(Default)]
pub struct Plan {
    pub dir: PathBuf,
    pub question: Option<String>,
    pub hidden: bool,
    pub demo: bool,
    pub only: Vec<String>,
    pub measure: bool,
}

fn act(f: impl FnOnce(&mut App) + 'static) -> Step {
    Step::Do(Box::new(f))
}

fn shot(tab: Tab, name: impl Into<String>) -> Step {
    Step::Shot { tab, name: name.into(), scroll: None }
}

fn scrolled(tab: Tab, name: impl Into<String>, y: f32) -> Step {
    Step::Shot { tab, name: name.into(), scroll: Some(y) }
}

fn moments(name: &'static str, at: &[u32], action: impl FnOnce(&mut App) + 'static) -> Step {
    Step::Moments { name, action: Some(Box::new(action)), at: at.iter().copied().collect() }
}

/// Останавливаем только то, что запустил этот же прогон.
fn stop_own(app: &mut App) {
    if app.server.started.is_some() {
        views::server::stop(app);
    }
}

/// Все вкладки, окна поверх них и длинные вкладки по частям.
fn tour() -> Vec<Step> {
    let mut s: Vec<Step> = TABS.iter().map(|&(tab, _, name)| shot(tab, name)).collect();
    s.push(act(views::machines::open_wizard));
    s.push(shot(Tab::Machines, "wizard"));
    s.push(act(views::machines::close_wizard));
    s.push(scrolled(Tab::Settings, "settings-2", 620.0));
    s.push(scrolled(Tab::Settings, "settings-3", 1240.0));
    s.push(scrolled(Tab::Settings, "settings", 0.0));
    // окно «?» у параметра и вкладка «Запуск» для своего движка
    s.push(act(|app| {
        if let Some(p) = bflink_engines::params::find("n_cpu_moe") {
            widgets::open_help(&app.tx.ctx, bflink_i18n::tr(p.label), bflink_i18n::tr(p.help));
        }
    }));
    s.push(shot(Tab::Launch, "launch-help"));
    s.push(act(|app| widgets::close_help(&app.tx.ctx)));
    // все группы параметров раскрыты, вкладка прокручена вниз
    s.push(act(|app| app.launch.expand_all = true));
    for (i, y) in [0.0, 900.0, 1800.0, 2700.0, 3600.0].into_iter().enumerate() {
        s.push(scrolled(Tab::Launch, format!("launch-all-{i}"), y));
    }
    // движок меняется только в памяти и возвращается: файл настроек не трогаем
    let engine = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let keep = engine.clone();
    s.push(act(move |app| {
        *keep.borrow_mut() = app.cfg.launch.engine.clone();
        app.cfg.launch.engine = bflink_engines::bfmoe::ENGINE.into();
    }));
    s.push(scrolled(Tab::Launch, "launch-bfmoe", 0.0));
    s.push(scrolled(Tab::Launch, "launch-bfmoe-params", 900.0));
    s.push(act(move |app| {
        app.launch.expand_all = false;
        app.scroll_to = Some(0.0);
        app.cfg.launch.engine = engine.borrow().clone();
    }));
    // все док-панели BFCode
    use views::code::DockTab;
    for (dock, name) in [
        (DockTab::Files, "code-files"),
        (DockTab::Terminal, "code-terminal"),
        (DockTab::Browser, "code-browser"),
        (DockTab::Git, "code-git"),
        (DockTab::Extensions, "code-extensions"),
        (DockTab::More, "code-more"),
    ] {
        s.push(act(move |app| {
            app.tab = Tab::Code;
            app.code.show_sidebar = true;
            app.code.show_inspector = true;
            app.code.dock_tab = dock;
        }));
        s.push(shot(Tab::Code, name));
    }
    s
}

/// Состояния, до которых иначе надо дойти руками: загрузка, пустота, сообщения, фокус,
/// наведение, узкое окно, языки и ход анимаций.
fn states(size: Vec2) -> Vec<Step> {
    let mut s = vec![
        act(|app| {
            app.poll = Default::default();
            app.tab = Tab::Overview;
        }),
        shot(Tab::Overview, "state-loading"),
        shot(Tab::Machines, "state-loading-machines"),
        act(|app| app.cfg.machines.clear()),
        shot(Tab::Machines, "state-empty-machines"),
        shot(Tab::Net, "state-empty-net"),
        shot(Tab::Overview, "state-empty-overview"),
        act(demo::fill),
        act(demo::chat),
        shot(Tab::Chat, "state-chat"),
        act(|app| {
            app.chat.busy = false;
            app.chat.history.clear();
        }),
        // под мышью: свет на строке и подсказка к ней
        Step::Pointer(Some(Pos2::new(90.0, 192.0))),
        shot(Tab::Overview, "state-hover-rail"),
        Step::Pointer(Some(Pos2::new(1180.0, 34.0))),
        shot(Tab::Machines, "state-hover-primary"),
        Step::Pointer(None),
    ];
    s.extend((0..14).map(|_| Step::Press(egui::Key::Tab)));
    s.push(shot(Tab::Machines, "state-focus"));

    s.push(Step::Resize(vec2(960.0, 700.0)));
    for (tab, name) in [
        (Tab::Overview, "narrow-overview"),
        (Tab::Machines, "narrow-machines"),
        (Tab::Settings, "narrow-settings"),
        (Tab::Launch, "narrow-launch"),
        (Tab::Code, "narrow-code"),
    ] {
        s.push(shot(tab, name));
    }
    s.push(Step::Resize(size));

    let before = bflink_i18n::lang();
    for (lang, code) in [(Lang::Ru, "ru"), (Lang::En, "en"), (Lang::Uk, "uk")] {
        s.push(act(move |_| bflink_i18n::set(lang)));
        for (tab, name) in [(Tab::Overview, "overview"), (Tab::Machines, "machines"), (Tab::Settings, "settings")] {
            s.push(shot(tab, format!("lang-{code}-{name}")));
        }
    }
    s.push(act(move |_| bflink_i18n::set(before)));

    let at = [0, 60, 120, 180, 240, 400];
    s.push(shot(Tab::Overview, "motion-start"));
    s.push(moments("motion-tab", &at, |app| app.tab = Tab::Settings));
    s.push(shot(Tab::Overview, "motion-ready"));
    s.push(moments("motion-numbers", &at, demo::next_poll));
    s.push(moments("motion-toast", &at, |app| {
        widgets::toast(&app.tx.ctx.clone(), ToastKind::Done, bflink_i18n::tr("Код скопирован."));
    }));
    // последним: ошибка висит дольше всех и закрыла бы угол остальных снимков
    s.extend([
        act(|app| {
            let ctx = app.tx.ctx.clone();
            widgets::toast(&ctx, ToastKind::Info, bflink_i18n::tr("Модель загружается"));
            widgets::toast(&ctx, ToastKind::Done, bflink_i18n::tr("Код скопирован."));
            widgets::toast(
                &ctx,
                ToastKind::Error,
                bflink_i18n::tr("rpc-server завершился сразу после запуска. Причина — в журнале RPC на машине \
                 (папка llama.cpp, устройство, порт)."),
            );
        }),
        shot(Tab::Overview, "state-toasts"),
    ]);
    s
}

/// Покой на каждой вкладке, потом то, что движется само. Окно настоящее, но за краем экрана:
/// скрытому Windows кадров не даёт, и считать было бы нечего.
fn measuring() -> Vec<Step> {
    let mut s = vec![Step::Sleep(WARMUP)];
    let measure = |tab, name, focused, secs| Step::Measure {
        tab,
        name,
        focused,
        secs: Duration::from_secs(secs),
    };
    for &(tab, _, name) in &TABS {
        s.push(measure(tab, name, true, 9));
    }
    s.push(measure(Tab::Overview, "overview, background window", false, 9));
    s.push(act(|app| app.chat.busy = true));
    s.push(measure(Tab::Chat, "chat busy", true, 6));
    s.push(measure(Tab::Chat, "chat busy, background window", false, 6));
    s.push(act(|app| {
        app.chat.busy = false;
        demo::fill(app);
        app.poll.machines.clear();
    }));
    s.push(measure(Tab::Machines, "machines, first load", true, 6));
    s.push(act(|app| {
        demo::fill(app);
        widgets::toast(&app.tx.ctx.clone(), ToastKind::Info, "toast");
    }));
    s.push(measure(Tab::Overview, "toast on screen, 4 s", true, 6));
    s
}

/// Задана ли отдельная папка профиля. Пустую переменную `bflink_core::paths` не считает
/// заданной: с ней работа шла бы в настоящем профиле.
pub fn own_profile() -> bool {
    is_own(std::env::var_os("BFLINK_HOME"))
}

fn is_own(home: Option<std::ffi::OsString>) -> bool {
    home.is_some_and(|v| !v.is_empty())
}

impl Shots {
    pub fn new(plan: Plan, size: [f32; 2]) -> Self {
        let mut steps: Vec<Step> = Vec::new();
        if plan.measure {
            steps = measuring();
        } else {
            if plan.demo {
                steps.push(act(demo::fill));
                // список моделей и движков читается с диска по-настоящему
                steps.push(Step::Sleep(Duration::from_secs(3)));
            } else {
                steps.push(Step::Sleep(WARMUP));
            }
            steps.extend(tour());
            if plan.demo {
                steps.extend(states(size.into()));
            }
            // сцены создают сессии: в настоящем профиле им делать нечего
            if own_profile() {
                for (name, scene) in views::code::demo::SCENES {
                    steps.push(act(scene));
                    steps.push(shot(Tab::Code, name));
                }
            }
        }
        if let Some(question) = plan.question {
            steps.extend(run(question));
        }
        if !plan.only.is_empty() {
            let wanted = |name: &str| plan.only.iter().any(|o| name.starts_with(o.as_str()));
            steps.retain(|s| match s {
                Step::Shot { name, .. } => wanted(name),
                Step::Moments { name, .. } | Step::Measure { name, .. } => wanted(name),
                _ => true,
            });
        }
        Self {
            dir: plan.dir,
            steps: steps.into(),
            since: Instant::now(),
            pending: None,
            number: 0,
            hidden: plan.hidden && !plan.measure,
            clock: (!plan.measure).then_some(1.0),
            began: 1.0,
            frames: 0,
            advance: STEP,
            focused: true,
            measuring: false,
            events: Vec::new(),
        }
    }

    /// Идёт замер: сводку по кадрам подводит сам сценарий.
    pub fn measuring(&self) -> bool {
        self.measuring
    }

    /// Кадр нарисован.
    pub fn painted(&mut self) {
        self.frames += 1;
    }

    /// Подменяет часы и ввод кадра. Настоящая мышь в снимки не попадает.
    pub fn drive(&mut self, input: &mut egui::RawInput) {
        input.focused = self.focused;
        if let Some(clock) = &mut self.clock {
            *clock += self.advance;
            input.time = Some(*clock);
            input.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::PointerMoved(_)
                        | egui::Event::PointerButton { .. }
                        | egui::Event::Key { .. }
                        | egui::Event::Text(_)
                )
            });
        }
        input.events.append(&mut self.events);
    }

    fn start_next(&mut self) {
        self.since = Instant::now();
        self.began = self.clock.unwrap_or(0.0);
        self.frames = 0;
        self.advance = STEP;
    }

    fn request(&mut self, ctx: &egui::Context) {
        let slot: Slot = Arc::default();
        let target = slot.clone();
        ctx.request_screenshot(move |image| {
            if let Ok(mut s) = target.lock() {
                *s = Some(image);
            }
        });
        self.pending = Some(slot);
    }

    /// Снимок пришёл — сохраняет его. `false` — ещё ждём.
    fn received(&mut self, name: &str) -> bool {
        let image = self
            .pending
            .as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|mut s| s.take()));
        let Some(image) = image else { return false };
        self.pending = None;
        self.number += 1;
        let file = format!("{:02}-{name}.png", self.number);
        if let Err(e) = save_png(&self.dir.join(&file), &image) {
            eprintln!("{file}: {e}");
        }
        true
    }

    pub fn step(&mut self, ctx: &egui::Context, app: &mut App) {
        if self.clock.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if self.hidden {
            // eframe показывает окно после первого кадра: прячем его в том же кадре и дальше
            // просим рисовать невидимое
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        }
        let Some(step) = self.steps.pop_front() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        let elapsed = self.clock.unwrap_or(0.0) - self.began;
        // шаг, который ещё не закончен, возвращается в начало очереди
        let again = match step {
            Step::Do(f) => {
                f(app);
                ctx.request_repaint();
                None
            }
            Step::Sleep(d) => {
                let left = d.saturating_sub(self.since.elapsed());
                ctx.request_repaint_after(left.max(Duration::from_millis(1)));
                (!left.is_zero()).then_some(Step::Sleep(d))
            }
            Step::Resize(size) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                None
            }
            Step::Pointer(at) => {
                self.events.push(at.map_or(egui::Event::PointerGone, egui::Event::PointerMoved));
                None
            }
            Step::Press(key) => {
                self.events.extend([true, false].map(|pressed| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Default::default(),
                }));
                None
            }
            Step::Until(done, limit, what) => {
                if done(app) {
                    None
                } else if self.since.elapsed() > limit {
                    eprintln!("прогон прерван: {what}. {}", app.server.note);
                    self.steps.clear();
                    self.steps.push_back(act(stop_own));
                    self.steps.push_back(Step::Until(
                        |a| !a.server.busy,
                        Duration::from_secs(60),
                        bflink_i18n::tr("остановка"),
                    ));
                    None
                } else {
                    Some(Step::Until(done, limit, what))
                }
            }
            Step::Shot { tab, name, mut scroll } => {
                app.tab = tab;
                // прежняя вкладка рисуется ещё один кадр и прокрутку забрала бы себе
                if self.frames >= 3 {
                    app.scroll_to = scroll.take().or(app.scroll_to);
                }
                if self.pending.is_none() {
                    if elapsed >= PER_TAB {
                        self.request(ctx);
                    }
                    Some(Step::Shot { tab, name, scroll })
                } else if self.received(&name) {
                    None
                } else {
                    Some(Step::Shot { tab, name, scroll })
                }
            }
            Step::Moments { name, mut action, mut at } => {
                if let Some(f) = action.take() {
                    // действие и первые кадры после него — в одно и то же мгновение
                    f(app);
                    self.frames = 0;
                    self.began = self.clock.unwrap_or(0.0);
                    self.advance = 0.0;
                    Some(Step::Moments { name, action, at })
                } else if self.frames < 3 {
                    Some(Step::Moments { name, action, at })
                } else if let Some(ms) = at.front().copied() {
                    if self.pending.is_none() {
                        // запрос исполнится в следующем кадре: к нему и подводим часы
                        self.advance = (f64::from(ms) / 1000.0 - elapsed).max(0.0);
                        self.request(ctx);
                    } else {
                        self.advance = 0.0;
                        if self.received(&format!("{name}-{ms:03}")) {
                            at.pop_front();
                        }
                    }
                    Some(Step::Moments { name, action, at })
                } else {
                    None
                }
            }
            Step::Measure { tab, name, focused, secs } => {
                app.tab = tab;
                // первые полторы секунды вкладка проявляется — это не покой
                const SETTLE: Duration = Duration::from_millis(1500);
                self.focused = focused;
                let spent = self.since.elapsed();
                if spent >= SETTLE && !self.measuring {
                    self.measuring = true;
                    app.frames = Some(FrameStats::new(None));
                }
                if spent >= SETTLE + secs {
                    let line = app.frames.take().map(|f| f.report()).unwrap_or_default();
                    self.measuring = false;
                    self.note(&format!("{name}: {line}"));
                    ctx.request_repaint();
                    None
                } else {
                    let until = if spent < SETTLE { SETTLE } else { SETTLE + secs };
                    ctx.request_repaint_after(until - spent);
                    Some(Step::Measure { tab, name, focused, secs })
                }
            }
        };
        match again {
            Some(step) => self.steps.push_front(step),
            None => self.start_next(),
        }
    }

    fn note(&self, line: &str) {
        use std::io::Write;
        println!("{line}");
        let _ = std::fs::create_dir_all(&self.dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("frames.txt"))
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn run(question: String) -> Vec<Step> {
    vec![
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
        shot(Tab::Chat, "chat-answer"),
        shot(Tab::Launch, "launch-running"),
        act(stop_own),
        Step::Until(
            |a| !a.server.busy && a.poll.server.is_none(),
            Duration::from_secs(60),
            bflink_i18n::tr("сервер не остановился"),
        ),
        Step::Sleep(WARMUP / 2),
        shot(Tab::Overview, "overview-stopped"),
    ]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_variable_is_not_a_profile() {
        assert!(!is_own(None));
        assert!(!is_own(Some("".into())), "пути взяли бы настоящий профиль");
        assert!(is_own(Some("D:/tmp".into())));
    }
}
