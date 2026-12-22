//! Токены тёмной темы BlackFox Hub (`web/style.css`) с оранжевым акцентом.
//!
//! Правило цвета: оранжевый — «здесь вы» и «это можно нажать», голубой — измерения,
//! зелёный/жёлтый/красный — только состояние. Так цвет остаётся сведением, а не украшением.

use eframe::egui::{
    self, epaint::Shadow, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    Margin, RichText, Stroke, TextStyle,
};

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const ACCENT: Color32 = hex(0xf97316);
pub const ON_ACCENT: Color32 = hex(0x1a0b02);
pub const SIGNAL: Color32 = hex(0x22d3ee);
pub const BG: Color32 = hex(0x07070d);
pub const BG1: Color32 = hex(0x0d0e18);
pub const BG2: Color32 = hex(0x13152a);
pub const BG3: Color32 = hex(0x1b1e36);
pub const BG_INPUT: Color32 = hex(0x090a14);
pub const LINE: Color32 = hex(0x1e2139);
pub const LINE2: Color32 = hex(0x2c3050);
/// Рамка под мышью: заметна, но не спорит с акцентом.
pub const LINE3: Color32 = hex(0x454b78);
pub const TEXT: Color32 = hex(0xecedf8);
pub const TEXT2: Color32 = hex(0xa5a9c7);
/// Пояснения. На карточке контраст 4,9:1 — мелкий текст ещё читается.
pub const TEXT3: Color32 = hex(0x7c82a6);
pub const OK: Color32 = hex(0x34d399);
pub const WARN: Color32 = hex(0xfbbf24);
pub const ERR: Color32 = hex(0xf87171);

/// Скругления: мелкие элементы, кнопки и поля, карточки.
pub const RADIUS_XS: u8 = 5;
pub const RADIUS_S: u8 = 8;
pub const RADIUS: u8 = 12;

/// Шаги отступов. Других расстояний во вкладках быть не должно.
pub const SPACE_XS: f32 = 4.0;
pub const SPACE_S: f32 = 8.0;
pub const SPACE_M: f32 = 12.0;
pub const SPACE_L: f32 = 16.0;
pub const SPACE_XL: f32 = 24.0;

/// Кегли: подпись, пояснение, текст, заголовок карточки, показание, заголовок вкладки.
pub const T_CAPTION: f32 = 11.0;
pub const T_NOTE: f32 = 12.5;
pub const T_BODY: f32 = 13.5;
pub const T_LEAD: f32 = 15.0;
pub const T_VALUE: f32 = 22.0;
pub const T_TITLE: f32 = 23.0;

/// Акцент с прозрачностью — для подсветки выбранного.
pub fn accent_soft() -> Color32 {
    Color32::from_rgba_unmultiplied(0xf9, 0x73, 0x16, 40)
}

/// Имя семейства полужирного начертания.
const SEMIBOLD: &str = "semibold";

/// Полужирный шрифт: заголовки и показания. `.strong()` меняет только цвет, не толщину.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Текст полужирным.
pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(semibold(size)).color(TEXT)
}

/// Шрифты Windows, если они есть: Segoe UI для текста, Cascadia/Consolas для цифр и команд.
fn fonts() -> FontDefinitions {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()) + r"\Fonts\";
    fonts_from(&dir)
}

fn fonts_from(dir: &str) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let bold = FontFamily::Name(SEMIBOLD.into());
    for (family, name, files) in [
        (FontFamily::Proportional, "ui", &["segoeui.ttf"][..]),
        (
            FontFamily::Monospace,
            "mono",
            &["CascadiaCode.ttf", "consola.ttf"][..],
        ),
        (bold.clone(), "ui-semibold", &["seguisb.ttf", "segoeuib.ttf"][..]),
    ] {
        if let Some(bytes) = files
            .iter()
            .find_map(|f| std::fs::read(dir.to_string() + f).ok())
        {
            fonts
                .font_data
                .insert(name.into(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, name.into());
        }
    }
    // Семейство обязано существовать, иначе egui паникует; и значки, которых нет в
    // полужирном файле, берутся из обычных шрифтов.
    let regular = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.entry(bold).or_default().extend(regular);
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        let text = |size| FontId::new(size, FontFamily::Proportional);
        style.text_styles = [
            (TextStyle::Heading, semibold(19.0)),
            (TextStyle::Body, text(T_BODY)),
            (TextStyle::Button, text(T_BODY)),
            (TextStyle::Small, text(T_CAPTION)),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
        ]
        .into();
        style.animation_time = crate::motion::Dur::Base.secs();
        style.spacing.item_spacing = egui::vec2(SPACE_S, SPACE_S);
        style.spacing.button_padding = egui::vec2(SPACE_M, 6.0);
        style.spacing.icon_width = 16.0;
        style.spacing.menu_margin = Margin::same(6);
        style.spacing.window_margin = Margin::same(16);
        style.spacing.tooltip_width = 340.0;
        // полоса прокрутки узкая и тихая, пока к ней не подвели мышь
        style.spacing.scroll.floating_width = 3.0;
        style.spacing.scroll.bar_width = 8.0;

        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = BG1;
        v.window_stroke = Stroke::new(1.0, LINE2);
        v.window_corner_radius = CornerRadius::same(RADIUS + 2);
        v.menu_corner_radius = CornerRadius::same(RADIUS_S + 2);
        v.window_shadow = Shadow {
            offset: [0, 16],
            blur: 40,
            spread: 0,
            color: Color32::from_black_alpha(170),
        };
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(140),
        };
        v.extreme_bg_color = BG_INPUT;
        v.faint_bg_color = BG1;
        v.hyperlink_color = SIGNAL;
        v.warn_fg_color = WARN;
        v.error_fg_color = ERR;
        v.disabled_alpha = 0.45;
        v.interact_cursor = Some(egui::CursorIcon::PointingHand);
        v.selection.bg_fill = accent_soft();
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.slider_trailing_fill = true;
        // Наведение светлеет нейтрально, оранжевым становится только нажатое и то, что
        // держит фокус: иначе под мышью вспыхивает каждая кнопка.
        for (w, fill, line, text) in [
            (&mut v.widgets.noninteractive, BG1, LINE, TEXT),
            (&mut v.widgets.inactive, BG2, LINE2, TEXT),
            (&mut v.widgets.hovered, BG3, LINE3, TEXT),
            (&mut v.widgets.active, LINE, ACCENT.gamma_multiply(0.8), TEXT),
            (&mut v.widgets.open, BG3, LINE3, TEXT),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.0, text);
            w.corner_radius = CornerRadius::same(RADIUS_S);
            w.expansion = 0.0;
        }
        // дорожка ползунка и пустой флажок должны быть видны на карточке
        v.widgets.inactive.bg_fill = LINE;
    });
}

/// Длительности самого egui (раскрытие списков, окна) — по выбранному уровню движения.
pub fn apply_motion(ctx: &egui::Context) {
    let secs = crate::motion::Dur::Base.secs();
    ctx.all_styles_mut(|style| style.animation_time = secs);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(dir: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|x| x == "rs") {
                out.push(std::fs::read_to_string(&path).unwrap());
            }
        }
    }

    /// Все значки из текстов интерфейса должны быть в шрифтах, иначе вместо них пустой квадрат.
    /// Файлы берутся из папки, а не из списка: новый вид проверяется сам.
    #[test]
    fn every_symbol_in_the_interface_has_a_glyph() {
        let mut files = Vec::new();
        sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        assert!(files.len() > 20, "исходники не найдены");
        let symbols: std::collections::BTreeSet<char> = files
            .iter()
            .flat_map(|s| s.lines())
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::chars)
            .filter(|&c| !c.is_ascii() && !('\u{0400}'..='\u{04FF}').contains(&c))
            .collect();
        let ctx = egui::Context::default();
        apply(&ctx);
        // шрифты загружаются на первом кадре; текстуры в тесте некуда отправлять
        ctx.run_ui(Default::default(), |_| {})
            .textures_delta
            .clear();
        for font in [FontId::new(T_BODY, FontFamily::Proportional), semibold(T_LEAD)] {
            let missing: Vec<char> = ctx.fonts_mut(|fonts| {
                symbols
                    .iter()
                    .copied()
                    .filter(|&c| !fonts.has_glyph(&font, c))
                    .collect()
            });
            assert!(
                missing.is_empty(),
                "нет в {font:?}: {missing:?} из {symbols:?}"
            );
        }
    }

    /// Без файлов Windows полужирное семейство остаётся рабочим, а не роняет программу.
    #[test]
    fn semibold_falls_back_when_the_font_file_is_missing() {
        let fonts = fonts_from("нет такой папки/");
        let list = &fonts.families[&FontFamily::Name(SEMIBOLD.into())];
        assert!(!list.is_empty());
        assert!(list.iter().all(|name| fonts.font_data.contains_key(name)));
    }
}
