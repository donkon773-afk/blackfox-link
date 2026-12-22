//! Лента переписки: рисует только видимые записи и сама решает, где стоит прокрутка.
//!
//! Высота записи известна, лишь когда она нарисована. Поэтому запись, которая впервые
//! попадает на экран, сначала меряется невидимо, и только потом лента рисуется: иначе при
//! прокрутке вверх текст прыгал бы на разницу между оценкой и настоящей высотой.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use bflink_i18n::tr;
use eframe::egui::{
    self, emath::easing, pos2, vec2, CornerRadius, CursorIcon, FontId, Rect, Sense, Stroke, StrokeKind, Ui,
    UiBuilder,
};

use super::parts::{self, Glyph, TALL};
use crate::motion::{self, Dur};
use crate::theme;

/// Шире строки читать тяжело: на большом экране лента стоит колонкой посередине.
pub const WIDEST: f32 = 860.0;
/// Запас за краями экрана: записи готовы раньше, чем до них докрутят.
const MARGIN: f32 = 160.0;
/// Сколько времени кадра можно тратить на высоты записей, которых ещё не видно.
const SPARE: Duration = Duration::from_millis(3);
const FLASH: f64 = 1.4;

pub struct Row {
    pub key: u64,
    /// Оценка высоты до первого измерения.
    pub guess: f32,
    /// Отступ от предыдущей записи.
    pub gap: f32,
}

struct Slot {
    key: u64,
    gap: f32,
    height: f32,
    sure: bool,
    /// Когда запись появилась на глазах у пользователя.
    born: Option<f64>,
}

pub struct Feed {
    slots: Vec<Slot>,
    stamp: Option<u64>,
    width: f32,
    /// Масштаб, язык и шрифт: с ними меняются все высоты.
    look: u64,
    offset: f32,
    /// Лента держится за последнюю запись.
    pub stuck: bool,
    unseen: usize,
    jump: Option<u64>,
    flash: Option<(u64, f64)>,
    last_pass: u64,
    spare: Duration,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            stamp: None,
            width: 0.0,
            look: 0,
            offset: 0.0,
            stuck: true,
            unseen: 0,
            jump: None,
            flash: None,
            last_pass: 0,
            spare: SPARE,
        }
    }
}

pub fn key(what: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    what.hash(&mut h);
    h.finish()
}

impl Feed {
    /// Новый состав ленты, если он изменился. Записи из `calm` не проявляются: их текст
    /// только что был на экране.
    pub fn rows(&mut self, now: f64, stamp: u64, calm: &HashSet<u64>, build: impl FnOnce() -> Vec<Row>) {
        if self.stamp == Some(stamp) {
            return;
        }
        let opened = self.stamp.is_none();
        self.stamp = Some(stamp);
        let mut old: HashMap<u64, Slot> = self.slots.drain(..).map(|s| (s.key, s)).collect();
        self.slots = build()
            .into_iter()
            .map(|r| match old.remove(&r.key) {
                Some(s) => Slot { gap: r.gap, ..s },
                None => {
                    let fresh = !opened && !calm.contains(&r.key);
                    self.unseen += (fresh && !self.stuck) as usize;
                    Slot { key: r.key, gap: r.gap, height: r.guess, sure: false, born: fresh.then_some(now) }
                }
            })
            .collect();
    }

    pub fn jump_to(&mut self, key: u64) {
        self.jump = Some(key);
    }

    pub fn to_end(&mut self) {
        self.stuck = true;
    }

    fn top(&self, index: usize) -> f32 {
        self.slots[..index].iter().map(|s| s.gap + s.height).sum::<f32>() + self.slots[index].gap
    }

    fn total(&self) -> f32 {
        self.slots.iter().map(|s| s.gap + s.height).sum::<f32>() + 14.0
    }

    /// `draw(ui, номер)` рисует запись и возвращает, на сколько выросла её часть выше экрана.
    pub fn show(&mut self, ui: &mut Ui, draw: &mut dyn FnMut(&mut Ui, usize) -> f32) {
        let ctx = ui.ctx().clone();
        let (area, view) = (ui.available_rect_before_wrap(), ui.available_height());
        let (pass, now) = (ctx.cumulative_pass_nr(), ctx.input(|i| i.time));
        // ленту не было видно — то, что пришло за это время, уже не новое
        let returned = pass > self.last_pass + 2;
        self.last_pass = pass;
        if returned {
            self.slots.iter_mut().for_each(|s| s.born = None);
        }

        let snap = self.follow(ui, view, returned);
        let set = self.offset;
        let (mut shift, mut total) = (0.0, 0.0);
        let out = ui
            .scope(|ui| {
                // границы здесь меняются каждый кадр, «пружина» приняла бы это за перелёт
                ui.spacing_mut().scroll.kinetic.rubber_band = false;
                egui::ScrollArea::vertical()
                    .id_salt("feed")
                    .auto_shrink([false, false])
                    .content_margin(0)
                    .vertical_scroll_offset(set)
                    .show_viewport(ui, |ui, _| {
                        shift = self.paint(ui, set, view, snap, now, draw);
                        total = self.total();
                        ui.set_height(total);
                        ui.set_width(ui.available_width());
                    })
            })
            .inner;

        let max = (total - view).max(0.0);
        let moved = out.state.clamped_offset().y - set.clamp(0.0, max);
        self.offset = (set + shift + moved).clamp(0.0, max);
        if moved < -0.5 {
            self.stuck = false;
        } else if (moved > 0.5 && self.offset >= max - 2.0) || max <= 0.0 {
            self.stuck = true;
        }
        if self.stuck {
            self.unseen = 0;
        }
        self.end_button(ui, area, max);
    }

    /// Плавно догоняет конец ленты. `true` — встать в конец сразу, без движения.
    fn follow(&mut self, ui: &Ui, view: f32, returned: bool) -> bool {
        if !self.stuck || self.jump.is_some() {
            return false;
        }
        let max = (self.total() - view).max(0.0);
        let left = max - self.offset;
        if returned || motion::level() != motion::Level::Full || left > view * 1.5 {
            self.offset = max;
            return true;
        }
        if left <= 0.75 {
            self.offset = max;
            return false;
        }
        // пока нажата кнопка мыши, пользователь выделяет текст — не уводим его из-под руки
        let holding = ui.input(|i| i.pointer.primary_down()) && ui.rect_contains_pointer(ui.available_rect_before_wrap());
        if !holding {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            self.offset += (left * (1.0 - (-dt * 16.0).exp())).max(0.5).min(left);
        }
        ui.ctx().request_repaint();
        false
    }

    /// Возвращает, на сколько сдвинулось содержимое, чтобы видимое осталось на месте.
    fn paint(
        &mut self,
        ui: &mut Ui,
        set: f32,
        view: f32,
        snap: bool,
        now: f64,
        draw: &mut dyn FnMut(&mut Ui, usize) -> f32,
    ) -> f32 {
        if self.slots.is_empty() {
            return 0.0;
        }
        let full = ui.available_width();
        let width = full.min(WIDEST).floor();
        let left = (ui.max_rect().left() + (full - width) * 0.5).floor();
        let base = ui.max_rect().top();
        let mut offset = set;

        let look = key((ui.ctx().pixels_per_point().to_bits(), bflink_i18n::lang().native_name(), parts::bold_ready(ui.ctx())));
        if self.width != width || self.look != look {
            (self.width, self.look) = (width, look);
            // держимся за верхнюю видимую запись, а не за число точек
            let first = self.first_visible(offset);
            let part = (offset - self.top(first)) / self.slots[first].height.max(1.0);
            self.slots.iter_mut().for_each(|s| s.sure = false);
            if !self.stuck {
                self.measure(ui, left, first, draw);
                offset = self.top(first) + part * self.slots[first].height;
            }
        }
        if let Some(i) = self.jump.take().and_then(|k| self.slots.iter().position(|s| s.key == k)) {
            self.stuck = false;
            self.flash = Some((self.slots[i].key, now));
            // записи ниже цели тоже нужны точными: от них зависит предел прокрутки
            let mut below = 0.0;
            for n in i..self.slots.len() {
                self.measure(ui, left, n, draw);
                below += self.slots[n].height;
                if below > view {
                    break;
                }
            }
            offset = (self.top(i) - 10.0).clamp(0.0, (self.total() - view).max(0.0));
        }
        loop {
            if snap {
                offset = (self.total() - view).max(0.0);
            }
            let Some(i) = self.unsure_in(offset - MARGIN, offset + view + MARGIN) else { break };
            let above = self.top(i) < offset;
            let delta = self.measure(ui, left, i, draw);
            if above {
                offset += delta;
            }
        }

        let origin = base + set - offset;
        let mut y = 0.0;
        let mut grew = 0.0;
        for i in 0..self.slots.len() {
            let top = y + self.slots[i].gap;
            let height = self.slots[i].height;
            y = top + height;
            if y < offset - MARGIN || top > offset + view + MARGIN {
                // за экраном проявлять нечего
                self.slots[i].born = None;
                continue;
            }
            let mut at = pos2(left, origin + top);
            let shown = self.shown(i, now);
            at.y += motion::offset(6.0) * (1.0 - shown);
            if let Some((k, t0)) = self.flash.filter(|(k, _)| *k == self.slots[i].key) {
                let t = ((now - t0) / FLASH) as f32;
                if t < 1.0 {
                    let rect = Rect::from_min_size(at, vec2(width, height)).expand2(vec2(8.0, 6.0));
                    let color = theme::ACCENT.gamma_multiply(0.12 * (1.0 - t));
                    ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_S), color);
                    ui.ctx().request_repaint();
                } else {
                    self.flash = self.flash.filter(|f| f.0 != k);
                }
            }
            let mut child = parts::child_at(ui, self.slots[i].key, at, width);
            if shown < 1.0 {
                child.multiply_opacity(shown);
                ui.ctx().request_repaint();
            }
            grew += draw(&mut child, i);
            let real = child.min_rect().height().ceil();
            if real != height {
                // раскрытый блок и печатающийся ответ растут вниз
                self.slots[i].height = real;
                y = top + real;
                ui.ctx().request_repaint();
            }
        }
        offset += grew;

        // высоты остальных записей: без них ползунок и переход по оглавлению неточны
        let started = Instant::now();
        while started.elapsed() < self.spare {
            let Some(i) = self.slots.iter().rposition(|s| !s.sure) else { break };
            let above = self.top(i) < offset;
            let delta = self.measure(ui, left, i, draw);
            if above {
                offset += delta;
            }
        }
        if self.slots.iter().any(|s| !s.sure) {
            ui.ctx().request_repaint();
        }
        offset - set
    }

    fn first_visible(&self, offset: f32) -> usize {
        let mut y = 0.0;
        for (i, s) in self.slots.iter().enumerate() {
            y += s.gap + s.height;
            if y > offset {
                return i;
            }
        }
        self.slots.len().saturating_sub(1)
    }

    fn unsure_in(&self, from: f32, to: f32) -> Option<usize> {
        let mut y = 0.0;
        for (i, s) in self.slots.iter().enumerate() {
            let top = y + s.gap;
            y = top + s.height;
            if top > to {
                return None;
            }
            if !s.sure && y >= from {
                return Some(i);
            }
        }
        None
    }

    /// Настоящая высота записи. Возвращает разницу с прежней.
    fn measure(&mut self, ui: &mut Ui, left: f32, index: usize, draw: &mut dyn FnMut(&mut Ui, usize) -> f32) -> f32 {
        let slot = &mut self.slots[index];
        let rect = Rect::from_min_size(pos2(left, 0.0), vec2(self.width, TALL));
        let builder = UiBuilder::new().id_salt(("measure", slot.key)).max_rect(rect).invisible();
        let mut child = ui.new_child(builder.layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(Rect::NOTHING);
        draw(&mut child, index);
        let height = child.min_rect().height().ceil();
        let delta = height - slot.height;
        (slot.height, slot.sure) = (height, true);
        delta
    }

    fn shown(&mut self, index: usize, now: f64) -> f32 {
        let secs = Dur::Slow.secs();
        let Some(born) = self.slots[index].born else { return 1.0 };
        let t = if secs > 0.0 { ((now - born) as f32 / secs).clamp(0.0, 1.0) } else { 1.0 };
        if t >= 1.0 {
            self.slots[index].born = None;
        }
        easing::cubic_out(t)
    }

    fn end_button(&mut self, ui: &mut Ui, area: Rect, max: f32) {
        let id = ui.scope_id().with("to-end");
        let away = !self.stuck && max - self.offset > 90.0;
        let t = motion::toggle(ui.ctx(), id.with("shown"), away, Dur::Base);
        if t <= 0.0 {
            return;
        }
        let label = if self.unseen > 0 {
            format!("{} · {}", tr("К последнему"), self.unseen)
        } else {
            tr("К последнему").to_string()
        };
        let galley = ui.painter().layout_no_wrap(label.clone(), FontId::proportional(12.5), theme::TEXT);
        let size = vec2(galley.size().x + 42.0, 30.0);
        let bottom = area.bottom() - 10.0 + motion::offset(8.0) * (1.0 - t);
        let rect = Rect::from_min_size(pos2((area.center().x - size.x * 0.5).round(), (bottom - size.y).round()), size);
        let r = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, &label));
        let hover = motion::toggle(ui.ctx(), id.with("hover"), r.hovered(), Dur::Fast);
        let p = ui.painter();
        let round = CornerRadius::same(15);
        let mut shadow = crate::widgets::soft_shadow(theme::BG, hover);
        shadow.color = shadow.color.gamma_multiply(t);
        p.add(shadow.as_shape(rect, round));
        p.rect(
            rect,
            round,
            crate::widgets::mix(theme::BG2, theme::BG3, hover).gamma_multiply(t),
            Stroke::new(1.0, crate::widgets::mix(theme::LINE2, theme::SIGNAL, 0.25 + hover * 0.4).gamma_multiply(t)),
            StrokeKind::Inside,
        );
        let color = theme::TEXT.gamma_multiply(t);
        let mark = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(13.0, 13.0));
        parts::paint(p, mark, Glyph::Down, theme::SIGNAL.gamma_multiply(t));
        p.galley_with_override_text_color(pos2(rect.left() + 30.0, rect.center().y - galley.size().y * 0.5), galley, color);
        if r.clicked() {
            // издалека сразу к последнему экрану, а дальше — плавно
            self.offset = self.offset.max(max - area.height());
            self.stuck = true;
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, MouseWheelUnit, RawInput, TouchPhase};

    const VIEW: f32 = 400.0;

    struct Bench {
        ctx: egui::Context,
        feed: Feed,
        heights: Vec<f32>,
        time: f64,
        /// Где на экране нарисован верх каждой записи в последнем кадре.
        seen: HashMap<usize, f32>,
        drawn: usize,
    }

    impl Bench {
        fn new(heights: Vec<f32>) -> Self {
            motion::set_level(motion::Level::Full);
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx);
            Self { ctx, feed: Feed::default(), heights, time: 0.0, seen: HashMap::new(), drawn: 0 }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                time: Some(self.time),
                predicted_dt: 1.0 / 60.0,
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, VIEW))),
                events,
                focused: true,
                ..Default::default()
            };
            let (feed, heights) = (&mut self.feed, &self.heights);
            self.seen.clear();
            self.drawn = 0;
            let (seen, drawn, now) = (&mut self.seen, &mut self.drawn, self.time);
            self.ctx
                .clone()
                .run_ui(input, |ui| {
                    feed.rows(now, heights.len() as u64, &HashSet::new(), || {
                        (0..heights.len()).map(|i| Row { key: i as u64, guess: 50.0, gap: 10.0 }).collect()
                    });
                    feed.show(ui, &mut |ui, i| {
                        *drawn += 1;
                        if ui.clip_rect().is_positive() {
                            seen.insert(i, ui.max_rect().top());
                        }
                        ui.allocate_space(vec2(100.0, heights[i]));
                        0.0
                    });
                })
                .textures_delta
                .clear();
        }

        fn wheel(&mut self, points: f32) {
            let event = Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0.0, points),
                phase: TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(pos2(200.0, 200.0)), event]);
        }

        fn settle(&mut self) {
            for _ in 0..90 {
                self.frame(vec![]);
            }
        }

        fn bottom_gap(&self) -> f32 {
            (self.feed.total() - VIEW).max(0.0) - self.feed.offset
        }
    }

    fn uneven(n: usize) -> Vec<f32> {
        (0..n).map(|i| 20.0 + (i * 37 % 211) as f32).collect()
    }

    #[test]
    fn opens_at_the_last_entry_without_motion() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(300));
        b.frame(vec![]);
        let last = b.seen[&299] + b.heights[299];
        assert!((last - (VIEW - 14.0)).abs() < 1.5, "{last}");
        assert!(b.feed.slots.iter().all(|s| s.born.is_none()));
    }

    #[test]
    fn a_new_entry_glides_in_and_stays_in_view() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(50));
        b.settle();
        b.heights.push(180.0);
        let mut gaps = Vec::new();
        for _ in 0..30 {
            b.frame(vec![]);
            gaps.push(b.bottom_gap());
        }
        assert!(gaps[0] > 20.0, "без рывка: {gaps:?}");
        assert!(gaps.windows(2).all(|w| w[1] <= w[0]), "{gaps:?}");
        b.settle();
        assert!(b.bottom_gap() < 1.0);
    }

    #[test]
    fn the_feed_does_not_fight_the_user() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(80));
        b.settle();
        b.wheel(120.0);
        b.settle();
        assert!(!b.feed.stuck);
        let watched = *b.seen.keys().min().unwrap() + 2;
        let before = b.seen[&watched];
        for _ in 0..5 {
            b.heights.push(90.0);
            b.settle();
        }
        assert!((b.seen[&watched] - before).abs() < 1.0, "текст уехал из-под глаз");
        assert_eq!(b.feed.unseen, 5);
        // докрутил до конца сам — лента снова следит за последней записью
        for _ in 0..20 {
            b.wheel(-400.0);
        }
        b.settle();
        assert!(b.feed.stuck && b.feed.unseen == 0);
        b.heights.push(300.0);
        b.settle();
        assert!(b.bottom_gap() < 1.0);
    }

    /// Оценка высоты всегда неверна, но при прокрутке текст сдвигается ровно на колесо.
    #[test]
    fn scrolling_into_unmeasured_entries_never_jumps() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(400));
        b.feed.spare = Duration::ZERO;
        b.frame(vec![]);
        for step in 0..60 {
            let before = b.seen.clone();
            let from = b.feed.offset;
            let total = b.feed.total();
            b.wheel(60.0);
            let moves: Vec<f32> =
                b.seen.iter().filter_map(|(i, y)| before.get(i).map(|old| y - old)).collect();
            assert!(!moves.is_empty());
            let first = moves[0];
            assert!(moves.iter().all(|m| (m - first).abs() < 1.5), "шаг {step}: {moves:?}");
            assert!((0.0..=130.0).contains(&first), "шаг {step}: {first} ({from} из {total})");
        }
    }

    #[test]
    fn a_new_width_keeps_the_place() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(200));
        b.settle();
        b.wheel(3_000.0);
        b.settle();
        let first = b.feed.first_visible(b.feed.offset);
        b.feed.width = 1.0; // как после изменения ширины окна
        b.heights.iter_mut().for_each(|h| *h *= 1.7);
        b.settle();
        let now = b.feed.first_visible(b.feed.offset);
        assert!(now.abs_diff(first) <= 1, "{first} -> {now}");
    }

    #[test]
    fn jump_puts_the_entry_at_the_top() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(300));
        b.frame(vec![]);
        b.feed.jump_to(120);
        b.settle();
        assert!((b.seen[&120] - 10.0).abs() < 1.5, "{:?}", b.seen.get(&120));
        assert!(!b.feed.stuck);
    }

    #[test]
    fn only_visible_entries_are_drawn() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = Bench::new(uneven(5_000));
        // высоты досчитываются порциями по несколько миллисекунд
        for _ in 0..600 {
            b.frame(vec![]);
            if b.feed.slots.iter().all(|s| s.sure) {
                break;
            }
        }
        b.frame(vec![]);
        assert!(b.drawn < 30, "{}", b.drawn);
    }
}
