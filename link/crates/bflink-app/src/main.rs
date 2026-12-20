//! BlackFox Link — терминал нескольких машин на egui.
//!
//! `bflink` — обычный запуск. `bflink --screenshot <папка>` сохраняет снимок каждой вкладки
//! в PNG и выходит (для проверки вёрстки). С `--run <вопрос>` прогон ещё запускает выбранную
//! модель, задаёт вопрос в чате и останавливает её.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod shots;
mod theme;
mod views;
mod widgets;
mod worker;

/// Иконка окна и панели задач (у EXE своя, из ресурсов — см. build.rs). Без неё eframe ставит
/// значок egui.
fn window_icon() -> Option<eframe::egui::IconData> {
    let png = include_bytes!("../assets/bflink-64.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&png[..]));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some(eframe::egui::IconData {
        rgba: buf,
        width: info.width,
        height: info.height,
    })
}

fn main() -> eframe::Result {
    bflink_i18n::init();
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let shots = value("--screenshot").map(|dir| shots::Shots::new(dir.into(), value("--run")));
    // для снимков длинных вкладок: BFLINK_SHOT_SIZE=1180x2400
    let size = std::env::var("BFLINK_SHOT_SIZE")
        .ok()
        .filter(|_| shots.is_some())
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some([w.trim().parse().ok()?, h.trim().parse().ok()?])
        })
        .unwrap_or([1180.0, 800.0]);
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("BlackFox Link")
        .with_inner_size(size)
        .with_min_inner_size([960.0, 640.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "BlackFox Link",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let app = app::App::new(cc.egui_ctx.clone(), shots);
            cc.egui_ctx.set_zoom_factor(views::settings::zoom(&app));
            Ok(Box::new(app))
        }),
    )
}
