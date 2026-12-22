//! Общие элементы: карточка, «пилюля» статуса, показание, кнопки, переключатели, сообщения.

use std::sync::Arc;

use eframe::egui::{
    self, emath::TSTransform, pos2, vec2, Align2, Color32, CornerRadius, Galley, Id, Margin, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, Ui,
};

use crate::icons::Icon;
use crate::motion::{self, Dur};
use crate::theme;

// ------------------------------------------------------------ карточки и заголовки

/// Какая вкладка рисуется и сколько карточек на ней уже показано в этом кадре.
fn page_key() -> Id {
    Id::unique("bflink-page")
}

/// Начало вкладки: карточки считаются заново, поэтому волна появления идёт сверху вниз.
/// Появление привязано к вкладке и номеру карточки — при повторном визите его нет.
pub fn begin_page(ctx: &egui::Context, name: &str) {
    ctx.data_mut(|d| d.insert_temp(page_key(), (page_key().with(name), 0usize)));
}

fn next_card(ctx: &egui::Context) -> (Id, usize) {
    ctx.data_mut(|d| {
        let (page, n) = d.get_temp_mut_or_insert_with(page_key(), || (page_key(), 0usize));
        *n += 1;
        (page.with(*n), *n - 1)
    })
}

/// Содержимое, которое один раз проявляется с лёгким подъёмом. Место в вёрстке занято сразу
/// и целиком, соседи не сдвигаются.
fn arriving<R>(ui: &mut Ui, shown: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let rise = motion::offset(10.0) * (1.0 - shown);
    ui.with_visual_transform(TSTransform::from_translation(vec2(0.0, rise)), |ui| {
        ui.multiply_opacity(shown);
        add(ui)
    })
    .inner
}

/// Свет сверху: тонкая светлая линия по верхней кромке. На почти чёрном фоне она отделяет
/// карточку лучше любой тени.
fn top_light(ui: &Ui, rect: Rect, alpha: f32) {
    let r = theme::RADIUS as f32;
    ui.painter().hline(
        rect.left() + r..=rect.right() - r,
        rect.top() + 0.5,
        Stroke::new(1.0, Color32::from_white_alpha(alpha as u8)),
    );
}

/// Обычная карточка вкладки. Вид общий с `elevated`, но без подъёма под мышью: на саму
/// карточку не нажимают.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (id, index) = next_card(ui.ctx());
    let shown = motion::stagger(ui.ctx(), id, index, Dur::Emph);
    arriving(ui, shown, |ui| {
        let r = egui::Frame::new()
            .fill(theme::BG1)
            .stroke(Stroke::new(1.0, theme::LINE))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // внутри карточки теснее, чем между ними: так видно, что к чему относится
                ui.spacing_mut().item_spacing.y = theme::SPACE_S;
                add(ui)
            });
        top_light(ui, r.response.rect, 16.0);
        r.inner
    })
}

/// Заголовок вкладки.
pub fn title(ui: &mut Ui, text: &str, hint: &str) {
    header(ui, text, hint, |_| {});
}

/// Заголовок вкладки с действиями у правого края (рисуются справа налево).
pub fn header<R>(ui: &mut Ui, text: &str, hint: &str, actions: impl FnOnce(&mut Ui) -> R) -> R {
    let r = ui
        .horizontal(|ui| {
            // высота ряда одна и та же с кнопками и без них
            ui.set_min_height(32.0);
            ui.label(theme::bold(text, theme::T_TITLE));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), actions)
                .inner
        })
        .inner;
    if !hint.is_empty() {
        ui.add_space(-theme::SPACE_XS);
        ui.label(RichText::new(hint).color(theme::TEXT2));
    }
    ui.add_space(theme::SPACE_S);
    r
}

pub fn section(ui: &mut Ui, text: &str) {
    if ui.layout().is_horizontal() {
        // рядом встанут кнопка или пилюля: ряд сразу их высоты, и всё ложится на одну линию
        ui.set_min_height(30.0);
    }
    ui.label(theme::bold(text, theme::T_LEAD));
}

pub fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).size(theme::T_NOTE).color(theme::TEXT3));
}

/// Точка состояния.
pub fn dot(ui: &mut Ui, color: Color32) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.0, color);
    r
}

/// Короткое состояние словами. Точка всегда слева, даже в ряду справа налево.
pub fn pill(ui: &mut Ui, color: Color32, text: &str) {
    badge(ui, color, text, false);
}

/// Тело «пилюли»; `beat` — точка пульсирует, пока идёт работа.
fn badge(ui: &mut Ui, color: Color32, text: &str, beat: bool) {
    let ink = mix(color, theme::TEXT, 0.25);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), egui::FontId::proportional(11.5), ink);
    let size = vec2(galley.size().x + 29.0, 22.0);
    let (rect, r) = ui.allocate_exact_size(size, Sense::hover());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(11), color.gamma_multiply(0.12));
    pulse(ui, egui::pos2(rect.left() + 13.0, rect.center().y), 3.0, color, beat);
    ui.painter()
        .galley(egui::pos2(rect.left() + 21.0, rect.center().y - galley.size().y * 0.5), galley, ink);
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

/// Пустое место с объяснением, что здесь будет и как это получить. `true` — нажали кнопку.
pub fn empty(ui: &mut Ui, icon: Icon, heading: &str, text: &str, button: Option<&str>) -> bool {
    let mut clicked = false;
    ui.vertical_centered(|ui| {
        ui.add_space(theme::SPACE_XL);
        let (rect, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
        ui.painter().rect(
            rect,
            CornerRadius::same(theme::RADIUS),
            theme::BG2,
            Stroke::new(1.0, theme::LINE2),
            StrokeKind::Inside,
        );
        icon.paint(ui.painter(), rect.shrink(14.0), theme::TEXT2);
        ui.add_space(theme::SPACE_XS);
        ui.label(theme::bold(heading, theme::T_LEAD));
        ui.scope(|ui| {
            ui.set_max_width(460.0);
            muted(ui, text);
        });
        if let Some(b) = button {
            ui.add_space(theme::SPACE_XS);
            clicked = primary(ui, true, b).clicked();
        }
        ui.add_space(theme::SPACE_XL);
    });
    clicked
}

// ------------------------------------------------------------ показания

/// Одна строка текста, обрезанная по ширине многоточием.
fn one_line(ui: &Ui, text: impl Into<String>, font: egui::FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

/// Цвет шкалы. Полная видеопамять при запущенной модели — норма, поэтому красного здесь нет:
/// жёлтый только предупреждает, что места не осталось.
fn level_color(fraction: f32) -> Color32 {
    if fraction >= 0.95 {
        theme::WARN
    } else {
        theme::SIGNAL
    }
}

fn bar(ui: &Ui, rect: Rect, fraction: f32) {
    let r = CornerRadius::same((rect.height() * 0.5) as u8);
    ui.painter().rect_filled(rect, r, theme::BG3);
    if fraction > 0.0 {
        // короче своей высоты полоса превращается в пятно
        let w = (rect.width() * fraction).max(rect.height());
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, vec2(w, rect.height())),
            r,
            level_color(fraction),
        );
    }
}

/// Шкала одной строкой: подпись, полоса, значение. Полоса плавно доезжает до нового значения.
#[allow(dead_code)] // «Обзор» перешёл на `stats`; строка со шкалой остаётся для других вкладок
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
        let (rect, r) = ui.allocate_exact_size(vec2(150.0, 6.0), Sense::hover());
        bar(ui, rect, motion::reading(ui.ctx(), r.id, fraction));
        ui.label(RichText::new(text).monospace().color(theme::TEXT2));
    });
}

/// Показание прибора: крупное число, шкала и след последних опросов.
#[derive(Default)]
pub struct Stat<'a> {
    pub label: &'a str,
    /// Короткая приписка справа от подписи (температура, загрузка).
    pub aside: String,
    /// `None` — данных ещё нет.
    pub value: Option<f32>,
    pub digits: usize,
    pub unit: String,
    /// Заполнение шкалы 0..1; без него шкалы нет.
    pub fraction: Option<f32>,
    pub note: String,
    /// Прошлые значения `fraction`, старые слева.
    pub trace: &'a [f32],
}

pub const STAT_HEIGHT: f32 = 98.0;

fn stat(ui: &Ui, id: Id, rect: Rect, s: &Stat) {
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(theme::RADIUS_S),
        theme::BG_INPUT,
        Stroke::new(1.0, theme::LINE),
        StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(theme::SPACE_M, 10.0));
    let caption = egui::FontId::proportional(theme::T_CAPTION);
    let aside = one_line(ui, s.aside.clone(), caption.clone(), theme::TEXT2, inner.width() * 0.6);
    let label = one_line(
        ui,
        s.label,
        egui::FontId::proportional(12.0),
        theme::TEXT2,
        inner.width() - aside.size().x - theme::SPACE_S,
    );
    p.galley(pos2(inner.right() - aside.size().x, inner.top() + 1.0), aside, theme::TEXT2);
    p.galley(inner.min, label, theme::TEXT2);

    let value = match s.value {
        Some(v) => format!("{:.*}", s.digits, motion::reading(ui.ctx(), id.with("value"), v)),
        None => "—".into(),
    };
    let base = inner.top() + 45.0;
    let number = p.text(
        pos2(inner.left(), base),
        Align2::LEFT_BOTTOM,
        value,
        theme::semibold(theme::T_VALUE),
        if s.value.is_some() { theme::TEXT } else { theme::TEXT3 },
    );
    if s.value.is_some() {
        p.text(
            pos2(number.right() + 5.0, base - 3.5),
            Align2::LEFT_BOTTOM,
            &s.unit,
            egui::FontId::proportional(12.0),
            theme::TEXT3,
        );
    }
    if s.trace.len() > 1 {
        let area = Rect::from_min_max(
            pos2(inner.left() + inner.width() * 0.56, inner.top() + 21.0),
            pos2(inner.right(), base - 3.0),
        );
        sparkline(ui, area, s.trace);
    }
    if let Some(f) = s.fraction {
        let f = motion::reading(ui.ctx(), id.with("bar"), f.clamp(0.0, 1.0));
        let track = Rect::from_min_size(pos2(inner.left(), base + 5.0), vec2(inner.width(), 4.0));
        bar(ui, track, f);
    }
    let note = one_line(ui, s.note.clone(), caption, theme::TEXT3, inner.width());
    p.galley(pos2(inner.left(), inner.bottom() - note.size().y + 1.0), note, theme::TEXT3);
}

/// Блок, который раскрывается и сворачивается по высоте: соседи съезжают, а не прыгают.
pub fn reveal(ui: &mut Ui, id: Id, open: bool, add: impl FnOnce(&mut Ui)) {
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    state.set_open(open);
    state.show_body_unindented(ui, add);
}

/// Сколько опросов помещается на следе. Точки не растягиваются на всю ширину, пока их мало:
/// иначе после запуска три опроса выглядели бы как долгая история.
pub const TRACE_LEN: usize = 60;

/// След показания: шкала всегда 0..1, поэтому ровная линия и правда означает ровную нагрузку.
fn sparkline(ui: &Ui, rect: Rect, trace: &[f32]) {
    let trace = &trace[trace.len().saturating_sub(TRACE_LEN)..];
    let step = rect.width() / (TRACE_LEN - 1) as f32;
    let points: Vec<_> = trace
        .iter()
        .rev()
        .enumerate()
        .map(|(back, v)| {
            pos2(
                rect.right() - back as f32 * step,
                egui::lerp(rect.bottom()..=rect.top(), v.clamp(0.0, 1.0)),
            )
        })
        .collect();
    let color = theme::SIGNAL.gamma_multiply(0.55);
    ui.painter()
        .hline(rect.x_range(), rect.bottom() + 0.5, Stroke::new(1.0, theme::LINE));
    let last = points[0];
    ui.painter().line(points, Stroke::new(1.2, color));
    ui.painter().circle_filled(last, 1.8, theme::SIGNAL);
}

/// Ряд показаний: столько в строке, сколько помещается, все одной ширины.
pub fn stats(ui: &mut Ui, id: Id, items: &[Stat]) {
    let (min, gap) = (196.0, theme::SPACE_S);
    let fit = ((ui.available_width() + gap) / (min + gap)).floor().max(1.0) as usize;
    // пять показаний в четыре колонки оставили бы одинокую плитку: лучше 3 + 2
    let mut cols = fit.min(items.len()).max(1);
    if items.len() % cols == 1 && cols > 2 {
        cols -= 1;
    }
    let width = (ui.available_width() - gap * (cols - 1) as f32) / cols as f32;
    for (row, chunk) in items.chunks(cols).enumerate() {
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), STAT_HEIGHT), Sense::hover());
        for (i, s) in chunk.iter().enumerate() {
            let min = line.min + vec2((width + gap) * i as f32, 0.0);
            stat(ui, id.with((row, i)), Rect::from_min_size(min, vec2(width, STAT_HEIGHT)), s);
        }
    }
}

/// Заготовки строк, пока данные едут впервые. В отличие от крутящегося кружка показывают,
/// сколько места займёт ответ, и ничего не сдвигают, когда он приходит.
pub fn skeleton(ui: &mut Ui, rows: usize) {
    let t = motion::ambient(ui.ctx());
    for k in 0..rows {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
        let w = rect.width() * [0.62, 0.44, 0.53][k % 3];
        let a = t.map_or(0.7, |t| 0.65 + 0.25 * (t * 2.6 - k as f32 * 0.6).sin());
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, vec2(w, rect.height())),
            CornerRadius::same(theme::RADIUS_XS),
            theme::BG3.gamma_multiply(a),
        );
    }
}

/// Идёт работа без известного конца. Не чаще 30 кадров в секунду, в отличие от `ui.spinner()`.
pub fn working(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    let r = 6.0;
    ui.painter().circle_stroke(rect.center(), r, Stroke::new(1.6, theme::LINE2));
    let from = motion::ambient(ui.ctx()).map_or(-1.6, |t| t * 5.0);
    let points = (0..=12)
        .map(|i| rect.center() + egui::Vec2::angled(from + i as f32 * 0.14) * r)
        .collect();
    ui.painter().line(points, Stroke::new(1.6, theme::SIGNAL));
}

// ------------------------------------------------------------ кнопки и переключатели

/// Главное действие: одно на карточку.
pub fn primary(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    // Заливку рисуем сами, чтобы наведение и нажатие шли плавно; место под ней — до кнопки.
    let slot = ui.painter().add(Shape::Noop);
    let color = if enabled { theme::ON_ACCENT } else { theme::TEXT2 };
    let r = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).font(theme::semibold(theme::T_BODY)).color(color))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            // без рамки кнопка вышла бы ниже соседних
            .min_size(vec2(0.0, 30.0)),
    );
    let ctx = ui.ctx();
    let hover = motion::toggle(ctx, r.id.with("hover"), enabled && r.hovered(), Dur::Fast);
    let press = motion::toggle(ctx, r.id.with("press"), r.is_pointer_button_down_on(), Dur::Fast);
    let (fill, line) = if enabled {
        let lit = mix(theme::ACCENT, Color32::WHITE, 0.16 * hover);
        (mix(lit, Color32::BLACK, 0.18 * press), Color32::from_white_alpha(28))
    } else {
        (theme::BG2, theme::LINE)
    };
    ui.painter().set(
        slot,
        egui::epaint::RectShape::new(
            r.rect,
            CornerRadius::same(theme::RADIUS_S),
            fill,
            Stroke::new(1.0, line),
            StrokeKind::Inside,
        ),
    );
    r
}

/// Второстепенное действие: рамка появляется только под мышью.
pub fn quiet(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(theme::TEXT2)).frame_when_inactive(false),
    )
}

/// Кнопка-значок с подсказкой: значок без слов обязан себя объяснять.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tip));
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered(), Dur::Fast);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(theme::RADIUS_S),
        theme::BG3.gamma_multiply(hover),
    );
    icon.paint(ui.painter(), rect.shrink(5.0), mix(theme::TEXT3, theme::TEXT, hover));
    r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip)
}

/// Переключатель «вкл/выкл» для настроек, которые действуют сразу.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> egui::Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(36.0, 20.0), Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    let value = *on;
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), value, label));
    let ctx = ui.ctx();
    let t = motion::toggle(ctx, r.id.with("on"), value, Dur::Base);
    let hover = motion::toggle(ctx, r.id.with("hover"), r.hovered(), Dur::Fast);
    let round = CornerRadius::same(255);
    ui.painter().rect(
        rect,
        round,
        mix(mix(theme::BG_INPUT, theme::BG3, hover), theme::ACCENT, t),
        Stroke::new(1.0, mix(mix(theme::LINE2, theme::LINE3, hover), theme::ACCENT, t)),
        StrokeKind::Inside,
    );
    let x = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, t);
    ui.painter().circle_filled(
        pos2(x, rect.center().y),
        6.0 + 0.6 * hover,
        mix(theme::TEXT2, theme::ON_ACCENT, t),
    );
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Кольцо вокруг элемента, до которого дошли клавишей Tab. Одно место на всю программу:
/// отдельные элементы о нём не заботятся. После щелчка мышью кольца нет.
pub fn focus_ring(ctx: &egui::Context) {
    let by_keyboard = ctx.memory(|m| {
        m.focused_via()
            .filter(|&d| d != egui::FocusDirection::None)
            .and_then(|_| m.focused())
    });
    let Some(r) = by_keyboard.and_then(|id| ctx.read_response(id)) else {
        return;
    };
    // элемент прокрутили за край — кольцо не висит в пустоте
    if !r.interact_rect.is_positive() {
        return;
    }
    ctx.layer_painter(r.layer_id).rect_stroke(
        r.rect.expand(2.5),
        CornerRadius::same(theme::RADIUS_S + 2),
        Stroke::new(1.5, theme::ACCENT.gamma_multiply(0.9)),
        StrokeKind::Outside,
    );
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
/// Их на вкладке десятки, поэтому в покое знак тихий и заметен только под мышью.
pub fn help(ui: &mut Ui, title: &str, text: &str) -> egui::Response {
    let tip = bflink_i18n::tr("Что это? Нажмите для объяснения");
    let (rect, r) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tip));
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered(), Dur::Fast);
    ui.painter().circle(
        rect.center(),
        8.5,
        theme::BG3.gamma_multiply(hover),
        Stroke::new(1.0, mix(theme::LINE2, theme::ACCENT, 0.7 * hover)),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "?",
        theme::semibold(theme::T_CAPTION),
        mix(theme::TEXT3, theme::TEXT, hover),
    );
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
    if r.clicked() {
        open_help(ui.ctx(), title, text);
    }
    r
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
// три слоя: тёмная мягкая тень снизу (отрыв от фона), слабое свечение в тон карточки
// и светлая линия по верхней кромке (свет сверху). Карточка при наведении «приподнимается»:
// тень растёт и уходит ниже, кромка ярчает.

/// Смешение двух цветов (`t = 0` — `a`, `t = 1` — `b`).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    // каналы Color32 уже умножены на прозрачность: ещё одно умножение гасило рамки и свечение
    Color32::from_rgba_premultiplied(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()), ch(a.a(), b.a()))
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

/// Карточка с глубиной: тень, свечение в тон `tint`, светлая верхняя кромка, плавное
/// появление и подъём при наведении. Размер постоянный: соседние карточки не прыгают.
pub fn elevated<R>(ui: &mut Ui, id: egui::Id, tint: Color32, fill: Color32, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let ctx = ui.ctx().clone();
    let shown = motion::enter(&ctx, id, Dur::Slow);
    let hover_key = id.with("hover");
    let was_hovered = ctx.data(|d| d.get_temp::<bool>(hover_key).unwrap_or(false));
    let lift = motion::toggle(&ctx, id.with("lift"), was_hovered, Dur::Fast);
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
    top_light(ui, rect, (14.0 + 18.0 * lift) * shown);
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
    let t = motion::ambient(ui.ctx());
    for k in 0..3 {
        let s = t.map_or(0.5, |t| ((t * 6.0 - k as f32 * 0.7).sin() * 0.5 + 0.5).powf(1.5));
        let c = egui::pos2(rect.left() + 5.0 + k as f32 * 10.0, rect.center().y - 2.5 * s);
        ui.painter().circle_filled(c, 2.4 + 0.8 * s, color.gamma_multiply(0.35 + 0.65 * s));
    }
}

/// Точка и расходящееся от неё кольцо.
fn pulse(ui: &Ui, center: egui::Pos2, radius: f32, color: Color32, active: bool) {
    if let Some(t) = active.then(|| motion::ambient(ui.ctx())).flatten() {
        let t = (t * 1.6).fract();
        ui.painter()
            .circle_filled(center, radius + 5.0 * t, color.gamma_multiply(0.45 * (1.0 - t)));
    }
    ui.painter().circle_filled(center, radius, color);
}

/// Пульсирующая точка состояния (агент работает).
#[allow(dead_code)]
pub fn pulse_dot(ui: &mut Ui, color: Color32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    pulse(ui, rect.center(), 3.5, color, active);
}

/// «Пилюля» с пульсирующей точкой.
pub fn live_pill(ui: &mut Ui, color: Color32, text: &str, active: bool) {
    badge(ui, color, text, active);
}

const SEGMENT_FONT: f32 = 12.5;

/// Ширина, при которой все пункты `segmented` встают в одну строку без пустого хвоста.
pub fn segmented_width<T>(ui: &Ui, items: &[(T, &str)]) -> f32 {
    let one = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(SEGMENT_FONT), theme::TEXT)
            .size()
            .x
    };
    // 18 — поля пункта, 2 — зазор между ними, 8 — поля и рамка дорожки
    let labels: f32 = items.iter().map(|(_, label)| one(label) + 20.0).sum();
    (labels + 8.0).ceil()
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
                    egui::FontId::proportional(SEGMENT_FONT),
                    color,
                );
                let size = galley.size() + egui::vec2(18.0, 10.0);
                let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
                let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
                let hover = motion::toggle(ui.ctx(), r.id.with("hover"), r.hovered() && !selected, Dur::Fast);
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(theme::RADIUS_S),
                    theme::BG2.gamma_multiply(hover),
                );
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
        // Движение считается от угла дорожки: при прокрутке и смене ширины панели
        // выделение едет вместе с ней, а не догоняет.
        let origin = track.response.rect.min;
        let row_key = id.with("row");
        let row = target.top() - origin.y;
        let prev_row: f32 = ctx.data(|d| d.get_temp(row_key).unwrap_or(row));
        ctx.data_mut(|d| d.insert_temp(row_key, row));
        let t = if (prev_row - row).abs() < 1.0 { Dur::Base.secs() } else { 0.0 };
        let x0 = origin.x + motion::glide(ctx, id.with("x0"), target.left() - origin.x, t);
        let x1 = origin.x + motion::glide(ctx, id.with("x1"), target.right() - origin.x, t);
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
    let slot = ui.painter().add(Shape::Noop);
    let color = if selected { theme::TEXT } else { theme::TEXT2 };
    let r = ui.add(
        egui::Button::new(RichText::new(text).size(12.0).color(color))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .min_size(egui::vec2(0.0, 22.0)),
    );
    let ctx = ui.ctx();
    let on = motion::toggle(ctx, r.id.with("on"), selected, Dur::Fast);
    let hover = motion::toggle(ctx, r.id.with("hover"), r.hovered(), Dur::Fast);
    let fill = mix(mix(theme::BG2, theme::BG3, hover), mix(theme::BG1, theme::ACCENT, 0.18), on);
    let line = mix(
        mix(theme::LINE2, theme::LINE3, hover),
        mix(theme::BG1, theme::ACCENT, 0.7 + 0.3 * hover),
        on,
    );
    ui.painter().set(
        slot,
        egui::epaint::RectShape::new(
            r.rect,
            CornerRadius::same(255),
            fill,
            Stroke::new(1.0, line),
            StrokeKind::Inside,
        ),
    );
    r
}

/// Главная кнопка со свечением (подсветка усиливается при наведении).
pub fn glow_button(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    // свечение под кнопкой: место в списке фигур занимаем до самой кнопки
    let slot = ui.painter().add(egui::Shape::Noop);
    let r = primary(ui, enabled, text);
    if enabled {
        let lift = motion::toggle(ui.ctx(), r.id.with("glow"), r.hovered(), Dur::Fast);
        let glow = egui::Shadow {
            offset: [0, 2],
            blur: (10.0 + 8.0 * lift) as u8,
            spread: 0,
            color: theme::ACCENT.gamma_multiply(0.16 + 0.18 * lift),
        };
        ui.painter()
            .set(slot, glow.as_shape(r.rect, CornerRadius::same(theme::RADIUS_S)));
    }
    r
}

// ------------------------------------------------------------ всплывающие сообщения

/// Важность всплывающего сообщения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // BFCode берёт все четыре, остальные вкладки — не все
pub enum ToastKind {
    Info,
    Done,
    Warn,
    Error,
}

impl ToastKind {
    fn look(self) -> (Icon, Color32) {
        match self {
            ToastKind::Info => (Icon::Info, theme::SIGNAL),
            ToastKind::Done => (Icon::Check, theme::OK),
            ToastKind::Warn => (Icon::Warning, theme::WARN),
            ToastKind::Error => (Icon::Warning, theme::ERR),
        }
    }
}

#[derive(Clone)]
struct Toast {
    /// Порядковый номер: из него же идентификатор, по нему ищем добавленные за кадр.
    n: u64,
    id: Id,
    kind: ToastKind,
    text: String,
    /// Сколько секунд ещё висеть; под мышью не убывает.
    left: f32,
    closing: bool,
    height: f32,
}

#[derive(Clone, Default)]
struct Toasts {
    items: Vec<Toast>,
    made: u64,
    /// Время прошлого кадра и была ли тогда мышь над стопкой.
    last: f64,
    hovered: bool,
}

/// Больше сообщений сразу не прочитать: старые уступают место.
const TOASTS_MAX: usize = 4;

fn toasts_key() -> Id {
    Id::unique("bflink-toasts")
}

/// Тексты показанных сообщений.
#[cfg(test)]
pub fn toast_texts(ctx: &egui::Context) -> Vec<String> {
    let shown = ctx.data(|d| d.get_temp::<Toasts>(toasts_key())).unwrap_or_default();
    shown.items.into_iter().map(|x| x.text).collect()
}

/// Сколько висеть: длинный текст читают дольше, а ошибку нельзя пропустить.
fn toast_secs(kind: ToastKind, text: &str) -> f32 {
    let read = 3.0 + text.chars().count() as f32 / 28.0;
    match kind {
        ToastKind::Error => read.clamp(8.0, 16.0),
        _ => read.clamp(4.0, 10.0),
    }
}

/// Показать сообщение в правом нижнем углу. Закроется само; пока на стопке мышь, ждёт.
/// То же сообщение повторно не добавляется, а получает новый срок. Можно звать из любого
/// места, где есть `Context`, в том числе из фонового потока.
pub fn toast(ctx: &egui::Context, kind: ToastKind, text: impl Into<String>) {
    let text = text.into();
    let left = toast_secs(kind, &text);
    ctx.data_mut(|d| {
        let t = d.get_temp_mut_or_default::<Toasts>(toasts_key());
        if let Some(same) = t.items.iter_mut().find(|x| !x.closing && x.kind == kind && x.text == text) {
            same.left = left;
            return;
        }
        t.made += 1;
        t.items.push(Toast {
            n: t.made,
            id: toasts_key().with(t.made),
            kind,
            text,
            left,
            closing: false,
            height: 0.0,
        });
        let extra = t.items.iter().filter(|x| !x.closing).count().saturating_sub(TOASTS_MAX);
        for old in t.items.iter_mut().filter(|x| !x.closing).take(extra) {
            old.closing = true;
        }
    });
    ctx.request_repaint();
}

/// Рисует стопку сообщений. Вызывается раз за кадр из `App`.
pub fn toasts(ctx: &egui::Context) {
    let Some(mut t) = ctx.data(|d| d.get_temp::<Toasts>(toasts_key())) else {
        return;
    };
    let now = ctx.input(|i| i.time);
    let passed = if t.last > 0.0 { (now - t.last) as f32 } else { 0.0 };
    if t.items.is_empty() {
        t.last = 0.0;
        ctx.data_mut(|d| d.insert_temp(toasts_key(), t));
        return;
    }
    let screen = ctx.content_rect();
    let width = 340.0_f32.min(screen.width() - 32.0);
    let mut bottom = screen.bottom() - 18.0;
    let mut hovered = false;
    let paused = t.hovered;
    for x in t.items.iter_mut().rev() {
        if !paused && !x.closing {
            x.left -= passed;
            x.closing = x.left <= 0.0;
        }
        // первый кадр — вне экрана и прозрачное: высота ещё не измерена
        let shown = if x.closing {
            motion::toggle(ctx, x.id.with("shown"), false, Dur::Slow)
        } else {
            motion::enter(ctx, x.id, Dur::Slow) * motion::toggle(ctx, x.id.with("shown"), true, Dur::Slow)
        };
        if x.closing && shown <= 0.0 {
            x.height = -1.0;
            continue;
        }
        let y = motion::value(ctx, x.id.with("y"), bottom - x.height, Dur::Base);
        let pos = pos2(screen.right() - 18.0 - width + motion::offset(28.0) * (1.0 - shown), y);
        let area = egui::Area::new(x.id)
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .constrain(false)
            .fade_in(false)
            .show(ctx, |ui| {
                ui.set_opacity(if x.height > 0.0 { shown } else { 0.0 });
                toast_body(ui, x, width)
            });
        let first = x.height <= 0.0;
        x.height = area.response.rect.height();
        if first {
            // встать на место сразу, а не приехать сверху
            motion::glide(ctx, x.id.with("y"), bottom - x.height, 0.0);
            ctx.request_repaint();
        }
        if area.inner {
            x.closing = true;
            ctx.request_repaint();
        }
        hovered |= area.response.contains_pointer() || ctx.rect_contains_pointer(area.response.layer_id, area.response.rect);
        // место закрытого занимают сразу: верхние плавно съезжают вниз, пока оно гаснет
        if !x.closing {
            bottom -= x.height + theme::SPACE_S;
        }
    }
    t.items.retain(|x| x.height >= 0.0);
    t.hovered = hovered;
    t.last = now;
    if !hovered {
        if let Some(next) = t.items.iter().filter(|x| !x.closing).map(|x| x.left).reduce(f32::min) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32(next.max(0.0)));
        }
    }
    ctx.data_mut(|d| {
        // за время рисования могли добавить новое сообщение (фоновый поток)
        let fresh = d.get_temp::<Toasts>(toasts_key()).unwrap_or_default();
        t.items.extend(fresh.items.into_iter().filter(|x| x.n > t.made));
        t.made = t.made.max(fresh.made);
        d.insert_temp(toasts_key(), t);
    });
}

/// `true` — нажали «закрыть».
fn toast_body(ui: &mut Ui, x: &Toast, width: f32) -> bool {
    let (icon, color) = x.kind.look();
    egui::Frame::new()
        .fill(theme::BG2)
        .stroke(Stroke::new(1.0, mix(theme::LINE2, color, 0.35)))
        .corner_radius(CornerRadius::same(theme::RADIUS))
        .inner_margin(Margin { left: 12, right: 8, top: 9, bottom: 9 })
        .shadow(soft_shadow(Color32::BLACK, 1.0))
        .show(ui, |ui| {
            ui.set_width(width - 20.0);
            ui.horizontal_top(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 26.0), Sense::hover());
                icon.paint(ui.painter(), Rect::from_center_size(r.center(), vec2(18.0, 18.0)), color);
                let text = width - 20.0 - 18.0 - 26.0 - 2.0 * ui.spacing().item_spacing.x;
                ui.vertical(|ui| {
                    ui.set_width(text);
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(&x.text).color(theme::TEXT)).wrap());
                });
                icon_button(ui, Icon::Close, bflink_i18n::tr("Закрыть")).clicked()
            })
            .inner
        })
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, time: f64, pointer: Option<egui::Pos2>, mut f: impl FnMut(&mut Ui)) {
        let mut input = egui::RawInput {
            time: Some(time),
            focused: true,
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0))),
            ..Default::default()
        };
        input.events.push(match pointer {
            Some(p) => egui::Event::PointerMoved(p),
            None => egui::Event::PointerGone,
        });
        ctx.run_ui(input, |ui| f(ui)).textures_delta.clear();
    }

    fn alive(ctx: &egui::Context) -> Vec<(String, bool)> {
        ctx.data(|d| d.get_temp::<Toasts>(toasts_key()))
            .unwrap_or_default()
            .items
            .iter()
            .map(|x| (x.text.clone(), x.closing))
            .collect()
    }

    #[test]
    fn a_toast_leaves_by_itself_but_waits_under_the_pointer() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        motion::set_level(motion::Level::Full);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        toast(&ctx, ToastKind::Done, "готово");
        toast(&ctx, ToastKind::Done, "готово");
        let show = |t: f64, p: Option<egui::Pos2>| frame(&ctx, t, p, |ui| toasts(ui.ctx()));
        for t in [1.0, 1.05, 1.5] {
            show(t, None);
        }
        assert_eq!(alive(&ctx).len(), 1, "повтор не создаёт второе сообщение");
        // мышь на сообщении: сколько бы времени ни прошло, оно на месте
        let over = Some(pos2(800.0, 660.0));
        for t in [1.6, 1.7, 30.0, 60.0] {
            show(t, over);
        }
        assert_eq!(alive(&ctx), [("готово".to_string(), false)]);
        // мышь ушла: срок идёт дальше, сообщение гаснет и пропадает
        let mut closed_at = None;
        for i in 1..200 {
            let t = 60.0 + i as f64 * 0.05;
            show(t, None);
            if closed_at.is_none() && alive(&ctx).iter().any(|x| x.1) {
                closed_at = Some(t);
            }
        }
        let closed_at = closed_at.expect("сначала гаснет, а не пропадает рывком");
        assert!((62.5..65.0).contains(&closed_at), "{closed_at}");
        assert!(alive(&ctx).is_empty());
    }

    #[test]
    fn a_burst_of_toasts_keeps_only_the_latest() {
        let ctx = egui::Context::default();
        for i in 0..10 {
            toast(&ctx, ToastKind::Info, format!("№{i}"));
        }
        let open: Vec<_> = alive(&ctx).into_iter().filter(|x| !x.1).map(|x| x.0).collect();
        assert_eq!(open, ["№6", "№7", "№8", "№9"]);
    }

    /// Карточка занимает своё место с первого кадра: появление не двигает соседей.
    #[test]
    fn an_arriving_card_does_not_move_its_neighbours() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        motion::set_level(motion::Level::Full);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        frame(&ctx, 0.5, None, |_| {});
        let mut tops = Vec::new();
        for t in [1.0, 1.1, 1.2, 3.0] {
            frame(&ctx, t, None, |ui| {
                begin_page(ui.ctx(), "проба");
                for _ in 0..3 {
                    card(ui, |ui| ui.label("строка"));
                }
                elevated(ui, Id::unique("e"), theme::ACCENT, theme::BG1, |ui| ui.label("строка"));
                tops.push(ui.next_widget_position().y);
            });
        }
        assert!(tops.windows(2).all(|w| w[0] == w[1]), "{tops:?}");
    }

    #[test]
    fn mixing_a_translucent_colour_with_itself_changes_nothing() {
        for c in [theme::SIGNAL.gamma_multiply(0.30), theme::ACCENT.gamma_multiply(0.75), theme::BG1] {
            for t in [0.0, 0.5, 1.0] {
                assert_eq!(mix(c, c, t), c);
            }
        }
    }
}
