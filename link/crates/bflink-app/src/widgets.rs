//! Общие элементы: карточка, «пилюля» статуса, полоса загрузки, главная кнопка.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Ui};

use crate::theme;

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::BG1)
        .stroke(Stroke::new(1.0, theme::LINE))
        .corner_radius(CornerRadius::same(theme::RADIUS))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn title(ui: &mut Ui, text: &str, hint: &str) {
    ui.heading(text);
    if !hint.is_empty() {
        ui.label(RichText::new(hint).color(theme::TEXT2));
    }
    ui.add_space(4.0);
}

pub fn section(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).strong().color(theme::TEXT));
}

pub fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).color(theme::TEXT3));
}

pub fn pill(ui: &mut Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(format!("● {text}")).color(color).small());
        });
}

/// Ячейка заданной ширины с содержимым по левому краю (`add_sized` центрирует).
pub fn cell(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 18.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            add(ui);
        },
    );
}

pub fn meter(ui: &mut Ui, label: &str, used: f64, total: f64, text: String) {
    ui.horizontal(|ui| {
        cell(ui, 110.0, |ui| {
            ui.add(egui::Label::new(RichText::new(label).color(theme::TEXT2)).truncate());
        });
        let fraction = if total > 0.0 {
            (used / total).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        ui.add(
            egui::ProgressBar::new(fraction)
                .desired_width(150.0)
                .desired_height(8.0)
                .fill(theme::ACCENT),
        );
        ui.label(RichText::new(text).monospace().color(theme::TEXT2));
    });
}

pub fn primary(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).strong().color(theme::ON_ACCENT)).fill(theme::ACCENT),
    )
}

pub fn code(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::BG_INPUT)
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
        });
}

pub fn gb(bytes: u64) -> String {
    bflink_i18n::trs(format!("{:.1} ГБ", bytes as f64 / (1u64 << 30) as f64))
}

/// Какое окно справки открыто: `(заголовок, текст)`. Одно на всё приложение.
fn help_id() -> egui::Id {
    egui::Id::unique("bflink-help-window")
}

/// Открывает окно справки (то же, что нажатие «?»).
pub fn open_help(ctx: &egui::Context, title: &str, text: &str) {
    ctx.data_mut(|d| d.insert_temp(help_id(), (title.to_string(), text.to_string())));
}

/// Кнопка «?» рядом с параметром: по нажатию — окно с подробным объяснением.
pub fn help(ui: &mut Ui, title: &str, text: &str) -> egui::Response {
    let button = egui::Button::new(RichText::new("?").small().strong().color(theme::TEXT2))
        .fill(theme::BG3)
        .stroke(Stroke::new(1.0, theme::LINE2))
        .corner_radius(CornerRadius::same(255))
        .min_size(egui::vec2(18.0, 18.0));
    let response = ui
        .add(button)
        .on_hover_text(bflink_i18n::tr("Что это? Нажмите для объяснения"));
    if response.clicked() {
        open_help(ui.ctx(), title, text);
    }
    response
}

/// Рисует открытое окно справки. Вызывается раз за кадр из `App::ui`.
pub fn help_window(ctx: &egui::Context) {
    let Some((title, text)) = ctx.data(|d| d.get_temp::<(String, String)>(help_id())) else {
        return;
    };
    let mut open = true;
    let mut close = false;
    egui::Window::new(RichText::new(&title).strong())
        .id(egui::Id::unique("bflink-help-popup"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(440.0)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .frame(
            egui::Frame::window(&ctx.global_style())
                .fill(theme::BG2)
                .stroke(Stroke::new(1.0, theme::LINE2))
                .inner_margin(Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.add(egui::Label::new(RichText::new(&text).size(14.5).color(theme::TEXT)).wrap());
            ui.add_space(8.0);
            if ui.button(bflink_i18n::tr("Понятно")).clicked() {
                close = true;
            }
        });
    if !open || close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        ctx.data_mut(|d| d.remove::<(String, String)>(help_id()));
    }
}

/// Закрывает окно справки.
pub fn close_help(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<(String, String)>(help_id()));
}

// ------------------------------------------------------------ глубина и движение
//
// Фон почти чёрный, поэтому обычная чёрная тень на нём не видна. «Псевдотень» здесь —
// три слоя: тёмная мягкая тень снизу (отрыв от фона), цветное свечение в тон карточки
// и светлая линия по верхней кромке (свет сверху). Карточка при наведении «приподнимается»:
// тень растёт и уходит ниже, кромка ярчает.

/// Смешение двух цветов (`t = 0` — `a`, `t = 1` — `b`).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()), ch(a.a(), b.a()))
}

/// Плавное начало и конец движения.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Мягкая тень: `lift` 0 — лежит, 1 — приподнята.
pub fn soft_shadow(tint: Color32, lift: f32) -> egui::Shadow {
    let lift = lift.clamp(0.0, 1.0);
    egui::Shadow {
        offset: [0, (4.0 + 6.0 * lift) as i8],
        blur: (14.0 + 14.0 * lift) as u8,
        spread: 0,
        color: mix(Color32::from_black_alpha(150), tint.gamma_multiply(0.22), 0.35 + 0.25 * lift),
    }
}

/// Доля «появления» элемента `id`: 0 → 1 за `secs` с момента, когда его впервые нарисовали.
/// Пока не дошла до 1, кадры перерисовываются сами.
pub fn appear(ctx: &egui::Context, id: egui::Id, secs: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let key = id.with("appear-t0");
    let t0 = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(key, || now));
    let t = ((now - t0) as f32 / secs.max(0.01)).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    ease_out(t)
}

/// Карточка с глубиной: тень, свечение в тон `tint`, светлая верхняя кромка, плавное
/// появление (снизу вверх) и подъём при наведении.
pub fn elevated<R>(ui: &mut Ui, id: egui::Id, tint: Color32, fill: Color32, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let ctx = ui.ctx().clone();
    let shown = appear(&ctx, id, 0.28);
    let hover_key = id.with("hover");
    let was_hovered = ctx.data(|d| d.get_temp::<bool>(hover_key).unwrap_or(false));
    let lift = ctx.animate_bool_with_time(id.with("lift"), was_hovered, 0.16);
    if shown < 1.0 {
        ui.add_space((1.0 - shown) * 10.0);
    }
    let resp = ui.scope(|ui| {
        ui.multiply_opacity(shown);
        egui::Frame::new()
            .fill(mix(fill, theme::BG3, 0.25 * lift))
            .stroke(Stroke::new(1.0, mix(tint.gamma_multiply(0.30), tint.gamma_multiply(0.75), lift)))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::symmetric(14, 10))
            .shadow(soft_shadow(tint, lift))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui)
            })
    });
    let inner = resp.inner;
    let rect = inner.response.rect;
    // верхняя кромка: тонкий светлый блик (свет падает сверху)
    let top = egui::Rect::from_min_max(
        rect.left_top() + egui::vec2(theme::RADIUS as f32, 1.0),
        egui::pos2(rect.right() - theme::RADIUS as f32, rect.top() + 2.0),
    );
    ui.painter().rect_filled(
        top,
        CornerRadius::same(1),
        Color32::from_white_alpha((14.0 + 22.0 * lift) as u8).gamma_multiply(shown),
    );
    let hovered = ui.rect_contains_pointer(rect);
    if hovered != was_hovered {
        ctx.data_mut(|d| d.insert_temp(hover_key, hovered));
        ctx.request_repaint();
    }
    inner
}

/// Три точки «печатает…», бегущие волной.
pub fn typing_dots(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(30.0, 12.0), egui::Sense::hover());
    let t = ui.input(|i| i.time) as f32;
    for k in 0..3 {
        let phase = t * 6.0 - k as f32 * 0.7;
        let s = (phase.sin() * 0.5 + 0.5).powf(1.5);
        let c = egui::pos2(rect.left() + 5.0 + k as f32 * 10.0, rect.center().y - 2.5 * s);
        ui.painter().circle_filled(c, 2.4 + 0.8 * s, color.gamma_multiply(0.35 + 0.65 * s));
    }
    ui.ctx().request_repaint();
}

/// Пульсирующая точка состояния (агент работает).
pub fn pulse_dot(ui: &mut Ui, color: Color32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    let c = rect.center();
    if active {
        let t = (ui.input(|i| i.time) as f32 * 1.6).fract();
        ui.painter().circle_filled(c, 3.5 + 5.0 * t, color.gamma_multiply(0.45 * (1.0 - t)));
        ui.ctx().request_repaint();
    }
    ui.painter().circle_filled(c, 3.5, color);
}

/// «Пилюля» с пульсирующей точкой.
pub fn live_pill(ui: &mut Ui, color: Color32, text: &str, active: bool) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                pulse_dot(ui, color, active);
                ui.label(RichText::new(text).color(color).small());
            });
        });
}

/// Сегментированный переключатель: подложка-«дорожка» и выделение, которое плавно
/// переезжает к выбранному пункту. Пункты переносятся на новые строки, если не влезают;
/// на перенесённой строке выделение появляется без переезда.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, id_salt: &str, current: &mut T, items: &[(T, &str)]) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let mut changed = false;
    let mut rects: Vec<egui::Rect> = Vec::with_capacity(items.len());
    let frame = egui::Frame::new()
        .fill(theme::BG_INPUT)
        .stroke(Stroke::new(1.0, theme::LINE))
        .corner_radius(CornerRadius::same(theme::RADIUS_S + 2))
        .inner_margin(Margin::same(3));
    let track = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
            // выделение рисуется под текстом: место в списке фигур занимаем заранее
            let slot = ui.painter().add(egui::Shape::Noop);
            for (value, label) in items {
                let selected = *current == *value;
                let color = if selected { theme::TEXT } else { theme::TEXT2 };
                let galley = ui.painter().layout_no_wrap(
                    (*label).to_string(),
                    egui::FontId::proportional(12.5),
                    color,
                );
                let size = galley.size() + egui::vec2(18.0, 10.0);
                let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
                let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
                if r.hovered() && !selected {
                    ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_S), theme::BG2);
                }
                ui.painter().galley(rect.center() - galley.size() * 0.5, galley, color);
                if r.clicked() && !selected {
                    *current = *value;
                    changed = true;
                }
                rects.push(r.rect);
            }
            slot
        })
        .inner
    });
    let slot = track.inner;
    if let Some(sel) = items.iter().position(|(v, _)| *v == *current) {
        let target = rects[sel];
        let ctx = ui.ctx();
        let row_key = id.with("row");
        let prev_row: f32 = ctx.data(|d| d.get_temp(row_key).unwrap_or(target.top()));
        let same_row = (prev_row - target.top()).abs() < 1.0;
        ctx.data_mut(|d| d.insert_temp(row_key, target.top()));
        let t = if same_row { 0.18 } else { 0.0 };
        let x0 = ctx.animate_value_with_time(id.with("x0"), target.left(), t);
        let x1 = ctx.animate_value_with_time(id.with("x1"), target.right(), t);
        let pill = egui::Rect::from_min_max(egui::pos2(x0, target.top()), egui::pos2(x1, target.bottom()));
        let shape = egui::epaint::RectShape::new(
            pill,
            CornerRadius::same(theme::RADIUS_S),
            theme::BG3,
            Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
        let glow = soft_shadow(theme::ACCENT, 0.0).as_shape(pill, CornerRadius::same(theme::RADIUS_S));
        ui.painter().set(
            slot,
            egui::Shape::Vec(vec![egui::Shape::Rect(glow), egui::Shape::Rect(shape)]),
        );
    }
    changed
}

/// Кнопка-«чип»: маленькая, со скруглением и подсветкой выбранного.
pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> egui::Response {
    let (fill, stroke, color) = if selected {
        (theme::accent_soft(), theme::ACCENT.gamma_multiply(0.7), theme::TEXT)
    } else {
        (theme::BG2, theme::LINE2, theme::TEXT2)
    };
    ui.add(
        egui::Button::new(RichText::new(text).size(12.0).color(color))
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke))
            .corner_radius(CornerRadius::same(255))
            .min_size(egui::vec2(0.0, 22.0)),
    )
}

/// Главная кнопка со свечением (подсветка усиливается при наведении).
pub fn glow_button(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    // свечение под кнопкой: место в списке фигур занимаем до самой кнопки
    let slot = ui.painter().add(egui::Shape::Noop);
    let r = primary(ui, enabled, text);
    if enabled {
        let lift = ui.ctx().animate_bool_with_time(r.id.with("glow"), r.hovered(), 0.15);
        let glow = egui::Shadow {
            offset: [0, 2],
            blur: (10.0 + 10.0 * lift) as u8,
            spread: (lift * 2.0) as u8,
            color: theme::ACCENT.gamma_multiply(0.25 + 0.25 * lift),
        };
        ui.painter()
            .set(slot, glow.as_shape(r.rect, CornerRadius::same(theme::RADIUS_S)));
    }
    r
}
