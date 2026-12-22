//! Сколько кадров рисует интерфейс, сколько они стоят и кто их заказал.
//!
//! `BFLINK_FRAME_STATS=1` пишет сводку раз в 2 с в stderr, `BFLINK_FRAME_STATS=<файл>` — в файл
//! (у оконной сборки stderr не виден). Тем же счётчиком пользуется замер в снимках экрана.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app::Tab;

pub struct FrameStats {
    tab: Tab,
    since: Instant,
    count: u32,
    /// `App::logic` вызывается и без кадра, поэтому считается отдельно.
    logic_count: u32,
    logic: Duration,
    ui: Duration,
    worst: Duration,
    causes: BTreeMap<String, u32>,
    out: Option<PathBuf>,
}

/// Как часто писать сводку.
const PERIOD: Duration = Duration::from_secs(2);

impl FrameStats {
    pub fn new(out: Option<PathBuf>) -> Self {
        Self {
            tab: Tab::Overview,
            since: Instant::now(),
            count: 0,
            logic_count: 0,
            logic: Duration::ZERO,
            ui: Duration::ZERO,
            worst: Duration::ZERO,
            causes: BTreeMap::new(),
            out,
        }
    }

    pub fn from_env() -> Option<Self> {
        let v = std::env::var_os("BFLINK_FRAME_STATS")?;
        Some(Self::new((v != "1").then(|| v.into())))
    }

    pub fn logic(&mut self, spent: Duration) {
        self.logic_count += 1;
        self.logic += spent;
    }

    /// Кадр нарисован. Заказчики кадра читаются здесь же: egui помнит их один проход.
    pub fn ui(&mut self, ctx: &egui::Context, tab: Tab, spent: Duration) {
        if self.tab != tab || self.since.elapsed() >= PERIOD {
            if self.count > 0 {
                self.write(&self.report());
            }
            *self = Self { tab, ..Self::new(self.out.take()) };
        }
        self.add(ctx, spent);
    }

    /// То же без сводок по времени: замер сам решает, когда читать `report`.
    pub fn add(&mut self, ctx: &egui::Context, spent: Duration) {
        self.count += 1;
        self.ui += spent;
        self.worst = self.worst.max(spent);
        for c in ctx.repaint_causes() {
            let file = c.file.rsplit(['/', '\\']).next().unwrap_or(c.file);
            *self.causes.entry(format!("{file}:{}", c.line)).or_default() += 1;
        }
    }

    pub fn report(&self) -> String {
        let secs = self.since.elapsed().as_secs_f64().max(0.001);
        let ms = |d: Duration, n: u32| d.as_secs_f64() * 1e3 / n.max(1) as f64;
        let mut causes: Vec<_> = self.causes.iter().collect();
        causes.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let causes: Vec<String> = causes
            .iter()
            .take(4)
            .map(|(place, n)| format!("{place} x{n}"))
            .collect();
        format!(
            "{} frames in {secs:.1} s ({:.2}/s); ui {:.2} ms, worst {:.2} ms; logic {} x {:.3} ms; causes: {}",
            self.count,
            self.count as f64 / secs,
            ms(self.ui, self.count),
            self.worst.as_secs_f64() * 1e3,
            self.logic_count,
            ms(self.logic, self.logic_count),
            if causes.is_empty() { "-".into() } else { causes.join(", ") }
        )
    }

    fn write(&self, line: &str) {
        let line = format!("{:?}: {line}", self.tab);
        match &self.out {
            None => eprintln!("{line}"),
            Some(path) => {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
    }
}
