//! Единый язык движения: длительности, кривые и частота «живых» индикаторов.
//!
//! Виды не выбирают секунды сами, а берут `Dur`: так весь интерфейс движется одинаково,
//! а «Меньше движения» и «Выключено» действуют сразу везде.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use eframe::egui::{self, emath::easing, Context, Id};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Full = 0,
    /// Только короткое проявление: без сдвигов и бегущих индикаторов.
    Reduced = 1,
    Off = 2,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Full, Level::Reduced, Level::Off];

    pub fn code(self) -> &'static str {
        match self {
            Level::Full => "full",
            Level::Reduced => "reduced",
            Level::Off => "off",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == s)
    }
}

/// Уровень при запуске: `BFLINK_MOTION` (снимки экрана), потом выбор в настройках, потом
/// «Эффекты анимации» Windows. Выключил их там — ждёт того же и здесь.
pub fn choose(env: Option<&str>, saved: Option<&str>, system_animates: bool) -> Level {
    env.and_then(Level::from_code)
        .or_else(|| saved.and_then(Level::from_code))
        .unwrap_or(if system_animates { Level::Full } else { Level::Reduced })
}

/// Меняет уровень во всём интерфейсе, включая собственные анимации egui.
pub fn switch(ctx: &Context, level: Level) {
    set_level(level);
    crate::theme::apply_motion(ctx);
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Full as u8);

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn level() -> Level {
    match LEVEL.load(Ordering::Relaxed) {
        1 => Level::Reduced,
        2 => Level::Off,
        _ => Level::Full,
    }
}

/// Длительность по смыслу движения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dur {
    /// Наведение, нажатие.
    Fast,
    /// Переключатель, маркер, смена вкладки.
    Base,
    /// Панель, карточка, всплывающее меню.
    Slow,
    /// Окно вопроса, первый показ экрана.
    Emph,
}

impl Dur {
    pub fn secs(self) -> f32 {
        let full = match self {
            Dur::Fast => 0.12,
            Dur::Base => 0.18,
            Dur::Slow => 0.24,
            Dur::Emph => 0.32,
        };
        match level() {
            Level::Full => full,
            Level::Reduced => 0.08,
            Level::Off => 0.0,
        }
    }
}

/// Сдвиг в точках: при уменьшенном движении элементы только проявляются на месте.
pub fn offset(px: f32) -> f32 {
    if level() == Level::Full {
        px
    } else {
        0.0
    }
}

/// Состояние «вкл/выкл» как доля 0..1. Уход быстрее появления: закрытое не задерживает.
pub fn toggle(ctx: &Context, id: Id, on: bool, dur: Dur) -> f32 {
    let secs = if on { dur.secs() } else { dur.secs() * 0.7 };
    ctx.animate_bool_with_time_and_easing(id, on, secs, if on { easing::cubic_out } else { easing::cubic_in })
}

/// Плавный переход числа (положение маркера, ширина шкалы): быстрый старт, мягкая остановка.
/// Новая цель на полпути продолжает движение с текущего места.
pub fn value(ctx: &Context, id: Id, target: f32, dur: Dur) -> f32 {
    glide(ctx, id, target, dur.secs())
}

/// То же для показаний, которые меняются от опроса к опросу. Пока окно не в фокусе,
/// число просто меняется: рядом работает модель, и лишние кадры ей мешают.
pub fn reading(ctx: &Context, id: Id, target: f32) -> f32 {
    let secs = if ctx.input(|i| i.focused) { Dur::Slow.secs() } else { 0.0 };
    glide(ctx, id, target, secs)
}

#[derive(Clone, Copy)]
struct Glide {
    from: f32,
    to: f32,
    t0: f64,
}

/// `secs = 0` — сразу встать на место.
pub fn glide(ctx: &Context, id: Id, target: f32, secs: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let key = id.with("glide");
    let at = |g: &Glide| {
        let t = if secs > 0.0 { ((now - g.t0) as f32 / secs).clamp(0.0, 1.0) } else { 1.0 };
        egui::lerp(g.from..=g.to, easing::cubic_out(t))
    };
    let mut g = ctx
        .data(|d| d.get_temp::<Glide>(key))
        .unwrap_or(Glide { from: target, to: target, t0: now });
    if g.to != target {
        g = Glide { from: at(&g), to: target, t0: now };
    }
    let v = at(&g);
    ctx.data_mut(|d| d.insert_temp(key, g));
    if v != target {
        ctx.request_repaint();
    }
    v
}

/// Появление: 0 → 1 с момента, когда `id` нарисовали впервые.
pub fn enter(ctx: &Context, id: Id, dur: Dur) -> f32 {
    enter_after(ctx, id, dur, 0.0)
}

/// Появление строк списка волной. После шестой строки задержка не растёт, иначе
/// длинный список пришлось бы ждать.
pub fn stagger(ctx: &Context, id: Id, index: usize, dur: Dur) -> f32 {
    let step = if level() == Level::Full { 0.03 } else { 0.0 };
    enter_after(ctx, id, dur, step * index.min(6) as f32)
}

fn enter_after(ctx: &Context, id: Id, dur: Dur, delay: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let t0 = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id.with("enter-t0"), || now));
    let secs = dur.secs();
    if secs <= 0.0 {
        return 1.0;
    }
    let t = (((now - t0) as f32 - delay) / secs).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    easing::cubic_out(t)
}

/// Забыть появление `id`: следующий показ снова будет плавным (меню, всплывающее окно).
pub fn reset(ctx: &Context, id: Id) {
    ctx.data_mut(|d| d.remove::<f64>(id.with("enter-t0")));
}

/// Время для «живых» индикаторов и заказ следующего кадра. Видеокарта занята моделью,
/// поэтому не чаще 30 кадров в секунду, а в фоновом окне — четырёх. `None` — рисовать
/// неподвижно.
pub fn ambient(ctx: &Context) -> Option<f32> {
    if level() != Level::Full {
        return None;
    }
    let (time, focused) = ctx.input(|i| (i.time, i.focused));
    ctx.request_repaint_after(Duration::from_millis(if focused { 33 } else { 250 }));
    Some(time as f32)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Уровень движения общий для процесса: тесты, которые его меняют, идут по очереди.
    pub(crate) static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn frame(ctx: &Context, time: f64, f: impl FnMut(&mut egui::Ui)) {
        let input = egui::RawInput { time: Some(time), focused: true, ..Default::default() };
        ctx.run_ui(input, f).textures_delta.clear();
    }

    #[test]
    fn entrance_runs_once_and_ends_at_one() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_level(Level::Full);
        let (ctx, id) = (Context::default(), Id::unique("x"));
        let mut seen = Vec::new();
        for t in [10.0, 10.1, 10.24, 11.0] {
            frame(&ctx, t, |ui| seen.push(enter(ui.ctx(), id, Dur::Slow)));
        }
        assert_eq!(seen[0], 0.0);
        assert!(seen[1] > 0.3 && seen[1] < 1.0, "{seen:?}");
        assert_eq!(seen[3], 1.0);
        reset(&ctx, id);
        frame(&ctx, 12.0, |ui| assert_eq!(enter(ui.ctx(), id, Dur::Slow), 0.0));
    }

    #[test]
    fn off_and_reduced_really_remove_motion() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = Context::default();
        set_level(Level::Off);
        frame(&ctx, 1.0, |ui| {
            assert_eq!(enter(ui.ctx(), Id::unique("a"), Dur::Emph), 1.0);
            assert_eq!(ambient(ui.ctx()), None);
        });
        set_level(Level::Reduced);
        assert_eq!(offset(10.0), 0.0);
        assert!(Dur::Emph.secs() <= 0.08);
        set_level(Level::Full);
        assert_eq!(offset(10.0), 10.0);
    }

    #[test]
    fn a_new_target_continues_from_the_current_place() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_level(Level::Full);
        let (ctx, id) = (Context::default(), Id::unique("v"));
        let mut seen = Vec::new();
        for (t, target) in [(1.0, 0.0), (2.0, 100.0), (2.09, 100.0), (2.1, 0.0), (2.5, 0.0)] {
            frame(&ctx, t, |ui| seen.push(value(ui.ctx(), id, target, Dur::Base)));
        }
        assert_eq!(seen[1], 0.0, "в кадр смены цели остаёмся на месте");
        assert!(seen[2] > 50.0 && seen[2] < 100.0, "{seen:?}");
        assert!(seen[3] >= seen[2], "разворот начинается с текущего места: {seen:?}");
        assert_eq!(seen[4], 0.0);
    }

    #[test]
    fn readings_do_not_animate_in_a_background_window() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_level(Level::Full);
        let (ctx, id) = (Context::default(), Id::unique("r"));
        for (t, target) in [(1.0, 0.0), (4.0, 50.0)] {
            let input = egui::RawInput { time: Some(t), focused: false, ..Default::default() };
            ctx.run_ui(input, |ui| assert_eq!(reading(ui.ctx(), id, target), target))
                .textures_delta
                .clear();
        }
    }

    #[test]
    fn the_saved_choice_beats_windows_and_the_variable_beats_both() {
        assert_eq!(choose(None, None, true), Level::Full);
        assert_eq!(choose(None, None, false), Level::Reduced);
        assert_eq!(choose(None, Some("full"), false), Level::Full);
        assert_eq!(choose(Some("off"), Some("full"), true), Level::Off);
        assert_eq!(choose(Some("что-то"), Some("off"), true), Level::Off);
    }

    #[test]
    fn levels_survive_saving() {
        for l in Level::ALL {
            assert_eq!(Level::from_code(l.code()), Some(l));
        }
        assert_eq!(Level::from_code("?"), None);
    }
}
