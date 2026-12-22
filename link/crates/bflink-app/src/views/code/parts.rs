//! Мелкие детали вкладки BFCode: значки, полужирный шрифт, раскрывающиеся блоки.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use eframe::egui::{
    self, emath::Rot2, pos2, vec2, Align, Color32, Context, CornerRadius, CursorIcon, FontData, FontFamily, FontId, Id,
    Layout, Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextureHandle, Ui,
    UiBuilder,
};

use super::live::Kind;
use crate::motion::{self, Dur};
use crate::theme;

/// Высота, которой хватит любому содержимому: у вложенного блока она не ограничена.
pub const TALL: f32 = 1.0e6;

// ------------------------------------------------------------ шрифт

fn bold_family() -> FontFamily {
    static NAME: OnceLock<Arc<str>> = OnceLock::new();
    FontFamily::Name(NAME.get_or_init(|| "semibold".into()).clone())
}

/// Есть ли полужирное начертание. Если тема его не завела, добавляем сами; шрифт
/// появится со следующего кадра. `.strong()` в egui меняет только цвет.
pub fn bold_ready(ctx: &Context) -> bool {
    let family = bold_family();
    let mut fonts = ctx.fonts(|f| {
        let defs = f.definitions();
        (!defs.families.contains_key(&family)).then(|| defs.clone())
    });
    let Some(defs) = &mut fonts else { return true };
    let mut list = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    if let Some(bytes) = ["seguisb.ttf", "segoeuib.ttf"]
        .iter()
        .find_map(|f| std::fs::read(format!(r"{dir}\Fonts\{f}")).ok())
    {
        defs.font_data.insert("ui-semibold".into(), FontData::from_owned(bytes).into());
        list.insert(0, "ui-semibold".into());
    }
    defs.families.insert(family, list);
    ctx.set_fonts(defs.clone());
    ctx.request_repaint();
    false
}

pub fn bold(ctx: &Context, size: f32) -> FontId {
    if bold_ready(ctx) {
        FontId::new(size, bold_family())
    } else {
        FontId::proportional(size)
    }
}

/// Подпись полужирным.
pub fn strong(ui: &Ui, text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(bold(ui.ctx(), size)).color(theme::TEXT)
}

// ------------------------------------------------------------ значки

/// Значки нарисованы линиями на сетке 16×16: символы шрифта разной толщины и высоты,
/// а части из них в шрифтах Windows нет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Glyph {
    Tool(Kind),
    /// Стрелка раскрытия: 0 — вправо, 1 — вниз.
    Chevron(f32),
    Check,
    Cross,
    Stop,
    Copy,
    Down,
    Up,
    Plus,
    Clip,
    Folder,
    Target,
    Left,
    Right,
    Squeeze,
    List,
    Sliders,
    Refresh,
    Diff,
}

pub fn paint(p: &Painter, rect: Rect, glyph: Glyph, color: Color32) {
    let k = rect.width() / 16.0;
    let at = |x: f32, y: f32| rect.min + vec2(x * k, y * k);
    let pen = Stroke::new((1.35 * k).max(1.0), color);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), pen));
    };
    let frame = |x0: f32, y0: f32, x1: f32, y1: f32, r: u8| {
        p.rect_stroke(Rect::from_min_max(at(x0, y0), at(x1, y1)), CornerRadius::same(r), pen, StrokeKind::Middle);
    };
    match glyph {
        Glyph::Tool(kind) => match kind {
            Kind::Read => {
                line(&[(9.5, 2.0), (4.0, 2.0), (4.0, 14.0), (12.0, 14.0), (12.0, 4.5), (9.5, 2.0), (9.5, 4.5), (12.0, 4.5)]);
                line(&[(6.3, 8.0), (9.7, 8.0)]);
                line(&[(6.3, 10.8), (9.7, 10.8)]);
            }
            Kind::Search => {
                p.circle_stroke(at(7.0, 7.0), 4.3 * k, pen);
                line(&[(10.2, 10.2), (13.8, 13.8)]);
            }
            Kind::Edit => {
                line(&[(3.0, 13.0), (3.6, 10.0), (11.0, 2.6), (13.4, 5.0), (6.0, 12.4), (3.0, 13.0)]);
                line(&[(9.4, 4.2), (11.8, 6.6)]);
            }
            Kind::Run => {
                frame(2.0, 3.0, 14.0, 13.0, 2);
                line(&[(4.8, 6.0), (6.8, 8.0), (4.8, 10.0)]);
                line(&[(8.4, 10.2), (11.2, 10.2)]);
            }
            Kind::Git => {
                p.circle_stroke(at(4.6, 3.8), 1.8 * k, pen);
                p.circle_stroke(at(4.6, 12.2), 1.8 * k, pen);
                p.circle_stroke(at(11.4, 5.8), 1.8 * k, pen);
                line(&[(4.6, 5.6), (4.6, 10.4)]);
                line(&[(11.4, 7.6), (10.6, 9.0), (4.9, 9.4)]);
            }
            Kind::Web => {
                p.circle_stroke(at(8.0, 8.0), 5.8 * k, pen);
                line(&[(2.2, 8.0), (13.8, 8.0)]);
                line(&[(8.0, 2.2), (5.8, 5.0), (5.8, 11.0), (8.0, 13.8), (10.2, 11.0), (10.2, 5.0), (8.0, 2.2)]);
            }
            Kind::Image => {
                frame(2.0, 3.0, 14.0, 13.0, 2);
                p.circle_filled(at(5.6, 6.2), 1.1 * k, color);
                line(&[(2.6, 11.6), (6.2, 8.8), (8.2, 10.4), (10.8, 7.4), (13.6, 10.4)]);
            }
            Kind::Link => {
                line(&[(5.4, 2.4), (5.4, 5.0)]);
                line(&[(10.6, 2.4), (10.6, 5.0)]);
                line(&[(3.6, 5.2), (12.4, 5.2), (12.4, 7.6), (10.4, 10.2), (5.6, 10.2), (3.6, 7.6), (3.6, 5.2)]);
                line(&[(8.0, 10.2), (8.0, 14.0)]);
            }
            Kind::Agent => {
                p.circle_stroke(at(8.0, 5.0), 2.7 * k, pen);
                line(&[(2.8, 13.6), (3.6, 11.0), (6.0, 9.8), (10.0, 9.8), (12.4, 11.0), (13.2, 13.6)]);
            }
            Kind::Plan => {
                line(&[(2.4, 4.2), (3.4, 5.2), (5.2, 3.0)]);
                line(&[(7.4, 4.2), (13.6, 4.2)]);
                line(&[(2.4, 11.2), (3.4, 12.2), (5.2, 10.0)]);
                line(&[(7.4, 11.2), (13.6, 11.2)]);
            }
            Kind::Other => {
                p.circle_stroke(at(8.0, 8.0), 2.2 * k, pen);
                for a in 0..6 {
                    let v = egui::Vec2::angled(a as f32 * std::f32::consts::TAU / 6.0);
                    p.line_segment([at(8.0, 8.0) + v * 3.9 * k, at(8.0, 8.0) + v * 5.9 * k], pen);
                }
            }
        },
        Glyph::Chevron(t) => {
            let turn = Rot2::from_angle(std::f32::consts::FRAC_PI_2 * t);
            let pts = [vec2(-1.8, -3.6), vec2(1.8, 0.0), vec2(-1.8, 3.6)];
            p.add(Shape::line(pts.iter().map(|v| rect.center() + turn * (*v * k)).collect(), pen));
        }
        Glyph::Check => line(&[(3.4, 8.4), (6.6, 11.6), (12.8, 4.8)]),
        Glyph::Cross => {
            line(&[(4.2, 4.2), (11.8, 11.8)]);
            line(&[(11.8, 4.2), (4.2, 11.8)]);
        }
        Glyph::Stop => {
            p.rect_filled(Rect::from_min_max(at(4.5, 4.5), at(11.5, 11.5)), CornerRadius::same(2), color);
        }
        Glyph::Copy => {
            frame(5.4, 5.4, 13.4, 13.4, 2);
            line(&[(3.6, 10.4), (2.6, 10.0), (2.6, 3.4), (3.4, 2.6), (10.0, 2.6), (10.4, 3.4)]);
        }
        Glyph::Down => {
            line(&[(8.0, 3.0), (8.0, 12.6)]);
            line(&[(4.0, 8.8), (8.0, 12.8), (12.0, 8.8)]);
        }
        Glyph::Up => {
            line(&[(8.0, 13.0), (8.0, 3.4)]);
            line(&[(4.0, 7.2), (8.0, 3.2), (12.0, 7.2)]);
        }
        Glyph::Plus => {
            line(&[(8.0, 3.2), (8.0, 12.8)]);
            line(&[(3.2, 8.0), (12.8, 8.0)]);
        }
        Glyph::Clip => line(&[
            (12.6, 7.4), (7.4, 12.6), (4.8, 12.8), (3.2, 11.2), (3.4, 8.6), (9.0, 3.0), (11.0, 2.8), (12.4, 4.2),
            (12.2, 6.2), (7.0, 11.4), (5.6, 11.0), (5.4, 9.8), (9.8, 5.4),
        ]),
        Glyph::Target => {
            p.circle_stroke(at(8.0, 8.0), 4.6 * k, pen);
            for (from, to) in [((8.0, 1.6), (8.0, 5.6)), ((8.0, 10.4), (8.0, 14.4)), ((1.6, 8.0), (5.6, 8.0)), ((10.4, 8.0), (14.4, 8.0))] {
                line(&[from, to]);
            }
        }
        Glyph::Folder => {
            line(&[(2.0, 12.6), (2.0, 3.6), (6.4, 3.6), (8.0, 5.4), (14.0, 5.4), (14.0, 12.6), (2.0, 12.6)]);
        }
        Glyph::Left | Glyph::Right => {
            frame(2.0, 3.0, 14.0, 13.0, 2);
            let x = if glyph == Glyph::Left { 6.2 } else { 9.8 };
            line(&[(x, 3.0), (x, 13.0)]);
        }
        Glyph::Squeeze => {
            line(&[(8.0, 1.8), (8.0, 6.0)]);
            line(&[(5.8, 4.0), (8.0, 6.2), (10.2, 4.0)]);
            line(&[(8.0, 14.2), (8.0, 10.0)]);
            line(&[(5.8, 12.0), (8.0, 9.8), (10.2, 12.0)]);
        }
        Glyph::Sliders => {
            for (y, x) in [(4.0, 10.6), (8.0, 5.4), (12.0, 9.0)] {
                line(&[(2.4, y), (x - 1.7, y)]);
                line(&[(x + 1.7, y), (13.6, y)]);
                p.circle_stroke(at(x, y), 1.6 * k, pen);
            }
        }
        Glyph::Refresh => {
            let arc = (0..=14).map(|i| {
                let a = -0.6 + i as f32 / 14.0 * 5.0;
                at(8.0, 8.0) + egui::Vec2::angled(a) * 5.0 * k
            });
            p.add(Shape::line(arc.collect(), pen));
            line(&[(12.9, 1.9), (12.6, 5.3), (9.3, 4.6)]);
        }
        Glyph::Diff => {
            line(&[(8.0, 2.4), (8.0, 9.4)]);
            line(&[(4.5, 5.9), (11.5, 5.9)]);
            line(&[(4.5, 13.0), (11.5, 13.0)]);
        }
        Glyph::List => {
            for y in [4.0, 8.0, 12.0] {
                p.circle_filled(at(3.2, y), 1.0 * k, color);
                line(&[(6.0, y), (13.6, y)]);
            }
        }
    }
}

/// Значок в строке текста.
pub fn icon(ui: &mut Ui, glyph: Glyph, size: f32, color: Color32) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint(ui.painter(), rect, glyph, color);
    }
    r
}

/// Кнопка-значок: фон появляется только под мышью, включённая подсвечена.
pub fn icon_button(ui: &mut Ui, glyph: Glyph, tip: &str, on: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(28.0, 26.0), Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), tip));
    if ui.is_rect_visible(rect) {
        let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
        let fill = if on { theme::accent_soft() } else { theme::BG3.gamma_multiply(hover) };
        ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_S), fill);
        let color = if on { theme::ACCENT } else { crate::widgets::mix(theme::TEXT2, theme::TEXT, hover) };
        paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(15.0, 15.0)), glyph, color);
    }
    r
}

/// Тихая кнопка: текст без рамки, со значком или без.
pub fn quiet(ui: &mut Ui, glyph: Option<Glyph>, text: &str, tip: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.0), theme::TEXT2);
    let lead = if glyph.is_some() { 18.0 } else { 0.0 };
    let (rect, r) = ui.allocate_exact_size(vec2(galley.size().x + lead + 14.0, 24.0), Sense::click());
    let r = r.on_hover_cursor(CursorIcon::PointingHand);
    let r = if tip.is_empty() { r } else { r.on_hover_text(tip) };
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), text));
    if ui.is_rect_visible(rect) {
        let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() || r.has_focus(), Dur::Fast);
        ui.painter().rect_filled(rect, CornerRadius::same(6), theme::BG3.gamma_multiply(hover));
        let color = crate::widgets::mix(theme::TEXT2, theme::TEXT, hover);
        if let Some(g) = glyph {
            let c = pos2(rect.left() + 14.0, rect.center().y);
            paint(ui.painter(), Rect::from_center_size(c, vec2(13.0, 13.0)), g, color);
        }
        let pos = pos2(rect.left() + 7.0 + lead, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley_with_override_text_color(pos, galley, color);
    }
    r
}

// ------------------------------------------------------------ миниатюры

pub enum Thumb {
    Ready(TextureHandle),
    Loading,
    Failed,
}

/// Миниатюры картинок. Сами файлы читает фоновая задача: вид только записывает, что нужно.
#[derive(Default)]
pub struct Thumbs {
    ready: HashMap<(PathBuf, u32), (Option<TextureHandle>, u64)>,
    loading: Vec<(PathBuf, u32)>,
    /// Заявки, которые ещё никто не взял.
    wanted: Vec<(PathBuf, u32)>,
    clock: u64,
}

impl Thumbs {
    pub fn get(&mut self, path: &Path, side: u32) -> Thumb {
        self.clock += 1;
        let key = (path.to_path_buf(), side);
        if let Some((tex, used)) = self.ready.get_mut(&key) {
            *used = self.clock;
            return tex.clone().map_or(Thumb::Failed, Thumb::Ready);
        }
        if !self.loading.contains(&key) {
            self.loading.push(key.clone());
            self.wanted.push(key);
        }
        Thumb::Loading
    }

    pub fn take_wanted(&mut self) -> Vec<(PathBuf, u32)> {
        std::mem::take(&mut self.wanted)
    }

    pub fn put(&mut self, path: PathBuf, side: u32, tex: Option<TextureHandle>) {
        self.loading.retain(|k| (&k.0, k.1) != (&path, side));
        if self.ready.len() >= 120 {
            let mut used: Vec<u64> = self.ready.values().map(|(_, u)| *u).collect();
            used.sort_unstable();
            let limit = used[used.len() / 2];
            self.ready.retain(|_, (_, u)| *u > limit);
        }
        self.ready.insert((path, side), (tex, self.clock));
    }

    /// Файл изменился: в следующий раз прочитать заново.
    pub fn forget(&mut self, path: &Path) {
        self.ready.retain(|k, _| k.0 != path);
    }
}

// ------------------------------------------------------------ блоки

/// Содержимое, которое раскрывается вниз. Закрытое не рисуется вовсе.
pub fn reveal(ui: &mut Ui, id: Id, open: bool, add: impl FnOnce(&mut Ui)) {
    let t = motion::toggle(ui.ctx(), id, open, Dur::Slow);
    if t <= 0.0 {
        return;
    }
    let key = id.with("height");
    let known: f32 = ui.ctx().data(|d| d.get_temp(key).unwrap_or(0.0));
    let (top, width) = (ui.cursor().min, ui.available_width());
    let mut child = child_at(ui, id, top, width);
    if t < 1.0 {
        let seen = Rect::from_min_size(top - vec2(4.0, 0.0), vec2(width + 8.0, known * t));
        child.shrink_clip_rect(seen);
        child.multiply_opacity(t);
    }
    add(&mut child);
    let full = child.min_rect().height();
    if full != known {
        ui.ctx().data_mut(|d| d.insert_temp(key, full));
    }
    ui.advance_cursor_after_rect(Rect::from_min_size(top, vec2(width, full * t)));
}

/// Дочерняя область заданной ширины без ограничения по высоте.
pub fn child_at(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, top: Pos2, width: f32) -> Ui {
    let rect = Rect::from_min_size(top, vec2(width, TALL));
    ui.new_child(
        UiBuilder::new()
            .id_salt(salt)
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    )
}

/// Полоса с пояснением над лентой: план, задачи, предложение ветки.
pub fn banner<R>(ui: &mut Ui, tint: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(crate::widgets::mix(theme::BG1, tint, 0.05))
        .stroke(Stroke::new(1.0, crate::widgets::mix(theme::LINE, tint, 0.35)))
        .corner_radius(CornerRadius::same(theme::RADIUS_S + 2))
        .inner_margin(Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Строка с содержимым справа и слева. Правая часть ставится первой: левой достаётся остаток
/// ширины, и длинный текст в ней сокращается, а не выталкивает кнопки.
pub fn split_row(ui: &mut Ui, height: f32, right: impl FnOnce(&mut Ui), left: impl FnOnce(&mut Ui)) -> Response {
    let size = vec2(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        ui.set_min_height(height);
        right(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), left);
    })
    .response
}

/// Тонкая шкала доли.
pub fn bar(ui: &mut Ui, width: f32, fraction: f32, color: Color32) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
    let track = Rect::from_center_size(rect.center(), vec2(width, 4.0));
    ui.painter().rect_filled(track, CornerRadius::same(2), theme::LINE2);
    let mut fill = track;
    fill.set_width(width * fraction.clamp(0.0, 1.0));
    ui.painter().rect_filled(fill, CornerRadius::same(2), color);
    r
}

/// Крутящаяся дуга «инструмент работает»; при уменьшенном движении — кольцо.
pub fn spinner(ui: &mut Ui, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = size * 0.38;
    ui.painter().circle_stroke(rect.center(), radius, Stroke::new(1.5, color.gamma_multiply(0.25)));
    let from = motion::ambient(ui.ctx()).unwrap_or(0.0) * 5.0;
    let arc = (0..=12)
        .map(|i| rect.center() + egui::Vec2::angled(from + i as f32 / 12.0 * 1.9) * radius)
        .collect();
    ui.painter().add(Shape::line(arc, Stroke::new(1.6, color)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn sources() -> Vec<(String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/views/code");
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
            .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read_to_string(e.path()).unwrap()))
            .collect()
    }

    /// Файлы берутся из папки: новый модуль вкладки проверяется сам.
    #[test]
    fn every_symbol_of_the_tab_has_a_glyph() {
        let files = sources();
        assert!(files.len() >= 10, "исходники вкладки не найдены");
        let symbols: BTreeSet<char> = files
            .iter()
            .flat_map(|(_, s)| s.lines())
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::chars)
            .filter(|&c| !c.is_ascii() && !('\u{0400}'..='\u{04FF}').contains(&c))
            .collect();
        let ctx = Context::default();
        crate::theme::apply(&ctx);
        for _ in 0..2 {
            ctx.run_ui(Default::default(), |ui| {
                bold_ready(ui.ctx());
            })
            .textures_delta
            .clear();
        }
        assert!(bold_ready(&ctx));
        for font in [FontId::proportional(13.5), bold(&ctx, 14.0)] {
            let missing: Vec<char> =
                ctx.fonts_mut(|f| symbols.iter().copied().filter(|&c| !f.has_glyph(&font, c)).collect());
            assert!(missing.is_empty(), "нет в {font:?}: {missing:?}");
        }
    }

    /// Строка из `tr(…)` или шаблон `trs(format!(…))` без перевода остаётся русской в
    /// английском интерфейсе — и этого никто не заметит, пока не переключит язык.
    #[test]
    fn every_string_of_the_tab_is_in_the_catalog() {
        let catalog = include_str!("../../../../bflink-i18n/src/catalog.json");
        let mut missing = BTreeSet::new();
        for (file, text) in sources() {
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            for start in ["tr(\"", "tr(\n", "trs(format!(\"", "trs(format!(\n"] {
                for (at, _) in code.match_indices(start) {
                    let rest = code[at + start.len() - 1..].trim_start();
                    let Some(literal) = rest.strip_prefix('"').and_then(literal) else { continue };
                    // в обычной строке `{` ничего не значит, шаблоны разбирает только `trs`
                    let plain = if start.starts_with("trs") { without_names(&literal) } else { literal.clone() };
                    if literal.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}'))
                        && !catalog.contains(&format!("\"ru\": {}", quoted(&plain)))
                    {
                        missing.insert(format!("{file}: {plain}"));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "нет перевода:\n{}", missing.into_iter().collect::<Vec<_>>().join("\n"));
    }

    fn literal(s: &str) -> Option<String> {
        let mut out = String::new();
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '"' => return Some(out),
                '\\' => match it.next()? {
                    'n' => out.push('\n'),
                    '\n' => while it.next_if(|c| c.is_whitespace()).is_some() {},
                    c => out.push(c),
                },
                c => out.push(c),
            }
        }
        None
    }

    /// `{name:.1}` в шаблоне каталога записан как `{}`.
    fn without_names(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(at) = rest.find('{') {
            out.push_str(&rest[..at]);
            if rest[at..].starts_with("{{") {
                out.push('{');
                rest = &rest[at + 2..];
                continue;
            }
            let end = rest[at..].find('}').map_or(rest.len(), |e| at + e + 1);
            out.push_str("{}");
            rest = &rest[end..];
        }
        out.push_str(rest);
        out.replace("}}", "}")
    }

    fn quoted(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
    }

    #[test]
    fn a_block_opens_smoothly_and_closes_completely() {
        let _g = crate::motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::motion::set_level(crate::motion::Level::Full);
        let (ctx, id) = (Context::default(), Id::unique("блок"));
        let mut heights = Vec::new();
        for n in 0..90 {
            let input = egui::RawInput { time: Some(n as f64 / 60.0), ..Default::default() };
            ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let from = ui.cursor().top();
                reveal(ui, id, (10..50).contains(&n), |ui| {
                    ui.allocate_space(vec2(10.0, 100.0));
                });
                heights.push(ui.cursor().top() - from);
            })
            .textures_delta
            .clear();
        }
        assert_eq!(heights[5], 0.0);
        assert!(heights[10..50].windows(2).all(|w| w[0] <= w[1]), "{heights:?}");
        assert!(heights[12] > 1.0 && heights[12] < 99.0, "{heights:?}");
        assert_eq!(heights[49], 100.0);
        assert!(heights[52] > 1.0 && heights[52] < 100.0, "{heights:?}");
        assert_eq!(heights[89], 0.0);
    }
}
