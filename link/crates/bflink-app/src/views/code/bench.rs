//! Замер времени кадра на длинной переписке, без окна:
//! `BFLINK_HOME=<пустая папка> cargo test --release -p bflink-app frame_time -- --ignored --nocapture`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bflink_code::agent::AgentEvent;
use bflink_code::session::{EntryKind, Session};
use eframe::egui::{self, pos2, vec2, Context, Event, Rect};

use crate::app::App;

const ENTRIES: usize = 500;

const ANSWER: &str = "Файл разобран **построчно**, память больше не растёт.\n\n- `scan` читает через `BufReader`\n\
- длинные строки пропускаются\n- порядок вывода не меняется\n\n```rust\nfn scan(path: &Path) -> io::Result<Report> {\n    \
let file = BufReader::new(File::open(path)?);\n    let mut found = Report::default();\n    for line in file.lines() {\n        \
found.add(&line?); // битая кодировка — ошибка\n    }\n    Ok(found)\n}\n```\n\n| Журнал | Было | Стало |\n|:--|--:|--:|\n\
| Сервер | 41,0 с | 6,2 с |\n| Клиент | 5,8 с | 0,9 с |\n\nПроверено на трёх журналах, сжатые файлы пока не читаются: \
для них нужен отдельный разбор заголовка и проверка целостности.";

fn session() -> Session {
    let mut s = Session::new("Замер", Some(PathBuf::from("bench-project")));
    for i in 0..ENTRIES {
        match i % 5 {
            0 => s.push(EntryKind::User, format!("Вопрос {i}: почему журнал читается так долго и что с этим сделать?")),
            1 | 2 => s.push(EntryKind::Step, format!("{i} · read src/part_{i}.rs")),
            3 => s.push(EntryKind::Step, format!("{i} · shell cargo test --offline part_{i}")),
            _ => s.push(EntryKind::Assistant, format!("Ответ {i}. {ANSWER}")),
        };
    }
    s
}

struct Screen {
    ctx: Context,
    app: App,
    time: f64,
    /// Вершин в последнем кадре: по ним видно, что лента и правда нарисована.
    vertices: usize,
}

impl Screen {
    fn frame(&mut self, events: Vec<Event>) -> Duration {
        self.time += 1.0 / 60.0;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1_280.0, 820.0))),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let begun = Instant::now();
        let mut out = self.ctx.run_ui(input, |ui| super::show(app, ui));
        out.textures_delta.clear();
        let shapes = std::mem::take(&mut out.shapes);
        let meshes = self.ctx.tessellate(shapes, out.pixels_per_point);
        let spent = begun.elapsed();
        self.vertices = meshes
            .iter()
            .map(|m| match &m.primitive {
                egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                _ => 0,
            })
            .sum();
        spent
    }

    fn measure(&mut self, name: &str, mut each: impl FnMut(&mut App, usize) -> Vec<Event>) {
        for i in 0..90 {
            let events = each(&mut self.app, i);
            self.frame(events);
        }
        // сколько разных картинок получилось: при прокрутке каждая должна быть своей
        let mut pictures = std::collections::HashSet::new();
        let mut spent: Vec<f64> = (0..300)
            .map(|i| {
                let events = each(&mut self.app, i);
                let spent = self.frame(events).as_secs_f64() * 1_000.0;
                pictures.insert(self.vertices);
                spent
            })
            .collect();
        spent.sort_by(f64::total_cmp);
        let mean = spent.iter().sum::<f64>() / spent.len() as f64;
        println!(
            "{name:<28} среднее {mean:6.2} мс   медиана {:6.2}   95% {:6.2}   худший {:6.2}   вершин {}   разных кадров {}",
            spent[150], spent[285], spent[299], self.vertices, pictures.len()
        );
    }
}

#[test]
#[ignore = "замер, а не проверка; нужна отдельная папка в BFLINK_HOME"]
fn frame_time_of_a_long_chat() {
    assert!(crate::shots::own_profile(), "настоящий профиль замеру не нужен");
    let ctx = Context::default();
    crate::theme::apply(&ctx);
    let mut app = App::new(ctx.clone(), None);
    let s = session();
    let id = s.id.clone();
    app.code.store.sessions.push(s);
    app.code.active_id = id.clone();
    app.code.show_inspector = false;
    let mut screen = Screen { ctx, app, time: 1.0, vertices: 0 };
    let first = screen.frame(Vec::new());
    println!("записей {ENTRIES}, первый кадр {:.1} мс", first.as_secs_f64() * 1_000.0);

    screen.measure("покой, конец ленты", |_, _| Vec::new());
    super::testbed::busy(&mut screen.app, &id);
    screen.measure("ответ печатается", |app, i| {
        let word = if i % 40 == 39 { "\n\n" } else { "слово " };
        super::on_event(app, id.clone(), AgentEvent::StreamText(word.into()));
        vec![Event::PointerGone]
    });
    // после прокрутки лента уже не держится за конец, поэтому этот замер последний
    screen.app.code.busy_flags.clear();
    screen.measure("прокрутка", |_, i| {
        let step = if i % 120 < 60 { 90.0 } else { -90.0 };
        vec![
            Event::PointerMoved(pos2(800.0, 400.0)),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, step),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
                source: egui::MouseWheelSource::Wheel,
            },
        ]
    });
}
