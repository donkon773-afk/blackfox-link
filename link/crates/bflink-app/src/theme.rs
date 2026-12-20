//! Токены тёмной темы BlackFox Hub (`web/style.css`) с оранжевым акцентом.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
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
pub const TEXT: Color32 = hex(0xecedf8);
pub const TEXT2: Color32 = hex(0xa5a9c7);
pub const TEXT3: Color32 = hex(0x6b7093);
pub const OK: Color32 = hex(0x34d399);
pub const WARN: Color32 = hex(0xfbbf24);
pub const ERR: Color32 = hex(0xf87171);

pub const RADIUS_S: u8 = 8;
pub const RADIUS: u8 = 12;

/// Акцент с прозрачностью — для подсветки выбранного.
pub fn accent_soft() -> Color32 {
    Color32::from_rgba_unmultiplied(0xf9, 0x73, 0x16, 40)
}

/// Шрифты Windows, если они есть: Segoe UI для текста, Cascadia/Consolas для цифр и команд.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()) + r"\Fonts\";
    for (family, name, files) in [
        (FontFamily::Proportional, "ui", &["segoeui.ttf"][..]),
        (
            FontFamily::Monospace,
            "mono",
            &["CascadiaCode.ttf", "consola.ttf"][..],
        ),
    ] {
        if let Some(bytes) = files
            .iter()
            .find_map(|f| std::fs::read(dir.clone() + f).ok())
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
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(19.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(13.5, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(11.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);

        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = BG1;
        v.window_stroke = Stroke::new(1.0, LINE2);
        v.window_corner_radius = CornerRadius::same(16);
        v.extreme_bg_color = BG_INPUT;
        v.faint_bg_color = BG1;
        v.hyperlink_color = SIGNAL;
        v.warn_fg_color = WARN;
        v.error_fg_color = ERR;
        v.selection.bg_fill = accent_soft();
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.slider_trailing_fill = true;
        for (w, fill, line, text) in [
            (&mut v.widgets.noninteractive, BG1, LINE, TEXT),
            (&mut v.widgets.inactive, BG2, LINE, TEXT),
            (&mut v.widgets.hovered, BG3, ACCENT, TEXT),
            (&mut v.widgets.active, BG3, ACCENT, TEXT),
            (&mut v.widgets.open, BG2, LINE2, TEXT),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.0, text);
            w.corner_radius = CornerRadius::same(RADIUS_S);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Все значки из текстов интерфейса должны быть в шрифтах, иначе вместо них пустой квадрат.
    #[test]
    fn every_symbol_in_the_interface_has_a_glyph() {
        let sources = [
            include_str!("app.rs"),
            include_str!("widgets.rs"),
            include_str!("views/chat.rs"),
            include_str!("views/code/mod.rs"),
            include_str!("views/code/sidebar.rs"),
            include_str!("views/code/conversation.rs"),
            include_str!("views/code/composer.rs"),
            include_str!("views/code/inspector.rs"),
            include_str!("views/code/extensions.rs"),
            include_str!("views/engines.rs"),
            include_str!("views/launch.rs"),
            include_str!("views/machines.rs"),
            include_str!("views/models.rs"),
            include_str!("views/other.rs"),
            include_str!("views/overview.rs"),
            include_str!("views/server.rs"),
        ];
        let symbols: std::collections::BTreeSet<char> = sources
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
        let missing: Vec<char> = ctx.fonts_mut(|fonts| {
            let body = FontId::new(13.5, FontFamily::Proportional);
            symbols
                .iter()
                .copied()
                .filter(|&c| !fonts.has_glyph(&body, c))
                .collect()
        });
        assert!(
            missing.is_empty(),
            "нет в шрифтах: {missing:?} из {symbols:?}"
        );
    }
}
