//! Боковая навигация: значки, один маркер на всю колонку и огоньки того, что работает.

use bflink_engines::Health;
use bflink_i18n::tr;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, Id, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, TextureHandle, Ui,
};

use crate::app::{App, Tab, TABS};
use crate::icons::Icon;
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::mix;
use crate::worker::MachineState;

const WIDE: f32 = 196.0;
const NARROW: f32 = 60.0;
/// Уже этого окна подписи прячутся: место нужнее вкладке.
const FOLD_BELOW: f32 = 1080.0;
const ROW: f32 = 34.0;
const GAP: f32 = 2.0;
/// Перед этими вкладками начинается новая группа.
const GROUPS: [&str; 3] = ["chat", "net", "settings"];

/// Насколько раскрыта колонка: 0 — одни значки, 1 — с подписями.
pub fn openness(ctx: &egui::Context) -> f32 {
    let open = ctx.content_rect().width() >= FOLD_BELOW;
    motion::value(ctx, Id::unique("rail-open"), if open { 1.0 } else { 0.0 }, Dur::Slow)
}

pub fn width(open: f32) -> f32 {
    egui::lerp(NARROW..=WIDE, open)
}

/// О чём вкладка, одной фразой: подсказка в колонке и вкладка «Справка».
pub fn about(name: &str) -> &'static str {
    match name {
        "overview" => tr("Загрузка этого ПК и машин, состояние модели."),
        "apps" => tr("Программы BlackFox на этом ПК: что работает, и запуск остальных."),
        "machines" => tr("Добавление машин: пакет bf-agent и сопряжение (pair_agent.bat на машине), \
             включение их в схему, RPC-сервер и порт."),
        "models" => tr("GGUF-файлы на диске и скачивание с Hugging Face с докачкой и проверкой sha256."),
        "engines" => tr("llama.cpp, Ollama, LM Studio: что установлено и что работает."),
        "launch" => tr("Параметры, доли модели по машинам, запуск и остановка llama-server."),
        "chat" => tr("Переписка с запущенной моделью. Ctrl+Enter — отправить."),
        "code" => tr("Агент для кода и документов: сессии, файлы, терминал, Git."),
        "net" => tr("Задержка и скорость до каждой машины."),
        "log" => tr("Действия этой программы."),
        "settings" => tr("Язык, масштаб, движение, адреса и порты."),
        "help" => tr("Что где находится."),
        _ => "",
    }
}

/// Огонёк у вкладки: что-то работает прямо сейчас. Тихо — огонька нет.
fn light(app: &App, tab: Tab) -> Option<(Color32, &'static str)> {
    match tab {
        Tab::Launch => match (app.poll.server.is_some(), crate::views::server::health(app)) {
            (true, Health::Ready) => Some((theme::OK, tr("Модель готова к работе"))),
            (true, _) => Some((theme::WARN, tr("Модель загружается"))),
            (false, Health::Ready) => Some((theme::SIGNAL, tr("Модель запущена не этой программой"))),
            _ => None,
        },
        Tab::Engines => app
            .poll
            .engines
            .iter()
            .any(|e| !e.main && e.status.health == Health::Ready)
            .then(|| (theme::OK, tr("Движок отвечает"))),
        Tab::Machines => app
            .poll
            .machines
            .iter()
            .any(|(_, s)| matches!(s, MachineState::Online(s, _) if s.rpc.running || s.rpc.port_open))
            .then(|| (theme::OK, tr("RPC-сервер на машине работает"))),
        Tab::Chat => app.chat.busy.then(|| (theme::SIGNAL, tr("Модель отвечает"))),
        Tab::Code => app.code.any_busy().then(|| (theme::SIGNAL, tr("Агент работает"))),
        _ => None,
    }
}

fn logo(ctx: &egui::Context) -> Option<TextureHandle> {
    let key = Id::unique("rail-logo");
    if let Some(t) = ctx.data(|d| d.get_temp::<TextureHandle>(key)) {
        return Some(t);
    }
    let icon = crate::window_icon()?;
    let size = [icon.width as usize, icon.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
    let texture = ctx.load_texture("rail-logo", image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(key, texture.clone()));
    Some(texture)
}

fn brand(ui: &mut Ui, open: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    let mark = Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(30.0, 30.0));
    if let Some(t) = logo(ui.ctx()) {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(t.id(), mark, uv, Color32::WHITE);
    }
    if open > 0.0 {
        let p = ui.painter().with_clip_rect(rect);
        let x = mark.right() + 9.0;
        p.text(
            pos2(x, rect.center().y - 8.0),
            Align2::LEFT_CENTER,
            "BlackFox Link",
            theme::semibold(theme::T_LEAD),
            theme::TEXT.gamma_multiply(open),
        );
        p.text(
            pos2(x, rect.center().y + 9.0),
            Align2::LEFT_CENTER,
            tr("терминал машин"),
            egui::FontId::proportional(theme::T_CAPTION),
            theme::TEXT3.gamma_multiply(open),
        );
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let open = openness(ui.ctx());
    ui.spacing_mut().item_spacing.y = GAP;
    ui.add_space(12.0);
    brand(ui, open);
    ui.add_space(theme::SPACE_M);
    if open >= 1.0 {
        // в узкой колонке языку не место; он есть и в настройках
        egui::Panel::bottom("rail-language")
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 8, bottom: 12 }))
            .show_separator_line(false)
            .show(ui, crate::app::language_picker);
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| tabs(app, ui, open));
}

fn tabs(app: &mut App, ui: &mut Ui, open: f32) {
    // маркер лежит под значками, а его место известно только после них
    let slot = ui.painter().add(Shape::Noop);
    let origin = ui.max_rect().top();
    let mut target = None;
    let mut chosen = None;
    for (tab, label, name) in TABS {
        if GROUPS.contains(&name) {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 15.0), Sense::hover());
            ui.painter().hline(
                r.left() + 6.0..=r.right() - 6.0,
                r.center().y,
                Stroke::new(1.0, theme::LINE),
            );
        }
        let label = tr(label);
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        let active = app.tab == tab;
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, active, label));
        if active {
            target = Some(rect);
        }
        let ctx = ui.ctx();
        let on = motion::toggle(ctx, r.id.with("on"), active, Dur::Base);
        let hover = motion::toggle(ctx, r.id.with("hover"), r.hovered() && !active, Dur::Fast);
        let down = r.is_pointer_button_down_on() && !active;
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(theme::RADIUS_S),
            if down { theme::BG3 } else { theme::BG2.gamma_multiply(hover) },
        );
        let icon = Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(19.0, 19.0));
        let ink = mix(mix(theme::TEXT3, theme::TEXT2, hover), theme::ACCENT, on);
        Icon::for_tab(name).paint(ui.painter(), icon, ink);
        if open > 0.0 {
            ui.painter().with_clip_rect(rect).text(
                pos2(rect.left() + 41.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                egui::FontId::proportional(theme::T_BODY),
                mix(theme::TEXT2, theme::TEXT, on.max(hover)).gamma_multiply(open),
            );
        }
        let state = light(app, tab);
        let lit = motion::toggle(ui.ctx(), r.id.with("light"), state.is_some(), Dur::Base);
        if lit > 0.0 {
            // цвет помним: погасший огонёк тает своим цветом, а не серым
            let key = r.id.with("light-color");
            let color = state.map(|s| s.0).unwrap_or_else(|| {
                ui.ctx().data(|d| d.get_temp(key)).unwrap_or(theme::OK)
            });
            ui.ctx().data_mut(|d| d.insert_temp(key, color));
            let at = icon.right_top().lerp(pos2(rect.right() - 13.0, rect.center().y), open);
            ui.painter().circle_filled(at, 5.0, theme::BG1.gamma_multiply(lit * (1.0 - open)));
            ui.painter().circle_filled(at, 3.0, color.gamma_multiply(lit));
        }
        if r.clicked() {
            chosen = Some(tab);
        }
        let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
        // подсказка сбоку: снизу она закрыла бы соседние вкладки
        let mut tip = egui::Tooltip::for_enabled(&r).gap(theme::SPACE_S);
        tip.popup = tip.popup.align(egui::RectAlign::RIGHT);
        tip.show(|ui| {
            if open < 1.0 {
                ui.label(theme::bold(label, theme::T_BODY));
            }
            if let Some((color, text)) = state {
                ui.label(RichText::new(text).color(color));
            }
            let about = about(name);
            if !about.is_empty() {
                ui.label(RichText::new(about).color(theme::TEXT2));
            }
        });
    }
    if let Some(rect) = target {
        ui.painter().set(slot, marker(ui.ctx(), rect, origin));
    }
    if let Some(tab) = chosen {
        app.tab = tab;
    }
}

/// Один маркер на всю колонку. Передний по ходу край идёт быстрее заднего, поэтому маркер
/// слегка вытягивается в пути и собирается на месте — видно, откуда и куда он ушёл.
fn marker(ctx: &egui::Context, rect: Rect, origin: f32) -> Shape {
    let id = Id::unique("rail-marker");
    // от верха списка, а не экрана: при прокрутке маркер едет вместе с ним
    let (top, bottom) = (rect.top() - origin, rect.bottom() - origin);
    let before = ctx.data(|d| d.get_temp::<(f32, bool)>(id));
    let down = match before {
        Some((y, _)) if y != top => top > y,
        Some((_, down)) => down,
        None => true,
    };
    ctx.data_mut(|d| d.insert_temp(id, (top, down)));
    let (lead, tail) = (Dur::Base, Dur::Slow);
    let y0 = origin + motion::value(ctx, id.with("top"), top, if down { tail } else { lead });
    let y1 = origin + motion::value(ctx, id.with("bottom"), bottom, if down { lead } else { tail });
    let plate = Rect::from_min_max(pos2(rect.left(), y0), pos2(rect.right(), y1));
    let bar = Rect::from_min_max(pos2(rect.left(), y0 + 9.0), pos2(rect.left() + 3.0, y1 - 9.0));
    Shape::Vec(vec![
        Shape::Rect(egui::epaint::RectShape::new(
            plate,
            CornerRadius::same(theme::RADIUS_S),
            theme::BG3,
            Stroke::new(1.0, theme::LINE2),
            StrokeKind::Inside,
        )),
        Shape::rect_filled(bar, CornerRadius::same(2), theme::ACCENT),
    ])
}
