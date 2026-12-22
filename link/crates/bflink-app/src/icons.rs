//! Значки интерфейса, нарисованные линиями. Символы шрифта для этого не годятся: у каждого
//! своя толщина и высота, а части из них в шрифтах Windows нет вовсе.
//!
//! Все значки лежат на сетке 24×24 с одной толщиной линии, поэтому рядом смотрятся ровно.

use std::f32::consts::{PI, TAU};

use eframe::egui::{
    self, epaint::CubicBezierShape, vec2, Color32, CornerRadius, Pos2, Rect, Shape, Stroke,
    StrokeKind, Ui,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
// часть значков ждёт вкладок, которые их ещё не рисуют (BFCode, движки)
#[allow(dead_code)]
pub enum Icon {
    Gauge,
    Machines,
    Layers,
    Chip,
    Launch,
    Chat,
    Code,
    Network,
    Lines,
    Sliders,
    Question,
    Hub,
    Tiles,
    Close,
    Check,
    Warning,
    Info,
    Plus,
    Play,
    Stop,
    Refresh,
    Folder,
    Copy,
    ChevronDown,
    ChevronRight,
}

impl Icon {
    #[cfg(test)]
    pub const ALL: [Icon; 25] = [
        Icon::Gauge,
        Icon::Machines,
        Icon::Layers,
        Icon::Chip,
        Icon::Launch,
        Icon::Chat,
        Icon::Code,
        Icon::Network,
        Icon::Lines,
        Icon::Sliders,
        Icon::Question,
        Icon::Hub,
        Icon::Tiles,
        Icon::Close,
        Icon::Check,
        Icon::Warning,
        Icon::Info,
        Icon::Plus,
        Icon::Play,
        Icon::Stop,
        Icon::Refresh,
        Icon::Folder,
        Icon::Copy,
        Icon::ChevronDown,
        Icon::ChevronRight,
    ];

    /// Значок вкладки по её короткому имени из `TABS`. Незнакомое имя получает «плитки»:
    /// новая вкладка видна сразу, даже если ей ещё не нарисовали свой.
    pub fn for_tab(name: &str) -> Icon {
        match name {
            "overview" => Icon::Gauge,
            "machines" => Icon::Machines,
            "models" => Icon::Layers,
            "engines" => Icon::Chip,
            "launch" => Icon::Launch,
            "chat" => Icon::Chat,
            "code" => Icon::Code,
            "net" => Icon::Network,
            "log" => Icon::Lines,
            "settings" => Icon::Sliders,
            "help" => Icon::Question,
            "apps" => Icon::Hub,
            _ => Icon::Tiles,
        }
    }

    /// Фигуры значка, вписанного в `rect`.
    pub fn shapes(self, rect: Rect, color: Color32) -> Vec<Shape> {
        let pen = Pen {
            origin: rect.center() - vec2(12.0, 12.0) * (rect.width().min(rect.height()) / 24.0),
            k: rect.width().min(rect.height()) / 24.0,
            color,
            out: Vec::new(),
        };
        draw(self, pen)
    }

    pub fn paint(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        painter.extend(self.shapes(rect, color));
    }

    /// Значок в потоке вёрстки.
    pub fn show(self, ui: &mut Ui, size: f32, color: Color32) -> egui::Response {
        let (rect, r) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
        self.paint(ui.painter(), rect, color);
        r
    }
}

struct Pen {
    origin: Pos2,
    k: f32,
    color: Color32,
    out: Vec<Shape>,
}

impl Pen {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x, y) * self.k
    }

    fn stroke(&self) -> Stroke {
        // тоньше 1,2 точки линия на тёмном фоне рассыпается
        Stroke::new((1.7 * self.k).max(1.2), self.color)
    }

    fn line(&mut self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.out.push(Shape::line(points, self.stroke()));
    }

    fn closed(&mut self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.out.push(Shape::closed_line(points, self.stroke()));
    }

    /// Дуга от угла `a` до `b` (радианы, 0 — вправо, по часовой стрелке).
    fn arc(&mut self, (x, y): (f32, f32), r: f32, a: f32, b: f32) {
        let n = 24;
        let points: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let t = a + (b - a) * i as f32 / n as f32;
                (x + r * t.cos(), y + r * t.sin())
            })
            .collect();
        self.line(&points);
    }

    fn ring(&mut self, (x, y): (f32, f32), r: f32) {
        self.out.push(Shape::circle_stroke(self.at(x, y), r * self.k, self.stroke()));
    }

    fn dot(&mut self, (x, y): (f32, f32), r: f32) {
        self.out.push(Shape::circle_filled(self.at(x, y), r * self.k, self.color));
    }

    fn rect(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), r: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        let radius = CornerRadius::same((r * self.k).round() as u8);
        self.out
            .push(Shape::rect_stroke(rect, radius, self.stroke(), StrokeKind::Middle));
    }

    fn curve(&mut self, p: [(f32, f32); 4]) {
        let points = p.map(|(x, y)| self.at(x, y));
        self.out.push(Shape::CubicBezier(CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            self.stroke(),
        )));
    }
}

fn draw(icon: Icon, mut p: Pen) -> Vec<Shape> {
    match icon {
        Icon::Gauge => {
            p.arc((12.0, 13.5), 8.5, PI * 0.85, PI * 2.15);
            p.line(&[(12.0, 13.5), (15.8, 9.2)]);
            p.dot((12.0, 13.5), 1.5);
        }
        Icon::Machines => {
            p.rect((4.0, 4.5), (20.0, 11.0), 2.0);
            p.rect((4.0, 13.0), (20.0, 19.5), 2.0);
            p.dot((7.4, 7.75), 1.05);
            p.dot((7.4, 16.25), 1.05);
            p.line(&[(12.5, 7.75), (16.8, 7.75)]);
            p.line(&[(12.5, 16.25), (16.8, 16.25)]);
        }
        Icon::Layers => {
            p.closed(&[(12.0, 4.0), (20.0, 8.3), (12.0, 12.6), (4.0, 8.3)]);
            p.line(&[(4.0, 12.2), (12.0, 16.5), (20.0, 12.2)]);
            p.line(&[(4.0, 16.0), (12.0, 20.3), (20.0, 16.0)]);
        }
        Icon::Chip => {
            p.rect((6.5, 6.5), (17.5, 17.5), 2.0);
            p.rect((10.0, 10.0), (14.0, 14.0), 0.5);
            for v in [9.5, 14.5] {
                p.line(&[(v, 3.5), (v, 6.5)]);
                p.line(&[(v, 17.5), (v, 20.5)]);
                p.line(&[(3.5, v), (6.5, v)]);
                p.line(&[(17.5, v), (20.5, v)]);
            }
        }
        Icon::Launch => {
            p.ring((12.0, 12.0), 8.3);
            p.closed(&[(10.0, 8.5), (15.6, 12.0), (10.0, 15.5)]);
        }
        Icon::Chat => {
            p.closed(&[
                (6.0, 5.0),
                (18.0, 5.0),
                (20.0, 7.0),
                (20.0, 14.5),
                (18.0, 16.5),
                (11.5, 16.5),
                (7.5, 20.0),
                (7.5, 16.5),
                (6.0, 16.5),
                (4.0, 14.5),
                (4.0, 7.0),
            ]);
            p.line(&[(8.2, 9.2), (15.8, 9.2)]);
            p.line(&[(8.2, 12.4), (13.0, 12.4)]);
        }
        Icon::Code => {
            p.line(&[(8.2, 7.5), (3.8, 12.0), (8.2, 16.5)]);
            p.line(&[(15.8, 7.5), (20.2, 12.0), (15.8, 16.5)]);
            p.line(&[(13.6, 5.5), (10.4, 18.5)]);
        }
        Icon::Network => {
            p.ring((12.0, 6.0), 2.3);
            p.ring((5.8, 17.4), 2.3);
            p.ring((18.2, 17.4), 2.3);
            p.line(&[(10.9, 8.1), (6.9, 15.3)]);
            p.line(&[(13.1, 8.1), (17.1, 15.3)]);
            p.line(&[(8.1, 17.4), (15.9, 17.4)]);
        }
        Icon::Lines => {
            for y in [6.5, 12.0, 17.5] {
                p.dot((5.2, y), 1.1);
                p.line(&[(9.0, y), (if y == 12.0 { 16.5 } else { 19.5 }, y)]);
            }
        }
        Icon::Sliders => {
            for (y, x) in [(6.5, 15.0), (12.0, 8.5), (17.5, 13.5)] {
                p.line(&[(4.0, y), (x - 2.1, y)]);
                p.line(&[(x + 2.1, y), (20.0, y)]);
                p.ring((x, y), 2.1);
            }
        }
        Icon::Question => {
            p.ring((12.0, 12.0), 8.3);
            p.arc((12.0, 9.9), 2.6, PI, TAU);
            p.curve([(14.6, 9.9), (14.6, 11.8), (12.0, 11.7), (12.0, 13.9)]);
            p.dot((12.0, 16.4), 1.0);
        }
        Icon::Hub => {
            p.ring((12.0, 12.0), 2.8);
            for (x, y) in [(5.2, 5.8), (18.8, 5.8), (5.2, 18.2), (18.8, 18.2)] {
                let (dx, dy) = (12.0 - x, 12.0 - y);
                let len = f32::hypot(dx, dy);
                p.dot((x, y), 1.6);
                p.line(&[
                    (x + dx / len * 2.0, y + dy / len * 2.0),
                    (12.0 - dx / len * 2.8, 12.0 - dy / len * 2.8),
                ]);
            }
        }
        Icon::Tiles => {
            for (x, y) in [(4.5, 4.5), (13.5, 4.5), (4.5, 13.5), (13.5, 13.5)] {
                p.rect((x, y), (x + 6.0, y + 6.0), 1.5);
            }
        }
        Icon::Close => {
            p.line(&[(7.0, 7.0), (17.0, 17.0)]);
            p.line(&[(17.0, 7.0), (7.0, 17.0)]);
        }
        Icon::Check => p.line(&[(5.5, 12.5), (10.0, 17.0), (18.5, 7.5)]),
        Icon::Warning => {
            p.closed(&[(12.0, 4.5), (20.5, 19.0), (3.5, 19.0)]);
            p.line(&[(12.0, 10.0), (12.0, 14.0)]);
            p.dot((12.0, 16.4), 0.95);
        }
        Icon::Info => {
            p.ring((12.0, 12.0), 8.3);
            p.line(&[(12.0, 11.0), (12.0, 16.0)]);
            p.dot((12.0, 8.1), 1.0);
        }
        Icon::Plus => {
            p.line(&[(12.0, 5.5), (12.0, 18.5)]);
            p.line(&[(5.5, 12.0), (18.5, 12.0)]);
        }
        Icon::Play => p.closed(&[(8.0, 5.5), (18.5, 12.0), (8.0, 18.5)]),
        Icon::Stop => p.rect((6.5, 6.5), (17.5, 17.5), 1.5),
        Icon::Refresh => {
            p.arc((12.0, 12.0), 7.3, -PI * 0.35, PI * 1.35);
            p.line(&[(15.3, 1.9), (15.3, 5.6), (11.6, 5.6)]);
        }
        Icon::Folder => p.closed(&[
            (3.5, 6.0),
            (9.5, 6.0),
            (11.5, 8.5),
            (20.5, 8.5),
            (20.5, 18.5),
            (3.5, 18.5),
        ]),
        Icon::Copy => {
            p.rect((8.5, 8.5), (19.5, 19.5), 2.0);
            p.line(&[(15.5, 5.0), (6.5, 5.0), (5.0, 6.5), (5.0, 15.5)]);
        }
        Icon::ChevronDown => p.line(&[(6.5, 9.5), (12.0, 15.0), (17.5, 9.5)]),
        Icon::ChevronRight => p.line(&[(9.5, 6.5), (15.0, 12.0), (9.5, 17.5)]),
    }
    p.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    /// Значок, который вылезает за свою клетку, задевает подпись и рвёт ровный ряд.
    #[test]
    fn icons_stay_inside_their_cell() {
        let cell = Rect::from_min_size(pos2(10.0, 20.0), vec2(48.0, 48.0));
        for icon in Icon::ALL {
            let shapes = icon.shapes(cell, Color32::WHITE);
            assert!(!shapes.is_empty(), "{icon:?}");
            for s in shapes {
                let r = s.visual_bounding_rect();
                assert!(cell.expand(0.5).contains_rect(r), "{icon:?}: {r:?}");
            }
        }
    }

    #[test]
    fn an_unknown_tab_still_gets_an_icon() {
        assert_eq!(Icon::for_tab("новая"), Icon::Tiles);
        for (_, _, name) in crate::app::TABS {
            assert!(!Icon::for_tab(name).shapes(Rect::from_min_size(Pos2::ZERO, vec2(18.0, 18.0)), Color32::WHITE).is_empty());
        }
    }
}
