//! Вкладка «Приложения»: программы BlackFox на этом ПК, что запущено и что можно открыть.
//!
//! Список — из манифестов (`bf-apps`), их же читает Multi-Harness. Процессы и порты
//! опрашиваются в фоне и только пока вкладка открыта.

use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use bf_apps::discover::{self, Outcome, Sources};
use bf_apps::launch::why;
use bf_apps::manifest::Policy;
use bf_apps::probe::status;
use bf_apps::{apps_dir, load_dir, refusal, AppState, LaunchError, Manifest, Refusal, Snapshot, Status};
use bflink_i18n::{tr, trs};
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Ui};

use crate::app::{App, Tab};
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{card, elevated, glow_button, live_pill, muted, title};

const EVERY: Duration = Duration::from_secs(3);
/// Сколько ждать появления процесса после запуска, прежде чем снова предложить кнопку.
const STARTING: Duration = Duration::from_secs(12);
/// Уже этой ширины две карточки в ряд не помещаются.
const TWO_COLUMNS: f32 = 700.0;

enum Done {
    Probed { rows: Vec<(Manifest, Status)>, bad: Vec<String> },
    Found(Result<usize, String>),
    Launched(String, Result<u32, LaunchError>),
}

/// Что сказать под карточкой после нажатия «Открыть».
enum Note {
    Starting(Instant),
    Failed(String),
}

pub struct State {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    /// `None` — первый опрос ещё идёт.
    rows: Option<Vec<(Manifest, Status)>>,
    bad: Vec<String>,
    probing: bool,
    probed: Option<Instant>,
    searching: bool,
    /// Итог поиска программ.
    found: Option<Result<usize, String>>,
    /// Карточка, где ждём ответа на вопрос «открыть?».
    ask: Option<String>,
    notes: BTreeMap<String, Note>,
}

impl Default for State {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            rows: None,
            bad: Vec::new(),
            probing: false,
            probed: None,
            searching: false,
            found: None,
            ask: None,
            notes: BTreeMap::new(),
        }
    }
}

impl State {
    /// Работа в фоне: ответ придёт в `receive`, а окно перерисуется.
    fn run(&self, ctx: &egui::Context, job: impl FnOnce() -> Done + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn probe(&mut self, ctx: &egui::Context) {
        if self.probing {
            return;
        }
        self.probing = true;
        self.run(ctx, || {
            let loaded = load_dir(&apps_dir());
            let seen = Snapshot::take(&loaded.apps);
            let bad = loaded.bad.iter().map(|(file, e)| format!("{file}: {e}")).collect();
            let rows = loaded.apps.into_iter().map(|m| (status(&m, &seen), m)).map(|(st, m)| (m, st)).collect();
            Done::Probed { rows, bad }
        });
    }

    /// Ищет программы и записывает недостающие манифесты; готовые не трогает.
    fn search(&mut self, ctx: &egui::Context) {
        if std::mem::replace(&mut self.searching, true) {
            return;
        }
        self.found = None;
        self.run(ctx, || {
            let dir = apps_dir();
            let mut written = 0;
            for p in discover::plan(&dir, &Sources::look(), &Default::default()) {
                if let Outcome::New { manifest, .. } = p.outcome {
                    if let Err(e) = discover::write(&dir, &manifest) {
                        return Done::Found(Err(format!("{}.json: {e}", p.id)));
                    }
                    written += 1;
                }
            }
            Done::Found(Ok(written))
        });
    }

    fn open(&mut self, ctx: &egui::Context, id: &str, confirmed: bool) {
        self.ask = None;
        self.notes.insert(id.into(), Note::Starting(Instant::now()));
        let id = id.to_string();
        // манифест читается заново: решает то, что в файле сейчас, а не то, что нарисовано
        self.run(ctx, move || {
            let result = bf_apps::launch(&load_dir(&apps_dir()).apps, &id, confirmed);
            Done::Launched(id, result)
        });
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(done) = self.rx.try_recv() {
            match done {
                Done::Probed { rows, bad } => {
                    self.notes.retain(|id, note| match note {
                        Note::Starting(at) => {
                            let running = rows.iter().any(|(m, st)| m.id == *id && st.state == AppState::Running);
                            !running && at.elapsed() < STARTING
                        }
                        Note::Failed(_) => true,
                    });
                    self.rows = Some(rows);
                    self.bad = bad;
                    self.probing = false;
                    self.probed = Some(Instant::now());
                }
                Done::Found(result) => {
                    self.searching = false;
                    self.found = Some(result);
                    self.probed = None;
                }
                Done::Launched(id, result) => {
                    match result {
                        // политика в файле успела стать строже — задаём вопрос
                        Err(LaunchError::NeedsConfirm) => {
                            self.notes.remove(&id);
                            self.ask = Some(id);
                        }
                        Err(e) => {
                            self.notes.insert(id, Note::Failed(e.to_string()));
                        }
                        Ok(_) => {}
                    }
                    self.probed = None;
                }
            }
        }
        let due = self.probed.is_none_or(|t| t.elapsed() >= EVERY);
        if due {
            self.probe(ctx);
        }
        ctx.request_repaint_after(EVERY);
    }
}

/// `#rrggbb` из манифеста; неверный или пустой — цвет приложения.
fn tint(color: &str) -> Color32 {
    Color32::from_hex(color).unwrap_or(theme::ACCENT)
}

/// Квадрат с буквой вместо значка.
fn badge(ui: &mut Ui, m: &Manifest, color: Color32, bright: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(theme::RADIUS),
        color.gamma_multiply(0.10 + 0.12 * bright),
        Stroke::new(1.0, color.gamma_multiply(0.25 + 0.45 * bright)),
        egui::StrokeKind::Inside,
    );
    let glyph = if m.glyph.is_empty() { m.title.chars().take(1).collect() } else { m.glyph.clone() };
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(19.0),
        color.gamma_multiply(0.55 + 0.45 * bright),
    );
}

fn state_pill(ui: &mut Ui, st: &Status, here: bool, starting: bool) {
    let (color, text) = match st.state {
        _ if here => (theme::OK, tr("это окно")),
        AppState::Running if st.health == Some(false) => (theme::WARN, tr("не отвечает")),
        AppState::Running => (theme::OK, tr("работает")),
        _ if starting => (theme::SIGNAL, tr("запускается…")),
        AppState::Stopped => (theme::TEXT3, tr("не запущена")),
        AppState::Foreign => (theme::WARN, tr("занято другой программой")),
        AppState::Missing => (theme::ERR, tr("не найдена")),
    };
    live_pill(ui, color, text, here || starting || st.state == AppState::Running);
}

/// Что нажали на карточке.
enum Act {
    None,
    Ask,
    Cancel,
    Open { confirmed: bool },
    GoTo(Tab),
}

fn app_card(ui: &mut Ui, m: &Manifest, st: &Status, ask: bool, note: Option<&Note>) -> Act {
    let mut act = Act::None;
    let here = st.pid == Some(std::process::id());
    let starting = matches!(note, Some(Note::Starting(_)));
    let id = egui::Id::unique(("app-card", &m.id));
    let live = here || st.state == AppState::Running;
    let bright = motion::toggle(ui.ctx(), id.with("live"), live, Dur::Slow);
    let color = tint(&m.color);
    elevated(ui, id, color, theme::BG1, |ui| {
        // одинаковая высота: ряд не прыгает, когда программа запускается
        ui.set_min_height(140.0);
        ui.horizontal(|ui| {
            badge(ui, m, color, bright);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&m.title).strong().size(15.0).color(theme::TEXT));
                    if let Some(port) = st.port {
                        ui.label(RichText::new(format!(":{port}")).monospace().small().color(theme::TEXT3))
                            .on_hover_text(trs(format!("слушает порт {port}")));
                    }
                });
                state_pill(ui, st, here, starting);
            });
        });
        ui.add_space(2.0);
        // колонки egui растягивают строки по ширине, а здесь это обычный текст
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.label(RichText::new(m.about_text()).color(theme::TEXT2));
        });
        ui.add_space(2.0);
        if ask {
            ui.label(RichText::new(tr("Программа может занять память и видеокарту. Открыть?")).color(theme::WARN));
            ui.horizontal(|ui| {
                if glow_button(ui, true, tr("Открыть")).clicked() {
                    act = Act::Open { confirmed: true };
                }
                if ui.button(tr("Отмена")).clicked() {
                    act = Act::Cancel;
                }
            });
            return;
        }
        ui.horizontal_wrapped(|ui| match refusal(m, st) {
            _ if here => {}
            None if starting => {
                ui.add_enabled(false, egui::Button::new(tr("Открыть")));
            }
            None => {
                if glow_button(ui, true, tr("Открыть")).clicked() {
                    act = if m.launch.policy == Policy::Confirm { Act::Ask } else { Act::Open { confirmed: false } };
                }
            }
            // программа терминала: в Link у неё своя вкладка
            Some(_) if m.id == "bfcode" => {
                if ui.button(tr("Перейти на вкладку BFCode")).clicked() {
                    act = Act::GoTo(Tab::Code);
                }
            }
            Some(Refusal::Running) => {}
            Some(_) if m.protected && st.state == AppState::Running => {
                muted(ui, tr("Служба: останавливают и запускают вручную"));
            }
            Some(r) => muted(ui, why(r, st)),
        });
        if let Some(Note::Failed(e)) = note {
            ui.label(RichText::new(e).color(theme::ERR));
        }
    });
    act
}

fn search_result(ui: &mut Ui, found: &Option<Result<usize, String>>) {
    match found {
        None => {}
        Some(Ok(0)) => muted(ui, tr("Новых программ не нашлось. Запустите нужную и повторите поиск.")),
        Some(Ok(n)) => muted(ui, trs(format!("Добавлено программ: {n}"))),
        Some(Err(e)) => {
            ui.label(RichText::new(format!("{}: {e}", tr("Не удалось записать манифест"))).color(theme::ERR));
        }
    }
}

fn empty(state: &mut State, ui: &mut Ui) {
    elevated(ui, egui::Id::unique("apps-empty"), theme::ACCENT, theme::BG1, |ui| {
        ui.label(RichText::new(tr("Программы ещё не описаны")).strong().size(15.0).color(theme::TEXT));
        muted(
            ui,
            tr("Link найдёт установленные программы BlackFox по ярлыкам и запущенным процессам и запишет о каждой \
                маленький файл — манифест. Его увидит и пульт Multi-Harness. Ничего не запускается."),
        );
        ui.add_space(4.0);
        if state.searching {
            ui.horizontal(|ui| {
                crate::widgets::working(ui);
                muted(ui, tr("Ищу программы…"));
            });
        } else if glow_button(ui, true, tr("Найти программы")).clicked() {
            state.search(ui.ctx());
        }
        search_result(ui, &state.found);
    });
}

/// Рисует вкладку; возвращает вкладку, на которую попросили перейти.
fn draw(state: &mut State, ui: &mut Ui) -> Option<Tab> {
    let ctx = ui.ctx().clone();
    title(ui, tr("Приложения"), tr("Программы BlackFox на этом ПК: что работает и что можно открыть."));
    let Some(rows) = state.rows.take() else {
        ui.horizontal(|ui| {
            crate::widgets::working(ui);
            muted(ui, tr("Смотрю, что запущено…"));
        });
        return None;
    };
    let mut go = None;
    if rows.is_empty() {
        empty(state, ui);
    } else {
        let columns = if ui.available_width() >= TWO_COLUMNS { 2 } else { 1 };
        for (r, row) in rows.chunks(columns).enumerate() {
            ui.columns(columns, |cols| {
                for (c, (m, st)) in row.iter().enumerate() {
                    let ui = &mut cols[c];
                    let shown = motion::stagger(&ctx, egui::Id::unique(("app-row", &m.id)), r * columns + c, Dur::Slow);
                    ui.multiply_opacity(shown);
                    ui.add_space(motion::offset(8.0) * (1.0 - shown));
                    let ask = state.ask.as_ref() == Some(&m.id);
                    match app_card(ui, m, st, ask, state.notes.get(&m.id)) {
                        Act::None => {}
                        Act::Ask => state.ask = Some(m.id.clone()),
                        Act::Cancel => state.ask = None,
                        Act::Open { confirmed } => state.open(&ctx, &m.id, confirmed),
                        Act::GoTo(tab) => go = Some(tab),
                    }
                }
            });
            ui.add_space(4.0);
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!state.searching, egui::Button::new(tr("Найти ещё программы"))).clicked() {
                state.search(&ctx);
            }
            if state.searching {
                crate::widgets::working(ui);
            }
            search_result(ui, &state.found);
        });
    }
    if !state.bad.is_empty() {
        ui.add_space(6.0);
        card(ui, |ui| {
            ui.label(RichText::new(tr("Манифесты с ошибками")).strong().color(theme::WARN));
            for line in &state.bad {
                muted(ui, line.as_str());
            }
        });
    }
    // ответ опроса приходит только в `receive`, так что список за это время не изменился
    state.rows = Some(rows);
    go
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    app.apps.receive(&ctx);
    if let Some(tab) = draw(&mut app.apps, ui) {
        app.tab = tab;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(id: &str, launch: &str, protected: bool) -> Manifest {
        Manifest::parse(&format!(
            r#"{{"schema":"blackfox.app.v1","id":"{id}","title":"{id}","exe":"C:\\Apps\\{id}.exe",
                "launch":{{"policy":"{launch}"}},"protected":{protected}}}"#
        ))
        .unwrap()
    }

    fn at(state: AppState) -> Status {
        Status { state, pid: Some(4), port: None, name: "x.exe".into(), health: None }
    }

    /// Один кадр: надписи и их места. `click` — щелчок мышью в этой точке.
    fn frame(ctx: &egui::Context, state: &mut State, time: f64, click: Option<egui::Pos2>) -> Vec<(String, egui::Rect)> {
        let mut input = egui::RawInput {
            time: Some(time),
            focused: true,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0))),
            ..Default::default()
        };
        if let Some(pos) = click {
            input.events.push(egui::Event::PointerMoved(pos));
            for pressed in [true, false] {
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
        }
        let mut out = ctx.run_ui(input, |ui| {
            draw(state, ui);
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for s in &out.shapes {
            collect(&s.shape, &mut texts);
        }
        texts
    }

    fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    #[test]
    fn only_what_may_be_opened_has_a_button_and_a_heavy_program_asks_first() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut state = State {
            rows: Some(vec![
                (manifest("heavy", "confirm", false), at(AppState::Stopped)),
                (manifest("working", "user", false), at(AppState::Running)),
                (manifest("service", "confirm", true), at(AppState::Stopped)),
                (manifest("gone", "user", false), at(AppState::Missing)),
            ]),
            ..State::default()
        };
        let mut t = 1.0;
        let mut next = |state: &mut State, click| {
            t += 1.0;
            frame(&ctx, state, t, click)
        };
        next(&mut state, None);
        let texts = next(&mut state, None);
        let buttons: Vec<_> = texts.iter().filter(|(s, _)| s == "Открыть").collect();
        assert_eq!(buttons.len(), 1, "{texts:?}");
        let pos = buttons[0].1.center();
        next(&mut state, Some(pos));
        // первый щелчок только спрашивает, ничего не запуская
        assert_eq!(state.ask.as_deref(), Some("heavy"));
        assert!(state.notes.is_empty());
        let texts = next(&mut state, None);
        let cancel = texts.iter().find(|(s, _)| s == "Отмена").expect("есть отказ").1.center();
        next(&mut state, Some(cancel));
        assert_eq!(state.ask, None);
        assert!(state.notes.is_empty());
    }

    #[test]
    fn an_empty_folder_offers_to_find_programs() {
        let _g = motion::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let mut state = State { rows: Some(vec![]), ..State::default() };
        frame(&ctx, &mut state, 1.0, None);
        let texts = frame(&ctx, &mut state, 2.0, None);
        assert!(texts.iter().any(|(s, _)| s == "Найти программы"), "{texts:?}");
    }
}
