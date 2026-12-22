//! Записи ленты: сообщения, карточки инструментов, живой ответ и кнопки «что дальше».

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use bflink_code::session::{AttachmentRef, EntryKind, Session, TranscriptEntry};
use bflink_code::util::format_ts;
use bflink_i18n::{tr, trs};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Label, Margin, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui,
};

use super::conversation::ConvAction;
use super::feed::{key, Row};
use super::live::{describe, parse_step, CardState, Draft, Kind, Live, Step, ToolCard};
use super::markdown;
use super::parts::{self, Glyph, Thumb, Thumbs};
use crate::motion::{self, Dur};
use crate::theme;
use crate::widgets::{glow_button, mix, pill, typing_dots};

const LINE_HEIGHT: f32 = 27.0;
/// Длинное сообщение (вставленный журнал) сворачивается до начала.
const LONG_CHARS: usize = 1_400;
const LONG_LINES: usize = 18;

/// То, что лента помнит между кадрами. В файл сессии ничего отсюда не попадает.
#[derive(Default)]
pub struct Look {
    pub md: markdown::Cache,
    pub thumbs: Thumbs,
    /// Карточка инструмента по записи шага.
    pub cards: HashMap<String, ToolCard>,
    /// Раскрытые блоки.
    pub open: HashSet<u64>,
    /// Сырой поток хода по записи ответа.
    pub raw: HashMap<String, String>,
    /// Записи, текст которых уже был на экране: проявлять их заново не нужно.
    pub calm: HashSet<u64>,
}

impl Look {
    pub fn keep_raw(&mut self, entry: String, raw: String) {
        if raw.trim().is_empty() {
            return;
        }
        // сырой текст нужен редко: хватит последних ходов
        if self.raw.len() >= 40 {
            self.raw.clear();
        }
        self.raw.insert(entry, raw);
    }

    pub fn toggle(&mut self, id: u64) {
        if !self.open.remove(&id) {
            self.open.insert(id);
        }
    }
}

pub enum Item {
    Entry(usize),
    /// Подряд идущие шаги, показанные одной строкой.
    Tools(Range<usize>),
    Live,
    Next,
}

impl Item {
    /// Первая запись сессии, показанная в этой строке.
    pub fn first(&self) -> Option<usize> {
        match self {
            Item::Entry(i) => Some(*i),
            Item::Tools(r) => Some(r.start),
            Item::Live | Item::Next => None,
        }
    }

    pub fn holds(&self, entry: usize) -> bool {
        match self {
            Item::Entry(i) => *i == entry,
            Item::Tools(r) => r.contains(&entry),
            Item::Live | Item::Next => false,
        }
    }
}

/// Ключ записи в ленте.
pub fn entry_key(id: &str) -> u64 {
    key(("entry", id))
}

/// По этому числу лента узнаёт, что состав записей изменился.
pub fn stamp(s: &Session, look: &Look, busy: bool) -> u64 {
    key((
        s.entries.len(),
        s.entries.first().map(|e| &e.id),
        s.entries.last().map(|e| &e.id),
        busy,
        s.next_steps.is_some(),
        look.cards.len(),
    ))
}

pub fn layout(s: &Session, look: &Look, busy: bool) -> (Vec<Item>, Vec<Row>) {
    let (mut items, mut rows) = (Vec::new(), Vec::new());
    let mut prev: Option<EntryKind> = None;
    let mut i = 0;
    while i < s.entries.len() {
        let e = &s.entries[i];
        let gap = match (&prev, &e.kind) {
            (None, _) => 6.0,
            (Some(EntryKind::Step | EntryKind::Reasoning), EntryKind::Step | EntryKind::Reasoning) => 2.0,
            (_, EntryKind::User) => 24.0,
            (_, EntryKind::Chapter) => 20.0,
            _ => 12.0,
        };
        prev = Some(e.kind.clone());
        let mut end = i + 1;
        if let Some(kind) = tool_kind(e) {
            while kind.groups()
                && s.entries.get(end).is_some_and(|n| {
                    tool_kind(n).is_some_and(Kind::groups) && look.cards.get(&n.id).is_none_or(|c| c.note.is_empty())
                })
            {
                end += 1;
            }
            items.push(Item::Tools(i..end));
            rows.push(Row { key: entry_key(&e.id), guess: LINE_HEIGHT, gap });
        } else {
            items.push(Item::Entry(i));
            rows.push(Row { key: entry_key(&e.id), guess: guess(e), gap });
        }
        i = end;
    }
    if busy {
        items.push(Item::Live);
        rows.push(Row { key: key("live"), guess: 34.0, gap: 12.0 });
    } else if s.next_steps.is_some() {
        items.push(Item::Next);
        rows.push(Row { key: key(("next", s.entries.len())), guess: 70.0, gap: 16.0 });
    }
    (items, rows)
}

fn tool_kind(e: &TranscriptEntry) -> Option<Kind> {
    let step = (e.kind == EntryKind::Step).then(|| parse_step(&e.text)).flatten()?;
    Some(describe(step.action).0)
}

fn guess(e: &TranscriptEntry) -> f32 {
    if e.kind == EntryKind::Reasoning {
        return LINE_HEIGHT;
    }
    let lines = (e.text.len() as f32 / 150.0).ceil().max(e.text.matches('\n').count() as f32 + 1.0);
    let lines = if e.kind == EntryKind::User { lines.min(LONG_LINES as f32) } else { lines };
    lines * 22.0 + 40.0
}

pub struct Canvas<'a> {
    pub session: &'a Session,
    pub look: &'a mut Look,
    pub live: Option<&'a mut Live>,
    pub busy: bool,
    pub actions: &'a mut Vec<ConvAction>,
}

/// Строка инструмента или другого сворачиваемого блока.
struct Line<'a> {
    glyph: Glyph,
    title: &'a str,
    arg: &'a str,
    /// Путь обрезается слева: важен конец.
    path: bool,
    right: String,
    state: Mark,
    opens: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    None,
    Running,
    Failed,
    Stopped,
}

impl Canvas<'_> {
    /// Рисует запись; возвращает, на сколько выросла её часть выше экрана.
    pub fn draw(&mut self, ui: &mut Ui, item: &Item) -> f32 {
        ui.spacing_mut().item_spacing.y = 6.0;
        match item {
            Item::Entry(i) => {
                let session = self.session;
                let Some(e) = session.entries.get(*i) else { return 0.0 };
                self.entry(ui, e, *i + 1 == session.entries.len());
                return self.look.md.take_shift(entry_key(&e.id));
            }
            Item::Tools(range) => self.tools(ui, range.clone()),
            Item::Live => self.live(ui),
            Item::Next => self.next(ui),
        }
        0.0
    }

    fn entry(&mut self, ui: &mut Ui, e: &TranscriptEntry, last: bool) {
        let id = entry_key(&e.id);
        match e.kind {
            EntryKind::User => self.user(ui, e, id),
            EntryKind::Assistant => self.assistant(ui, e, id),
            EntryKind::Chapter => chapter(ui, &e.text),
            EntryKind::Reasoning => {
                let line = Line {
                    glyph: Glyph::Tool(Kind::Other),
                    title: tr("Рассуждения"),
                    arg: "",
                    path: false,
                    right: String::new(),
                    state: Mark::None,
                    opens: true,
                };
                self.fold(ui, id, line, |me, ui| {
                    me.look.md.plain(ui, id, &e.text, 12.5, theme::TEXT3);
                });
            }
            EntryKind::Insight => {
                note(ui, theme::WARN, |ui| {
                    ui.label(parts::strong(ui, tr("Пояснение"), 12.0).color(theme::WARN));
                    self.look.md.show(ui, id, &e.text);
                });
            }
            EntryKind::Error => {
                note(ui, theme::ERR, |ui| {
                    ui.label(parts::strong(ui, tr("Ошибка"), 12.0).color(theme::ERR));
                    self.look.md.plain(ui, id, &e.text, 13.5, theme::TEXT);
                    if last && !self.busy {
                        let asked = self.session.entries.iter().rev().find(|x| x.kind == EntryKind::User);
                        if let Some(q) = asked.filter(|q| !q.text.is_empty()) {
                            if ui.button(tr("Повторить запрос")).clicked() {
                                self.actions.push(ConvAction::RunPrompt(self.session.id.clone(), q.text.clone()));
                            }
                        }
                    }
                });
            }
            EntryKind::CompactMarker | EntryKind::System | EntryKind::Step => {
                self.look.md.plain(ui, id, &e.text, 12.0, theme::TEXT3);
            }
            EntryKind::AgentMessage => {
                note(ui, theme::OK, |ui| {
                    let from = e.agent_from.as_deref().unwrap_or(tr("агент"));
                    let title = trs(format!("Отчёт от сессии {from}"));
                    ui.label(parts::strong(ui, title, 12.0).color(theme::OK));
                    self.look.md.show(ui, id, &e.text);
                });
            }
            EntryKind::SideSession => self.side(ui, e, id),
        }
    }

    fn user(&mut self, ui: &mut Ui, e: &TranscriptEntry, id: u64) {
        let r = egui::Frame::new()
            .fill(theme::BG2)
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !e.attachments.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for att in &e.attachments {
                            attachment(ui, &mut self.look.thumbs, att);
                        }
                    });
                }
                if e.text.is_empty() {
                    return;
                }
                let start = beginning(&e.text);
                let open = self.look.open.contains(&id);
                let shown = if open { &e.text } else { start };
                // вставленный код с «#» и «*» — не разметка; она начинается с обратной кавычки
                if e.text.contains('`') {
                    self.look.md.show(ui, id, shown);
                } else {
                    self.look.md.plain(ui, id, shown, 14.0, theme::TEXT);
                }
                if start.len() < e.text.len() {
                    let lines = e.text.lines().count();
                    let text = if open {
                        tr("Свернуть").to_string()
                    } else {
                        trs(format!("Показать целиком (строк: {lines})"))
                    };
                    if parts::quiet(ui, Some(Glyph::Chevron(if open { -1.0 } else { 1.0 })), &text, "").clicked() {
                        self.look.toggle(id);
                    }
                }
            })
            .response;
        // время и копирование всплывают в углу и не занимают места
        let hover = ui.rect_contains_pointer(r.rect);
        let t = motion::toggle(ui.ctx(), ui.scope_id().with("tools"), hover, Dur::Fast);
        if t > 0.0 && ui.is_rect_visible(r.rect) {
            corner(ui, r.rect, t, &format_ts(e.timestamp), &e.text);
        }
    }

    fn assistant(&mut self, ui: &mut Ui, e: &TranscriptEntry, id: u64) {
        // если модель так и не вызвала инструмент верно, её JSON приходит как ответ
        if e.text.contains('{') && (e.text.contains("\"action\"") || e.text.contains("\"tool\"")) {
            let draft = Draft::of(&e.text);
            if let Some(call) = &draft.call {
                let text = if draft.answer().is_empty() { &draft.prose } else { draft.answer() };
                if !text.trim().is_empty() {
                    self.look.md.show(ui, id, text);
                }
                if call.message.is_none() {
                    let (kind, _, title) = describe(&call.action);
                    let line = Line {
                        glyph: Glyph::Tool(kind),
                        title,
                        arg: &call.arg,
                        path: true,
                        right: tr("не выполнено").into(),
                        state: Mark::Stopped,
                        opens: false,
                    };
                    line_ui(ui, line, false);
                }
            } else {
                self.look.md.show(ui, id, &e.text);
            }
        } else {
            self.look.md.show(ui, id, &e.text);
        }
        if e.offer_save_scratch && self.session.is_scratch() && ui.button(tr("Сохранить файлы в постоянное место…")).clicked() {
            self.actions.push(ConvAction::OpenSaveScratch(self.session.id.clone()));
        }
        let raw_id = key(("raw", id));
        let raw_open = self.look.open.contains(&raw_id);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.set_height(24.0);
            copy(ui, &e.text);
            if self.look.raw.contains_key(&e.id) {
                let tip = tr("Всё, что модель написала за ход, без обработки");
                if parts::quiet(ui, Some(Glyph::Chevron(raw_open as u8 as f32)), tr("Подробно"), tip).clicked() {
                    self.look.toggle(raw_id);
                }
            }
            ui.add_space(6.0);
            ui.label(RichText::new(format_ts(e.timestamp)).size(11.0).color(theme::TEXT3));
        });
        let Look { raw, md, .. } = &mut *self.look;
        parts::reveal(ui, ui.scope_id().with("raw"), raw_open, |ui| {
            if let Some(raw) = raw.get(&e.id) {
                sheet(ui, |ui| md.mono(ui, raw_id, raw, theme::TEXT3));
            }
        });
    }

    fn side(&mut self, ui: &mut Ui, e: &TranscriptEntry, id: u64) {
        let Some(card) = &e.side_card else {
            self.look.md.plain(ui, id, &e.text, 13.5, theme::TEXT);
            return;
        };
        note(ui, theme::ACCENT, |ui| {
            ui.label(parts::strong(ui, trs(format!("Новая задача: {}", card.title)), 13.5));
            if !card.reason.is_empty() {
                ui.add(Label::new(RichText::new(&card.reason).color(theme::TEXT3)).wrap());
            }
            self.look.md.plain(ui, id, &card.prompt, 13.0, theme::TEXT2);
            if let Some(rep) = &card.report {
                ui.add(Label::new(RichText::new(trs(format!("Отчёт: {rep}"))).color(theme::OK)).wrap());
            }
            ui.horizontal(|ui| {
                if card.status == "suggested" {
                    if glow_button(ui, true, tr("Запустить отдельно")).clicked() {
                        self.actions.push(ConvAction::SpawnSide(self.session.id.clone(), card.clone()));
                    }
                    if ui.button(tr("Сделай здесь")).clicked() {
                        let (session, card_id) = (self.session.id.clone(), card.id.clone());
                        self.actions.push(ConvAction::DoSideInline(session, card_id, card.prompt.clone()));
                    }
                } else {
                    let status = match card.status.as_str() {
                        "running" => tr("выполняется"),
                        "done" => tr("готово"),
                        "inline" => tr("здесь"),
                        other => other,
                    };
                    pill(ui, theme::SIGNAL, status);
                }
            });
        });
    }

    // -------------------------------------------------------- инструменты

    fn tools(&mut self, ui: &mut Ui, range: Range<usize>) {
        ui.spacing_mut().item_spacing.y = 2.0;
        let session = self.session;
        let steps = &session.entries[range];
        let Some(first) = steps.first() else { return };
        if let Some(note) = self.look.cards.get(&first.id).map(|c| c.note.clone()).filter(|n| !n.trim().is_empty()) {
            self.look.md.show(ui, key(("note", &first.id)), &note);
            ui.add_space(4.0);
        }
        if steps.len() == 1 {
            self.tool(ui, first);
            return;
        }
        let id = key(("group", &first.id));
        let parsed: Vec<_> = steps.iter().filter_map(|s| parse_step(&s.text)).collect();
        let running = steps.iter().rev().find_map(|s| self.look.cards.get(&s.id).filter(|c| c.running()));
        let failed = steps.iter().filter(|s| self.look.cards.get(&s.id).is_some_and(ToolCard::failed)).count();
        let found = parsed.iter().filter(|p| describe(p.action).0 == Kind::Search).count();
        let read = parsed.len() - found;
        let title = match (running, read, found) {
            (Some(c), ..) => describe(&c.action).1.to_string(),
            (None, _, 0) => trs(format!("Прочитано: {read}")),
            (None, 0, _) => trs(format!("Поисков: {found}")),
            _ => trs(format!("Прочитано: {read}, поисков: {found}")),
        };
        // в строке шага аргумент бывает не у всех действий, в карточке он есть всегда
        let names: Vec<&str> = steps
            .iter()
            .filter_map(|s| {
                let card = self.look.cards.get(&s.id).map(|c| c.arg.as_str()).filter(|a| !a.is_empty());
                card.or_else(|| parse_step(&s.text).map(|p| p.arg))
            })
            .map(short_name)
            .filter(|n| !matches!(*n, "" | "."))
            .collect();
        let arg = match running {
            Some(c) => c.arg.clone(),
            None => names.join(", "),
        };
        let line = Line {
            glyph: Glyph::Tool(if read > 0 { Kind::Read } else { Kind::Search }),
            title: &title,
            arg: &arg,
            path: running.is_some(),
            right: match (running.is_some(), failed) {
                (true, _) => steps.len().to_string(),
                (_, 0) => String::new(),
                _ => trs(format!("ошибок: {failed}")),
            },
            state: match (running.is_some(), failed) {
                (true, _) => Mark::Running,
                (_, 0) => Mark::None,
                _ => Mark::Failed,
            },
            opens: true,
        };
        self.fold(ui, id, line, |me, ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for s in steps {
                ui.push_id(&s.id, |ui| me.tool(ui, s));
            }
        });
    }

    fn tool(&mut self, ui: &mut Ui, step: &TranscriptEntry) {
        let Some(Step { who, action, arg: short }) = parse_step(&step.text) else { return };
        let (kind, doing, done) = describe(action);
        let id = key(("tool", &step.id));
        let card = self.look.cards.get(&step.id);
        let arg = card.map_or(short, |c| if c.arg.is_empty() { short } else { &c.arg }).to_string();
        let preview = card.map(|c| c.preview.clone()).unwrap_or_default();
        let (title, right, state) = match card.map(|c| c.state) {
            Some(CardState::Running) => {
                let secs = card.map_or(0, |c| c.since.elapsed().as_secs());
                (doing, if secs >= 2 { seconds(secs * 1_000) } else { String::new() }, Mark::Running)
            }
            Some(CardState::Done { ok, millis }) => (done, seconds(millis), if ok { Mark::None } else { Mark::Failed }),
            Some(CardState::Stopped) => (done, tr("остановлено").into(), Mark::Stopped),
            None => (done, String::new(), Mark::None),
        };
        let title = if who.is_empty() { title.to_string() } else { format!("{who} · {title}") };
        let line = Line {
            glyph: Glyph::Tool(kind),
            title: &title,
            arg: arg.lines().next().unwrap_or(""),
            path: matches!(kind, Kind::Read | Kind::Edit),
            right,
            state,
            opens: !preview.is_empty() || arg.len() > 60,
        };
        self.fold(ui, id, line, |me, ui| {
            sheet(ui, |ui| {
                if arg.len() > 60 || arg.contains('\n') {
                    me.look.md.mono(ui, key(("arg", id)), &arg, theme::TEXT);
                }
                if !preview.is_empty() {
                    let is_diff = matches!(kind, Kind::Edit | Kind::Git) && preview.contains("\n@@");
                    if is_diff {
                        me.look.md.diff(ui, key(("out", id)), &preview);
                    } else {
                        me.look.md.mono(ui, key(("out", id)), &preview, theme::TEXT2);
                    }
                }
            });
        });
    }

    /// Строка, под которой раскрывается содержимое.
    fn fold(&mut self, ui: &mut Ui, id: u64, line: Line, body: impl FnOnce(&mut Self, &mut Ui)) {
        let (opens, open) = (line.opens, self.look.open.contains(&id));
        if line_ui(ui, line, open).clicked() && opens {
            self.look.toggle(id);
        }
        let place = ui.scope_id().with(("fold", id));
        parts::reveal(ui, place, opens && open, |ui| {
            let (at, width) = (ui.cursor().min, ui.available_width());
            let mut inner = parts::child_at(ui, "body", at + vec2(24.0, 2.0), width - 24.0);
            body(self, &mut inner);
            let bottom = inner.min_rect().bottom() + 6.0;
            ui.advance_cursor_after_rect(Rect::from_min_max(at, pos2(at.x + width, bottom)));
        });
    }

    // -------------------------------------------------------- живой ответ

    fn live(&mut self, ui: &mut Ui) {
        let Look { md, cards, .. } = &mut *self.look;
        let Some(live) = self.live.as_deref_mut() else {
            waiting(ui, tr("Думает"), 0);
            return;
        };
        let tool_runs = live.open.iter().any(|(_, e)| cards.get(e).is_some_and(ToolCard::running));
        let secs = live.started.elapsed().as_secs();
        let thought = tail(live.thought(), 420).to_string();
        let draft = live.draft();
        let text = if draft.answer().is_empty() { &draft.prose } else { draft.answer() }.trim().to_string();
        let call = draft.call.clone().filter(|c| c.message.is_none() && c.action != "done");
        let answering = draft.call.as_ref().is_some_and(|c| c.message.is_some());
        let what = match (&call, tool_runs) {
            (Some(_), _) => tr("Готовит действие"),
            (None, true) => tr("Ждёт инструмент"),
            _ if answering || !text.is_empty() => tr("Пишет ответ"),
            _ if !thought.is_empty() => tr("Рассуждает"),
            _ => tr("Думает"),
        };
        if !thought.is_empty() && text.is_empty() && call.is_none() {
            md.plain(ui, key("live-thought"), &thought, 12.5, theme::TEXT3);
        }
        if !text.is_empty() {
            md.show(ui, key("live-text"), &text);
        }
        if let Some(call) = &call {
            // черновик выглядит как карточка: когда инструмент начнётся, она встанет на это же место
            let (kind, doing, _) = describe(&call.action);
            let line = Line {
                glyph: Glyph::Tool(kind),
                title: if call.action.is_empty() { tr("Выбирает инструмент") } else { doing },
                arg: &call.arg,
                path: matches!(kind, Kind::Read | Kind::Edit),
                right: if call.size > 1_024 { bflink_code::util::fmt_bytes(call.size as u64) } else { String::new() },
                state: Mark::Running,
                opens: false,
            };
            line_ui(ui, line, false);
        }
        let show_raw = live.show_raw;
        let flip = ui
            .horizontal(|ui| {
                ui.set_height(24.0);
                typing_dots(ui, theme::SIGNAL);
                ui.label(RichText::new(what).size(12.5).color(theme::TEXT2));
                if secs >= 3 {
                    ui.label(RichText::new(seconds(secs * 1_000)).size(12.0).color(theme::TEXT3));
                }
                let tip = tr("Показать поток модели как есть");
                !live.raw.is_empty()
                    && parts::quiet(ui, Some(Glyph::Chevron(show_raw as u8 as f32)), tr("Подробно"), tip).clicked()
            })
            .inner;
        if flip {
            live.show_raw = !show_raw;
        }
        parts::reveal(ui, ui.scope_id().with("raw"), show_raw, |ui| {
            sheet(ui, |ui| md.mono(ui, key("live-raw"), tail(&live.raw, 3_000), theme::TEXT3));
        });
    }

    fn next(&mut self, ui: &mut Ui) {
        let Some(ns) = &self.session.next_steps else { return };
        if !ns.summary.is_empty() {
            ui.add(Label::new(RichText::new(&ns.summary).size(13.0).color(theme::TEXT2)).wrap());
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for (i, btn) in ns.actions.iter().enumerate() {
                let clicked = if i == 0 {
                    glow_button(ui, true, &btn.label).clicked()
                } else {
                    ui.button(&btn.label).clicked()
                };
                if clicked {
                    self.actions.push(ConvAction::RunPrompt(self.session.id.clone(), btn.prompt.clone()));
                }
            }
        });
    }
}

// ------------------------------------------------------------ детали

fn line_ui(ui: &mut Ui, l: Line, open: bool) -> Response {
    let sense = if l.opens { Sense::click() } else { Sense::hover() };
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), LINE_HEIGHT), sense);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), l.title));
    if !ui.is_rect_visible(rect) {
        return r;
    }
    let r = if l.opens { r.on_hover_cursor(CursorIcon::PointingHand) } else { r };
    let hover = motion::toggle(ui.ctx(), r.id.with("hover"), l.opens && (r.hovered() || r.has_focus()), Dur::Fast);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), theme::BG2.gamma_multiply(hover * 0.9));
    let mid = rect.center().y;
    let (tint, title_color) = match l.state {
        Mark::Running => (theme::SIGNAL, theme::TEXT),
        Mark::Failed => (theme::ERR, theme::TEXT2),
        _ => (theme::TEXT3, theme::TEXT2),
    };
    let mut x = rect.left() + 6.0;
    parts::paint(p, Rect::from_center_size(pos2(x + 6.0, mid), vec2(13.5, 13.5)), l.glyph, tint);
    x += 20.0;
    let title = p.layout_no_wrap(l.title.to_string(), FontId::proportional(13.0), title_color);
    let title_width = title.size().x;
    p.galley(pos2(x, mid - title.size().y * 0.5), title, title_color);
    x += title_width + 8.0;

    let mut end = rect.right() - 6.0;
    if l.opens {
        let turn = motion::toggle(ui.ctx(), r.id.with("turn"), open, Dur::Base);
        let color = theme::TEXT3.gamma_multiply(0.55 + 0.45 * hover);
        parts::paint(p, Rect::from_center_size(pos2(end - 6.0, mid), vec2(12.0, 12.0)), Glyph::Chevron(turn), color);
    }
    // место под стрелку занято всегда, чтобы время стояло ровным столбцом
    end -= 18.0;
    match l.state {
        Mark::Running => {
            let at = Rect::from_center_size(pos2(end - 6.0, mid), vec2(14.0, 14.0));
            let mut spot = ui.new_child(egui::UiBuilder::new().id_salt("spin").max_rect(at));
            parts::spinner(&mut spot, 14.0, theme::SIGNAL);
            end -= 20.0;
        }
        Mark::Failed => {
            parts::paint(p, Rect::from_center_size(pos2(end - 6.0, mid), vec2(12.0, 12.0)), Glyph::Cross, theme::ERR);
            end -= 18.0;
        }
        Mark::Stopped => {
            parts::paint(p, Rect::from_center_size(pos2(end - 6.0, mid), vec2(12.0, 12.0)), Glyph::Stop, theme::TEXT3);
            end -= 18.0;
        }
        Mark::None => {}
    }
    let p = ui.painter();
    if !l.right.is_empty() {
        let color = if l.state == Mark::Failed { theme::ERR } else { theme::TEXT3 };
        end = p.text(pos2(end, mid), Align2::RIGHT_CENTER, &l.right, FontId::proportional(11.5), color).left() - 8.0;
    }
    if !l.arg.is_empty() && end - x > 24.0 {
        let font = FontId::monospace(12.0);
        let glyph = ui.fonts_mut(|f| f.glyph_width(&font, 'M')).max(1.0);
        let arg = fit(l.arg, ((end - x) / glyph) as usize, l.path);
        ui.painter().text(pos2(x, mid + 0.5), Align2::LEFT_CENTER, arg, font, theme::TEXT3);
    }
    r
}

/// Укорачивает подпись: у пути важен конец, у команды — начало.
fn fit(s: &str, max: usize, path: bool) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    if max < 4 {
        return String::new();
    }
    if !path {
        return s.chars().take(max - 1).chain(['…']).collect();
    }
    let skip = n - (max - 1);
    let from = s.char_indices().nth(skip).map_or(0, |(i, _)| i);
    // начинаем с целого имени папки, если оно помещается
    let from = s[from..].find(['/', '\\']).map_or(from, |i| from + i);
    format!("…{}", &s[from..])
}

fn short_name(arg: &str) -> &str {
    arg.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(arg)
}

/// Длительность для человека. Мгновенное не подписываем.
pub fn seconds(millis: u64) -> String {
    match millis {
        0..=99 => String::new(),
        100..=9_949 => trs(format!("{:.1} с", millis as f64 / 1_000.0)),
        9_950..=59_999 => trs(format!("{} с", (millis + 500) / 1_000)),
        _ => trs(format!("{} мин {} с", millis / 60_000, millis % 60_000 / 1_000)),
    }
}

fn beginning(text: &str) -> &str {
    let by_lines = text.match_indices('\n').nth(LONG_LINES - 1).map_or(text.len(), |(i, _)| i);
    let by_chars = text.char_indices().nth(LONG_CHARS).map_or(text.len(), |(i, _)| i);
    let cut = by_lines.min(by_chars);
    // пару строк прятать незачем
    if text[cut..].len() < 160 && text[cut..].matches('\n').count() < 4 {
        return text;
    }
    text[..cut].trim_end()
}

fn tail(s: &str, max: usize) -> &str {
    let n = s.chars().count();
    if n <= max {
        return s;
    }
    let from = s.char_indices().nth(n - max).map_or(0, |(i, _)| i);
    // со следующего целого слова
    s[from..].find(char::is_whitespace).map_or(&s[from..], |i| s[from + i..].trim_start())
}

fn waiting(ui: &mut Ui, what: &str, secs: u64) {
    ui.horizontal(|ui| {
        ui.set_height(24.0);
        typing_dots(ui, theme::SIGNAL);
        ui.label(RichText::new(what).size(12.5).color(theme::TEXT2));
        ui.label(RichText::new(seconds(secs * 1_000)).size(12.0).color(theme::TEXT3));
    });
}

/// Подложка для вывода инструмента.
fn sheet(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(theme::BG_INPUT)
        .stroke(Stroke::new(1.0, theme::LINE))
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            add(ui);
        });
}

/// Врезка: пояснение, ошибка, отчёт другой сессии.
fn note(ui: &mut Ui, tint: Color32, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(mix(theme::BG1, tint, 0.06))
        .stroke(Stroke::new(1.0, mix(theme::LINE, tint, 0.28)))
        .corner_radius(CornerRadius::same(theme::RADIUS))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

fn chapter(ui: &mut Ui, title: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let font = parts::bold(ui.ctx(), 13.0);
    let text = ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, title, font, theme::TEXT2);
    if text.right() + 12.0 < rect.right() {
        ui.painter().hline(text.right() + 12.0..=rect.right(), rect.center().y, Stroke::new(1.0, theme::LINE));
    }
}

/// Кнопка копирования с подтверждением.
fn copy(ui: &mut Ui, text: &str) {
    let id = ui.scope_id().with("copied");
    let now = ui.input(|i| i.time);
    let copied = ui.ctx().data(|d| d.get_temp::<f64>(id)).is_some_and(|t| now - t < 1.6);
    let glyph = if copied { Glyph::Check } else { Glyph::Copy };
    if parts::icon_button(ui, glyph, if copied { tr("Скопировано") } else { tr("Копировать") }, false).clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.ctx().data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(1_650));
    }
}

fn corner(ui: &mut Ui, bubble: Rect, t: f32, time: &str, text: &str) {
    let galley = ui.painter().layout_no_wrap(time.to_string(), FontId::proportional(11.0), theme::TEXT3);
    let size = vec2(galley.size().x + 44.0, 26.0);
    let rect = Rect::from_min_size(pos2(bubble.right() - size.x - 6.0, bubble.top() + 5.0), size);
    let mut over = ui.new_child(egui::UiBuilder::new().id_salt("corner").max_rect(rect));
    over.multiply_opacity(t);
    over.painter().rect_filled(rect, CornerRadius::same(6), theme::BG2);
    over.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y * 0.5), galley, theme::TEXT3);
    let button = Rect::from_min_size(pos2(rect.right() - 28.0, rect.top()), vec2(28.0, 26.0));
    let mut spot = over.new_child(egui::UiBuilder::new().id_salt("copy").max_rect(button));
    copy(&mut spot, text);
}

/// Вложение в сообщении. Место под картинку занято сразу: когда она загрузится, лента не прыгнет.
pub fn attachment(ui: &mut Ui, thumbs: &mut Thumbs, att: &AttachmentRef) {
    egui::Frame::new()
        .fill(theme::BG1)
        .stroke(Stroke::new(1.0, theme::LINE2))
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::symmetric(6, 5))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                if att.kind == "image" {
                    picture(ui, thumbs, Path::new(&att.path), vec2(140.0, 92.0));
                }
                ui.set_max_width(220.0);
                ui.add(Label::new(RichText::new(&att.name).size(12.5).color(theme::TEXT)).truncate());
                if !att.summary.is_empty() {
                    ui.add(Label::new(RichText::new(&att.summary).size(11.0).color(theme::TEXT3)).truncate());
                }
            });
        });
}

/// Миниатюра в рамке постоянного размера.
pub fn picture(ui: &mut Ui, thumbs: &mut Thumbs, path: &Path, size: egui::Vec2) {
    let (rect, r) = ui.allocate_exact_size(size, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let round = CornerRadius::same(5);
    match thumbs.get(path, (size.max_elem() * 2.0) as u32) {
        Thumb::Ready(tex) => {
            let source = tex.resolution_vec2();
            let k = (size.x / source.x).min(size.y / source.y).min(1.0);
            let shown = motion::toggle(ui.ctx(), r.id.with("shown"), true, Dur::Slow);
            egui::Image::new(&tex)
                .corner_radius(round)
                .tint(Color32::WHITE.gamma_multiply(shown))
                .paint_at(ui, Rect::from_center_size(rect.center(), source * k));
        }
        state => {
            ui.painter().rect(rect, round, theme::BG2, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
            let color = if matches!(state, Thumb::Failed) { theme::ERR } else { theme::TEXT3 };
            let mark = Rect::from_center_size(rect.center(), vec2(18.0, 18.0).min(size * 0.7));
            parts::paint(ui.painter(), mark, Glyph::Tool(Kind::Image), color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(kinds: &[(EntryKind, &str)]) -> Session {
        let mut s = Session::new("t", None);
        s.entries.clear();
        for (k, t) in kinds {
            s.push(k.clone(), *t);
        }
        s
    }

    fn shape(s: &Session, look: &Look, busy: bool) -> Vec<String> {
        layout(s, look, busy)
            .0
            .iter()
            .map(|i| match i {
                Item::Entry(n) => format!("e{n}"),
                Item::Tools(r) => format!("t{}-{}", r.start, r.end),
                Item::Live => "live".into(),
                Item::Next => "next".into(),
            })
            .collect()
    }

    #[test]
    fn reads_fold_into_one_line_and_edits_do_not() {
        let s = session(&[
            (EntryKind::User, "привет"),
            (EntryKind::Step, "1 · read src/a.rs"),
            (EntryKind::Step, "2 · grep fn main"),
            (EntryKind::Step, "3 · edit src/a.rs"),
            (EntryKind::Step, "4 · edit src/b.rs"),
            (EntryKind::Step, "Хук after_edit: ок"),
            (EntryKind::Step, "5 · read src/a.rs"),
        ]);
        let mut look = Look::default();
        assert_eq!(shape(&s, &look, true), ["e0", "t1-3", "t3-4", "t4-5", "e5", "t6-7", "live"]);
        // модель что-то сказала перед вторым чтением — его строка стоит отдельно, под текстом
        look.cards.insert(
            s.entries[2].id.clone(),
            ToolCard {
                action: "grep".into(),
                arg: String::new(),
                state: CardState::Running,
                preview: String::new(),
                note: "Теперь поищу".into(),
                since: std::time::Instant::now(),
            },
        );
        assert_eq!(shape(&s, &look, false)[1..3], ["t1-2", "t2-3"]);
    }

    #[test]
    fn row_keys_are_unique_and_survive_growth() {
        let mut s = session(&[(EntryKind::Step, "1 · read a"), (EntryKind::Assistant, "x")]);
        let look = Look::default();
        let before: Vec<u64> = layout(&s, &look, true).1.iter().map(|r| r.key).collect();
        s.push(EntryKind::Step, "2 · read b");
        let after: Vec<u64> = layout(&s, &look, true).1.iter().map(|r| r.key).collect();
        assert_eq!(before[..2], after[..2]);
        assert_eq!(after.iter().collect::<HashSet<_>>().len(), after.len());
        assert_ne!(stamp(&s, &look, true), stamp(&s, &look, false));
    }

    #[test]
    fn labels_shorten_where_it_matters_least() {
        assert_eq!(fit("src/views/code/feed.rs", 40, true), "src/views/code/feed.rs");
        assert_eq!(fit("src/views/code/feed.rs", 15, true), "…/code/feed.rs");
        assert_eq!(fit("cargo test --offline", 11, false), "cargo test…");
        assert_eq!(fit("очень/длинное_имя_файла", 6, true), "…файла");
        assert_eq!(fit("abcdef", 2, true), "");
        assert_eq!(seconds(40), "");
        assert_eq!(seconds(1_240), "1.2 с");
        assert_eq!(seconds(125_000), "2 мин 5 с");
    }

    #[test]
    fn only_really_long_messages_are_cut() {
        assert_eq!(beginning("коротко"), "коротко");
        let lines = "строка\n".repeat(200);
        assert!(beginning(&lines).lines().count() <= LONG_LINES);
        let nearly = "строка\n".repeat(LONG_LINES + 2);
        assert_eq!(beginning(&nearly), nearly);
        assert_eq!(tail("раз два три", 6), "три");
    }
}
