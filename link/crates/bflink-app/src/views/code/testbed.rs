//! Общее для проверок вкладки: приложение без окна, папка на один тест и текст, попавший на экран.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Rect, Shape, Ui};

use crate::app::App;

/// Пустая папка, своя у каждого вызова.
pub fn folder(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bflink-app-{}-{n}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Сессия начала ход в своей папке.
pub fn busy(app: &mut App, id: &str) {
    let dir = app.code.store.get(id).unwrap().working_dir();
    app.code.busy_flags.insert(id.into(), super::Busy::new(dir));
}

/// Кадры без рисования, пока фоновые задачи вкладки не закончатся.
pub fn settle(app: &mut App) {
    let (ctx, until) = (app.tx.ctx.clone(), Instant::now() + Duration::from_secs(60));
    loop {
        super::pump(app, &ctx);
        let code = &app.code;
        let waits = code.git_wanted || code.files_wanted || code.restore.wanted;
        if !waits && !["git", "files", "preview", "recheck", "turns", "restore"].iter().any(|s| code.jobs.busy(s)) {
            return;
        }
        assert!(Instant::now() < until, "фоновые задачи не завершились");
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// Надписи, которые нарисовал `draw`.
pub fn texts(app: &mut App, mut draw: impl FnMut(&mut App, &mut Ui)) -> Vec<String> {
    let ctx = app.tx.ctx.clone();
    crate::theme::apply(&ctx);
    let mut out = Vec::new();
    // второй кадр: размеры и анимации первого ещё не устоялись
    for time in [10.0, 20.0] {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 900.0))),
            time: Some(time),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| draw(app, ui));
        full.textures_delta.clear();
        out.clear();
        full.shapes.into_iter().for_each(|s| collect(s.shape, &mut out));
    }
    out
}

fn collect(shape: Shape, out: &mut Vec<String>) {
    match shape {
        Shape::Text(t) => out.push(t.galley.text().to_string()),
        Shape::Vec(all) => all.into_iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}
