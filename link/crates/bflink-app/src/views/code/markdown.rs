//! Markdown в переписке. Текст разбирается один раз, раскладка блоков помнит высоты, и на
//! экран попадают только видимые блоки: длинный ответ стоит столько же, сколько короткий.
//!
//! Это не полный CommonMark, а то, чем пишут модели и люди в чате. Перенос строки
//! сохраняется, HTML не исполняется, незакрытые знаки остаются текстом.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use eframe::egui::{
    self, pos2, text::LayoutJob, text_selection::LabelSelectionState, vec2, Align, Color32, CornerRadius,
    CursorIcon, FontId, Label, Layout as UiLayout, Margin, Pos2, Rect, Response, Shape, Stroke, StrokeKind,
    TextFormat, Ui, UiBuilder, WidgetText,
};

use super::highlight;
use super::parts::{self, Glyph, TALL};
use crate::theme;

const PROSE: Color32 = Color32::from_rgb(0xdd, 0xe0, 0xf1);
const SIZE: f32 = 14.0;
const LINE: f32 = 21.0;
const CODE_SIZE: f32 = 12.5;
const CODE_LINE: f32 = 18.0;
/// Абзац длиннее делится на части: раскладывать мегабайт одним куском — это секунды.
const PARA_MAX: usize = 3_000;
/// Строка кода длиннее переносится (в буфер обмена код копируется без изменений).
const CODE_COLS: usize = 1_000;
const CHUNK_LINES: usize = 40;
const TABLE_ROWS: usize = 60;
const TABLE_COLS: usize = 24;
/// До стольких блоков высоты снимаются сразу все, дальше — оценка до прихода на экран.
const EAGER: usize = 400;

// ------------------------------------------------------------ модель

pub struct Doc {
    blocks: Vec<Block>,
}

struct Block {
    indent: u8,
    quote: u8,
    /// Продолжение предыдущего блока: без отступа сверху.
    tight: bool,
    kind: Kind,
}

enum Kind {
    Text(Rich),
    Heading(u8, Rich),
    Item(Marker, Rich),
    Code(Code),
    Table(Table),
    Rule,
}

#[derive(Debug, Clone, PartialEq)]
enum Marker {
    Bullet,
    Number(String),
    Task(bool),
}

struct Rich {
    job: Arc<LayoutJob>,
    /// Символы ссылки и её адрес.
    links: Vec<(Range<usize>, String)>,
}

struct Code {
    label: String,
    text: String,
    chunks: Vec<Arc<LayoutJob>>,
    lines: usize,
    columns: usize,
}

/// Длинная таблица разбита на части с общей шириной столбцов (`group`).
struct Table {
    group: usize,
    align: Vec<Align>,
    head: Vec<Rich>,
    rows: Vec<Vec<Rich>>,
}

// ------------------------------------------------------------ разбор строк

struct Pending {
    marker: Option<Marker>,
    indent: u8,
    quote: u8,
    text: String,
}

struct Parser {
    blocks: Vec<Block>,
    pending: Option<Pending>,
    /// Отступы открытых уровней списка.
    list: Vec<usize>,
    /// Предыдущая строка пустая.
    blank: bool,
    bold: bool,
}

/// `bold` — готов ли полужирный шрифт.
pub fn parse(text: &str, bold: bool) -> Doc {
    let lines: Vec<&str> = text.lines().collect();
    let mut p = Parser { blocks: Vec::new(), pending: None, list: Vec::new(), blank: false, bold };
    let mut i = 0;
    while i < lines.len() {
        i = p.line(&lines, i);
    }
    p.flush();
    Doc { blocks: p.blocks }
}

impl Parser {
    fn line(&mut self, lines: &[&str], i: usize) -> usize {
        let (quote, rest) = strip_quote(lines[i]);
        if self.pending.as_ref().is_some_and(|p| p.quote != quote) {
            self.flush();
            self.list.clear();
        }
        let body = rest.trim();
        if body.is_empty() {
            self.flush();
            self.blank = true;
            return i + 1;
        }
        let cols = columns(rest);
        // текст у левого края после пустой строки заканчивает список
        if self.blank && cols == 0 && item(body).is_none() {
            self.list.clear();
        }
        self.blank = false;
        let depth = self.list.len().min(8) as u8;

        if let Some((mark, count, info)) = fence(body) {
            self.flush();
            let mut code = String::new();
            let mut j = i + 1;
            while j < lines.len() {
                let line = if quote > 0 { strip_quote(lines[j]).1 } else { lines[j] };
                if fence(line.trim()).is_some_and(|(m, n, rest)| m == mark && n >= count && rest.is_empty()) {
                    break;
                }
                code.push_str(strip_columns(line, cols));
                code.push('\n');
                j += 1;
            }
            self.push(depth, quote, false, Kind::Code(code_block(info, code)));
            return j + 1;
        }
        if let Some((level, title)) = heading(body) {
            self.flush();
            self.list.clear();
            let rich = Inline::rich(title, heading_size(level), theme::TEXT, true, self.bold);
            self.push(0, quote, false, Kind::Heading(level, rich));
            return i + 1;
        }
        if is_rule(body) {
            self.flush();
            self.push(0, quote, false, Kind::Rule);
            return i + 1;
        }
        if body.contains('|') && self.pending.is_none() {
            if let Some(align) = lines.get(i + 1).and_then(|l| delimiter_row(strip_quote(l).1)) {
                let head = cells(body);
                if head.len() == align.len() {
                    return self.table(lines, i, quote, depth, head, align);
                }
            }
        }
        if let Some((marker, text)) = item(body) {
            self.flush();
            while self.list.last().is_some_and(|&c| c >= cols) {
                self.list.pop();
            }
            self.list.push(cols);
            let indent = (self.list.len() - 1).min(8) as u8;
            self.pending = Some(Pending { marker: Some(marker), indent, quote, text: text.to_string() });
            return i + 1;
        }
        match &mut self.pending {
            Some(p) => {
                p.text.push('\n');
                p.text.push_str(if p.marker.is_some() { body } else { rest.trim_end() });
            }
            None => {
                let text = if depth > 0 { body } else { rest.trim_end() };
                self.pending = Some(Pending { marker: None, indent: depth, quote, text: text.to_string() });
            }
        }
        i + 1
    }

    fn push(&mut self, indent: u8, quote: u8, tight: bool, kind: Kind) {
        self.blocks.push(Block { indent, quote, tight, kind });
    }

    fn flush(&mut self) {
        let Some(p) = self.pending.take() else { return };
        let color = if p.quote > 0 { theme::TEXT2 } else { PROSE };
        let mut marker = p.marker;
        let under = p.indent + marker.is_some() as u8;
        let mut rest = p.text.as_str();
        let mut first = true;
        while first || !rest.is_empty() {
            let (head, tail) = split_long(rest);
            let rich = Inline::rich(head, SIZE, color, false, self.bold);
            match marker.take() {
                Some(m) => self.push(p.indent, p.quote, false, Kind::Item(m, rich)),
                None => self.push(under, p.quote, !first, Kind::Text(rich)),
            }
            rest = tail;
            first = false;
        }
    }

    fn table(
        &mut self,
        lines: &[&str],
        start: usize,
        quote: u8,
        indent: u8,
        head: Vec<&str>,
        align: Vec<Align>,
    ) -> usize {
        let group = self.blocks.len();
        let cell = |t: &str, head: bool| {
            let text = clip(t, PARA_MAX);
            Inline::rich(text, 13.0, if head { theme::TEXT } else { PROSE }, head, self.bold)
        };
        let columns = align.len();
        let mut parts = vec![Table {
            group,
            align: align.clone(),
            head: head.iter().map(|t| cell(t, true)).collect(),
            rows: Vec::new(),
        }];
        let mut i = start + 2;
        while let Some(line) = lines.get(i) {
            let (q, rest) = strip_quote(line);
            if q != quote || !rest.contains('|') || rest.trim().is_empty() {
                break;
            }
            let mut row: Vec<Rich> = cells(rest.trim()).iter().take(columns).map(|t| cell(t, false)).collect();
            while row.len() < columns {
                row.push(cell("", false));
            }
            if parts.last().is_some_and(|t| t.rows.len() >= TABLE_ROWS) {
                parts.push(Table { group, align: align.clone(), head: Vec::new(), rows: Vec::new() });
            }
            if let Some(t) = parts.last_mut() {
                t.rows.push(row);
            }
            i += 1;
        }
        for (n, t) in parts.into_iter().enumerate() {
            self.push(indent, quote, n > 0, Kind::Table(t));
        }
        i
    }
}

/// Вид текста без разметки.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Markdown,
    Plain { size: f32, color: Color32 },
    Mono(Color32),
    Diff,
}

/// Текст как есть: переносы сохраняются, ссылки открываются, остальное не толкуется.
fn verbatim(text: &str, look: Look) -> Doc {
    let mut blocks = Vec::new();
    let mut rest = text.trim_end();
    while !rest.is_empty() || blocks.is_empty() {
        let (head, tail) = split_long(rest);
        let rich = match look {
            Look::Plain { size, color } => {
                let mut b = Inline::new(size, color, false);
                b.urls(head);
                b.finish()
            }
            _ => {
                let mut job = LayoutJob::default();
                let spans = if look == Look::Diff { highlight::highlight("diff", head) } else { vec![(0..head.len(), highlight::Tok::Plain)] };
                for (range, tok) in spans {
                    let format = TextFormat {
                        font_id: FontId::monospace(12.0),
                        color: if let Look::Mono(c) = look { c } else { tok.color() },
                        line_height: Some(17.0),
                        ..Default::default()
                    };
                    job.append(&head[range], 0.0, format);
                }
                Rich { job: Arc::new(job), links: Vec::new() }
            }
        };
        blocks.push(Block { indent: 0, quote: 0, tight: !blocks.is_empty(), kind: Kind::Text(rich) });
        rest = tail;
    }
    Doc { blocks }
}

fn clip(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((at, _)) => &s[..at],
        None => s,
    }
}

/// Делит длинный абзац по строке или пробелу, чтобы слово не разорвалось.
fn split_long(s: &str) -> (&str, &str) {
    let head = clip(s, PARA_MAX);
    if head.len() == s.len() {
        return (s, "");
    }
    let cut = head
        .rfind('\n')
        .or_else(|| head.rfind(' '))
        .filter(|&c| c > head.len() / 2)
        .map_or(head.len(), |c| c + 1);
    (s[..cut].trim_end_matches('\n'), &s[cut..])
}

fn strip_quote(line: &str) -> (u8, &str) {
    let (mut quote, mut s) = (0, line);
    while quote < 6 {
        let t = s.trim_start_matches(' ');
        let Some(rest) = t.strip_prefix('>').filter(|_| s.len() - t.len() <= 3) else { break };
        s = rest.strip_prefix(' ').unwrap_or(rest);
        quote += 1;
    }
    (quote, s)
}

fn columns(s: &str) -> usize {
    s.chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Код внутри списка сдвинут вместе с ним: убираем отступ ограды, но не сам код.
fn strip_columns(s: &str, cols: usize) -> &str {
    let mut left = cols;
    for (i, c) in s.char_indices() {
        if left == 0 || !matches!(c, ' ' | '\t') {
            return &s[i..];
        }
        left = left.saturating_sub(if c == '\t' { 4 } else { 1 });
    }
    ""
}

fn fence(body: &str) -> Option<(char, usize, &str)> {
    let mark = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let count = body.chars().take_while(|&c| c == mark).count();
    let info = body[count..].trim();
    (count >= 3 && !info.contains('`')).then_some((mark, count, info))
}

fn heading(body: &str) -> Option<(u8, &str)> {
    let level = body.bytes().take_while(|&b| b == b'#').count();
    let rest = body.get(level..)?.strip_prefix(' ')?;
    (1..=6)
        .contains(&level)
        .then(|| (level as u8, clip(rest.trim().trim_end_matches('#').trim_end(), PARA_MAX)))
}

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 19.0,
        2 => 16.5,
        3 => 15.0,
        _ => 14.0,
    }
}

fn is_rule(body: &str) -> bool {
    let mut marks = body.chars().filter(|c| *c != ' ');
    let Some(first) = marks.next().filter(|c| matches!(c, '-' | '*' | '_')) else { return false };
    let mut count = 1;
    for c in marks {
        if c != first {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn item(body: &str) -> Option<(Marker, &str)> {
    let first = body.chars().next()?;
    if matches!(first, '-' | '*' | '+' | '•') {
        let rest = body[first.len_utf8()..].strip_prefix([' ', '\t'])?.trim_start();
        for (mark, done) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
            if let Some(t) = rest.strip_prefix(mark) {
                return Some((Marker::Task(done), t.trim_start()));
            }
        }
        return Some((Marker::Bullet, rest));
    }
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=6).contains(&digits) {
        return None;
    }
    let rest = body[digits..].strip_prefix(['.', ')'])?.strip_prefix([' ', '\t'])?;
    Some((Marker::Number(format!("{}.", &body[..digits])), rest.trim_start()))
}

fn delimiter_row(line: &str) -> Option<Vec<Align>> {
    let body = line.trim();
    if !body.contains('-') || !body.contains('|') {
        return None;
    }
    let cells = cells(body);
    if cells.len() > TABLE_COLS {
        return None;
    }
    cells
        .iter()
        .map(|c| {
            let dashes = c.trim_start_matches(':').trim_end_matches(':');
            (!dashes.is_empty() && dashes.bytes().all(|b| b == b'-')).then(|| match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => Align::Center,
                (false, true) => Align::Max,
                _ => Align::Min,
            })
        })
        .collect()
}

/// Ячейки строки таблицы. Черта внутри `кода` и `\|` — не граница.
fn cells(row: &str) -> Vec<&str> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').filter(|r| !r.ends_with('\\')).unwrap_or(row);
    let (mut out, mut from, mut code, mut escaped) = (Vec::new(), 0, false, false);
    for (i, b) in row.bytes().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'`' => code = !code,
            b'|' if !code => {
                out.push(row[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(row[from..].trim());
    out
}

fn code_block(info: &str, mut text: String) -> Code {
    // последний перенос — от ограды
    if text.ends_with('\n') {
        text.pop();
    }
    let shown = text.replace('\t', "    ");
    let mut code = Code { label: highlight::label(info), text, chunks: Vec::new(), lines: 0, columns: 0 };
    let mut job = LayoutJob::default();
    let (mut in_chunk, mut column) = (0, 0);
    code.lines = 1;
    for (range, tok) in highlight::highlight(info, &shown) {
        let format = TextFormat {
            font_id: FontId::monospace(CODE_SIZE),
            color: tok.color(),
            line_height: Some(CODE_LINE),
            ..Default::default()
        };
        for piece in shown[range].split_inclusive('\n') {
            let (body, newline) = match piece.strip_suffix('\n') {
                Some(b) => (b, true),
                None => (piece, false),
            };
            let mut rest = body;
            while !rest.is_empty() {
                let head = clip(rest, CODE_COLS.saturating_sub(column).max(1));
                job.append(head, 0.0, format.clone());
                column += head.chars().count();
                code.columns = code.columns.max(column);
                rest = &rest[head.len()..];
                if !rest.is_empty() {
                    next_line(&mut code, &mut job, &mut in_chunk, &mut column, &format);
                }
            }
            if newline {
                next_line(&mut code, &mut job, &mut in_chunk, &mut column, &format);
            }
        }
    }
    code.chunks.push(Arc::new(job));
    code
}

fn next_line(code: &mut Code, job: &mut LayoutJob, in_chunk: &mut usize, column: &mut usize, format: &TextFormat) {
    code.lines += 1;
    *column = 0;
    *in_chunk += 1;
    if *in_chunk == CHUNK_LINES {
        *in_chunk = 0;
        // пустая последняя строка куска: без неё он был бы на строку ниже нужного
        if job.text.is_empty() || job.text.ends_with('\n') {
            job.append(" ", 0.0, format.clone());
        }
        code.chunks.push(Arc::new(std::mem::take(job)));
    } else {
        job.append("\n", 0.0, format.clone());
    }
}

// ------------------------------------------------------------ разбор внутри строки

#[derive(Clone, Copy, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    link: bool,
}

struct Inline {
    job: LayoutJob,
    links: Vec<(Range<usize>, String)>,
    chars: usize,
    size: f32,
    color: Color32,
    bold_font: bool,
}

impl Inline {
    fn rich(text: &str, size: f32, color: Color32, bold: bool, bold_font: bool) -> Rich {
        let mut b = Inline::new(size, color, bold_font);
        b.inline(text, Style { bold, ..Default::default() }, 0);
        b.finish()
    }

    fn new(size: f32, color: Color32, bold_font: bool) -> Self {
        Inline { job: LayoutJob::default(), links: Vec::new(), chars: 0, size, color, bold_font }
    }

    fn finish(mut self) -> Rich {
        if self.job.text.is_empty() {
            self.text("", Style::default());
        }
        Rich { job: Arc::new(self.job), links: self.links }
    }

    fn urls(&mut self, s: &str) {
        let mut plain = 0;
        for (i, _) in s.match_indices("http") {
            if i < plain {
                continue;
            }
            let len = bare_url(&s[i..]);
            if let Some(url) = safe_url(&s[i..i + len]) {
                self.text(&s[plain..i], Style::default());
                self.link(&url, |me| me.text(&s[i..i + len], Style { link: true, ..Default::default() }));
                plain = i + len;
            }
        }
        self.text(&s[plain..], Style::default());
    }

    fn format(&self, s: Style) -> TextFormat {
        let font_id = if s.bold && self.bold_font {
            FontId::new(self.size, egui::FontFamily::Name("semibold".into()))
        } else {
            FontId::proportional(self.size)
        };
        let color = if s.link {
            theme::SIGNAL
        } else if s.bold {
            theme::TEXT
        } else {
            self.color
        };
        let line = |on: bool| if on { Stroke::new(1.0, color.gamma_multiply(0.6)) } else { Stroke::NONE };
        TextFormat {
            font_id,
            color,
            italics: s.italic,
            underline: line(s.link),
            strikethrough: line(s.strike),
            line_height: Some((self.size * LINE / SIZE).round()),
            ..Default::default()
        }
    }

    fn append(&mut self, text: &str, format: TextFormat) {
        self.chars += text.chars().count();
        self.job.append(text, 0.0, format);
    }

    fn text(&mut self, text: &str, s: Style) {
        if !text.is_empty() || self.job.text.is_empty() {
            let f = self.format(s);
            self.append(text, f);
        }
    }

    fn code(&mut self, text: &str, s: Style) {
        let mut f = self.format(s);
        f.font_id = FontId::monospace(self.size * 0.9);
        if !s.link {
            f.color = Color32::from_rgb(0xf0, 0xd9, 0xc4);
        }
        f.background = theme::BG3;
        f.expand_bg = 0.0;
        f.background_margin = Margin::symmetric(4, 1);
        f.background_corner_radius = CornerRadius::same(4);
        self.append(text, f);
    }

    fn link(&mut self, url: &str, add: impl FnOnce(&mut Self)) {
        let from = self.chars;
        add(self);
        self.links.push((from..self.chars, url.to_string()));
    }

    fn inline(&mut self, s: &str, st: Style, depth: u8) {
        let b = s.as_bytes();
        let (mut plain, mut i) = (0, 0);
        // если закрывающей пары не нашлось, дальше по строке её тоже нет — не ищем снова
        let mut dead = std::collections::HashSet::new();
        while i < b.len() {
            match b[i] {
                b'\\' if b.get(i + 1).is_some_and(u8::is_ascii_punctuation) => {
                    self.text(&s[plain..i], st);
                    plain = i + 1;
                    i += 2;
                    continue;
                }
                b'`' => {
                    let n = run(b, i);
                    let end = (!dead.contains(&(b'`', n))).then(|| closing_ticks(b, i + n, n)).flatten();
                    if let Some(end) = end {
                        self.text(&s[plain..i], st);
                        let inner = &s[i + n..end];
                        let trimmed = inner
                            .strip_prefix(' ')
                            .and_then(|t| t.strip_suffix(' '))
                            .filter(|t| !t.trim().is_empty())
                            .unwrap_or(inner);
                        self.code(&trimmed.replace('\n', " "), st);
                        i = end + n;
                        plain = i;
                        continue;
                    }
                    dead.insert((b'`', n));
                    i += n;
                    continue;
                }
                m @ (b'*' | b'_' | b'~') => {
                    let n = run(b, i);
                    let opens = depth < 6
                        && s[i + n..].chars().next().is_some_and(|c| !c.is_whitespace())
                        && (m != b'_' || !s[..i].chars().next_back().is_some_and(char::is_alphanumeric));
                    let sizes: &[usize] = match (m, n) {
                        (b'~', 2) => &[2],
                        (b'~', _) => &[],
                        (_, 1) => &[1],
                        (_, 2) => &[2, 1],
                        (_, 3) => &[3, 2, 1],
                        _ => &[],
                    };
                    let mut found = None;
                    for &k in sizes.iter().filter(|_| opens) {
                        if dead.contains(&(m, k)) {
                            continue;
                        }
                        match closing_marks(s, i + n, m, k) {
                            Some(end) => {
                                found = Some((k, end));
                                break;
                            }
                            None => {
                                dead.insert((m, k));
                            }
                        }
                    }
                    if let Some((k, end)) = found {
                        self.text(&s[plain..i + n - k], st);
                        let mut inner = st;
                        inner.strike |= m == b'~';
                        inner.bold |= m != b'~' && k >= 2;
                        inner.italic |= m != b'~' && k != 2;
                        self.inline(&s[i + n..end], inner, depth + 1);
                        i = end + k;
                        plain = i;
                    } else {
                        i += n;
                    }
                    continue;
                }
                b'[' if !st.link => {
                    // картинку показать нечем — остаётся ссылка с её подписью
                    let from = if i > plain && b[i - 1] == b'!' { i - 1 } else { i };
                    if let Some((label, url, end)) = link_at(s, i) {
                        self.text(&s[plain..from], st);
                        let label = if label.trim().is_empty() { url } else { label };
                        if let Some(url) = safe_url(url) {
                            self.link(&url, |me| me.inline(label, Style { link: true, ..st }, depth + 1));
                        } else {
                            self.inline(label, Style { link: true, ..st }.unlinked(), depth + 1);
                            if url != label && !url.is_empty() {
                                let mut f = self.format(st);
                                f.color = theme::TEXT3;
                                self.append(&format!(" ({})", clip(url, 160)), f);
                            }
                        }
                        i = end;
                        plain = end;
                        continue;
                    }
                }
                b'h' if !st.link
                    && (s[i..].starts_with("https://") || s[i..].starts_with("http://"))
                    && !s[..i].chars().next_back().is_some_and(char::is_alphanumeric) =>
                {
                    let len = bare_url(&s[i..]);
                    if let Some(url) = safe_url(&s[i..i + len]) {
                        self.text(&s[plain..i], st);
                        self.link(&url, |me| me.text(&s[i..i + len], Style { link: true, ..st }));
                        i += len;
                        plain = i;
                        continue;
                    }
                }
                b'<' => {
                    let tag = ["<br>", "<br/>", "<br />"].iter().find(|t| s[i..].starts_with(**t));
                    if let Some(tag) = tag {
                        self.text(&s[plain..i], st);
                        self.text("\n", st);
                        i += tag.len();
                        plain = i;
                        continue;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        self.text(&s[plain..], st);
    }
}

impl Style {
    fn unlinked(self) -> Self {
        Self { link: false, ..self }
    }
}

fn run(b: &[u8], i: usize) -> usize {
    b[i..].iter().take_while(|&&c| c == b[i]).count()
}

fn closing_ticks(b: &[u8], mut i: usize, n: usize) -> Option<usize> {
    while i < b.len() {
        if b[i] == b'`' {
            let len = run(b, i);
            if len == n {
                return Some(i);
            }
            i += len;
        } else {
            i += 1;
        }
    }
    None
}

/// Закрывающая пара выделения: перед ней не пробел, а после `_` не буква.
fn closing_marks(s: &str, from: usize, mark: u8, k: usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = from;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'`' => {
                let n = run(b, i);
                i = closing_ticks(b, i + n, n).map_or(i + n, |e| e + n);
            }
            c if c == mark => {
                let n = run(b, i);
                let tight = i > from && !b[i - 1].is_ascii_whitespace();
                // «__init__.py» — имя файла, а не жирное слово
                let mut after = s[i + n..].chars();
                let next = after.next();
                let next = if next == Some('.') { after.next() } else { next };
                let free = mark != b'_' || !next.is_some_and(char::is_alphanumeric);
                if tight && free && (n == k || (n > k && n != 2)) {
                    return Some(i);
                }
                i += n;
            }
            _ => i += 1,
        }
    }
    None
}

/// `[подпись](адрес "заголовок")` в позиции `i`: подпись, адрес и где ссылка кончается.
fn link_at(s: &str, i: usize) -> Option<(&str, &str, usize)> {
    let b = s.as_bytes();
    let (mut depth, mut j) = (0usize, i);
    let end = (i + 600).min(b.len());
    let close = loop {
        if j >= end {
            return None;
        }
        match b[j] {
            b'\\' => j += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            _ => {}
        }
        j += 1;
    };
    if b.get(close + 1) != Some(&b'(') {
        return None;
    }
    let (mut depth, mut j) = (0usize, close + 1);
    let end = (j + 2_000).min(b.len());
    let stop = loop {
        if j >= end || b[j] == b'\n' {
            return None;
        }
        match b[j] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            _ => {}
        }
        j += 1;
    };
    let target = s[close + 2..stop].trim();
    let url = target.split([' ', '\t']).next().unwrap_or("").trim_matches(['<', '>']);
    Some((&s[i + 1..close], url, stop + 1))
}

fn bare_url(s: &str) -> usize {
    let mut len = s
        .find(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '`' | '|' | '«' | '»' | '*'))
        .unwrap_or(s.len());
    while let Some(c) = s[..len].chars().next_back() {
        let extra = match c {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '…' => true,
            ')' => s[..len].matches(')').count() > s[..len].matches('(').count(),
            ']' => s[..len].matches(']').count() > s[..len].matches('[').count(),
            _ => false,
        };
        if !extra {
            break;
        }
        len -= c.len_utf8();
    }
    len
}

/// Открываются только обычные веб-адреса. `file:`, `javascript:` и адрес с чужим именем
/// перед `@` («https://знакомый.сайт@другой») остаются текстом.
fn safe_url(url: &str) -> Option<String> {
    let low = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if low.starts_with("https://") {
        &url[8..]
    } else if low.starts_with("http://") {
        &url[7..]
    } else {
        return None;
    };
    let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let ok = host.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '[')
        && !host.contains('@')
        && url.len() <= 2_048
        && !url.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then(|| url.to_string())
}

// ------------------------------------------------------------ раскладка

/// Высоты блоков для одной ширины.
#[derive(Default)]
struct Heights {
    width: f32,
    scale: f32,
    all: Vec<(f32, bool)>,
    columns: HashMap<usize, Vec<f32>>,
    /// На сколько выросло то, что выше экрана: лента сдвинет прокрутку на столько же.
    shift: f32,
}

impl Heights {
    fn fit(&mut self, doc: &Doc, width: f32, scale: f32) {
        if self.width == width && self.scale == scale && self.all.len() == doc.blocks.len() {
            return;
        }
        // при дописывании ответа меняется хвост: прежние высоты остаются оценкой
        let same = self.width == width && self.scale == scale;
        let old = std::mem::take(&mut self.all);
        self.all = doc
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| match old.get(i) {
                Some(&(h, _)) if same => (h, false),
                _ => (b.estimate(width), false),
            })
            .collect();
        self.columns.clear();
        (self.width, self.scale) = (width, scale);
    }
}

impl Block {
    fn left(&self) -> f32 {
        self.quote as f32 * 14.0 + self.indent as f32 * 22.0
    }

    fn estimate(&self, width: f32) -> f32 {
        let lines = |r: &Rich| {
            let per_line = ((width - self.left()) / 7.2).max(8.0);
            let long = (r.job.text.len() as f32 / 1.6 / per_line).ceil();
            long.max(1.0 + r.job.text.matches('\n').count() as f32)
        };
        match &self.kind {
            Kind::Text(r) | Kind::Item(_, r) => lines(r) * LINE,
            Kind::Heading(_, r) => lines(r) * 26.0,
            Kind::Code(c) => c.lines as f32 * CODE_LINE + 46.0,
            Kind::Table(t) => (t.rows.len() + 1) as f32 * 31.0,
            Kind::Rule => 9.0,
        }
    }

    /// Расстояние до предыдущего блока.
    fn gap(&self, prev: Option<&Block>) -> f32 {
        let Some(prev) = prev else { return 0.0 };
        if self.tight {
            return 0.0;
        }
        match (&prev.kind, &self.kind) {
            (_, Kind::Heading(level, _)) => if *level <= 2 { 16.0 } else { 12.0 },
            (Kind::Heading(..), _) => 6.0,
            (Kind::Item(..), Kind::Item(..)) => 4.0,
            (Kind::Text(_), Kind::Item(..)) => 6.0,
            _ => 10.0,
        }
    }
}

fn show_doc(ui: &mut Ui, doc: &Doc, heights: &mut Heights) {
    let width = ui.available_width();
    heights.fit(doc, width, ui.ctx().pixels_per_point());
    let (top, clip) = (ui.cursor().min, ui.clip_rect());
    let mut y = top.y;
    let mut prev: Option<&Block> = None;
    for (i, block) in doc.blocks.iter().enumerate() {
        let gap = block.gap(prev);
        let from = y + gap;
        let (known, sure) = heights.all[i];
        let seen = clip.is_positive() && from + known >= clip.top() - 120.0 && from <= clip.bottom() + 120.0;
        let mut height = known;
        if seen || (!sure && doc.blocks.len() <= EAGER) {
            let at = pos2(top.x + block.left(), from);
            let mut child = parts::child_at(ui, i, at, (width - block.left()).max(40.0));
            draw_block(&mut child, block, heights);
            height = child.min_rect().height();
            if clip.is_positive() && from + known <= clip.top() {
                heights.shift += height - known;
            }
            heights.all[i] = (height, true);
            for q in 0..block.quote {
                let x = top.x + q as f32 * 14.0 + 2.0;
                let joined = prev.is_some_and(|p| p.quote > q);
                let bar = Rect::from_min_max(
                    pos2(x, if joined { y } else { from }),
                    pos2(x + 2.5, from + height),
                );
                ui.painter().rect_filled(bar, CornerRadius::same(1), theme::LINE2);
            }
        }
        y = from + height;
        prev = Some(block);
    }
    ui.advance_cursor_after_rect(Rect::from_min_max(top, pos2(top.x + width, y)));
}

fn draw_block(ui: &mut Ui, block: &Block, heights: &mut Heights) {
    match &block.kind {
        Kind::Text(r) | Kind::Heading(_, r) => {
            rich(ui, r);
        }
        Kind::Item(marker, r) => {
            let top = ui.cursor().min;
            let middle = pos2(top.x + 8.0, top.y + LINE * 0.5);
            match marker {
                Marker::Bullet => {
                    ui.painter().circle_filled(middle, 2.3, theme::TEXT3);
                }
                Marker::Number(n) => {
                    let g = ui.painter().layout_no_wrap(n.clone(), FontId::proportional(13.0), theme::TEXT3);
                    ui.painter().galley(pos2(top.x + 16.0 - g.size().x, middle.y - g.size().y * 0.5), g, theme::TEXT3);
                }
                Marker::Task(done) => {
                    let square = Rect::from_center_size(middle, vec2(13.0, 13.0));
                    let color = if *done { theme::OK } else { theme::TEXT3 };
                    ui.painter().rect_stroke(square, CornerRadius::same(3), Stroke::new(1.2, color), StrokeKind::Inside);
                    if *done {
                        parts::paint(ui.painter(), square.shrink(1.0), Glyph::Check, color);
                    }
                }
            }
            let mut text = parts::child_at(ui, "text", top + vec2(22.0, 0.0), (ui.available_width() - 22.0).max(20.0));
            rich(&mut text, r);
            ui.advance_cursor_after_rect(text.min_rect());
        }
        Kind::Rule => {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), egui::Sense::hover());
            ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, theme::LINE2));
        }
        Kind::Code(c) => code(ui, c),
        Kind::Table(t) => table(ui, t, heights),
    }
}

/// Текст с выделением мышью и ссылками.
fn rich(ui: &mut Ui, r: &Rich) -> Response {
    let (pos, galley, response) = Label::new(WidgetText::LayoutJob(r.job.clone())).layout_in_ui(ui);
    if !ui.is_rect_visible(response.rect) {
        return response;
    }
    if let Some(pointer) = response.hover_pos().filter(|_| !r.links.is_empty()) {
        let local = pointer - pos;
        // правее конца строки курсор «прилипает» к её последнему символу
        let on_text = galley.rows.iter().any(|row| row.rect().contains(local.to_pos2()));
        let index = galley.cursor_from_pos(local).index.0;
        let link = r.links.iter().find(|(range, _)| range.start <= index && index <= range.end);
        if let Some((_, url)) = link.filter(|_| on_text) {
            ui.set_cursor_icon(CursorIcon::PointingHand);
            if response.clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
            response.clone().on_hover_text_at_pointer(url);
        }
    }
    LabelSelectionState::label_text_selection(ui, &response, pos, galley, PROSE, Stroke::NONE);
    response
}

fn code(ui: &mut Ui, c: &Code) {
    let width = ui.available_width();
    let top = ui.cursor().min;
    let (head, pad) = (28.0, 12.0);
    let glyph = ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(CODE_SIZE), 'M'));
    let content = vec2(c.columns as f32 * glyph + 2.0, c.lines as f32 * CODE_LINE);
    let scrolls = content.x > width - 2.0 * pad;
    let full = Rect::from_min_size(top, vec2(width, head + content.y + 12.0 + if scrolls { 8.0 } else { 0.0 }));
    if ui.is_rect_visible(full) {
        ui.painter().rect(
            full,
            CornerRadius::same(theme::RADIUS_S),
            theme::BG_INPUT,
            Stroke::new(1.0, theme::LINE),
            StrokeKind::Inside,
        );
        let label = if c.label.is_empty() { bflink_i18n::tr("Код") } else { &c.label };
        ui.painter().text(
            pos2(top.x + pad, top.y + head * 0.5),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::proportional(11.5),
            theme::TEXT3,
        );
        copy_button(ui, Rect::from_min_size(top, vec2(width, head)), &c.text);
    }
    let body = Rect::from_min_size(top + vec2(pad, head), vec2(width - 2.0 * pad, full.height() - head - 4.0));
    let mut inner = ui.new_child(UiBuilder::new().id_salt("code").max_rect(body).layout(UiLayout::top_down(Align::Min)));
    if scrolls {
        egui::ScrollArea::horizontal()
            .id_salt("wide")
            .auto_shrink([false, true])
            .show(&mut inner, |ui| code_lines(ui, c, content));
    } else {
        code_lines(&mut inner, c, content);
    }
    ui.advance_cursor_after_rect(full);
}

fn code_lines(ui: &mut Ui, c: &Code, size: egui::Vec2) {
    let (top, clip) = (ui.cursor().min, ui.clip_rect());
    let step = CHUNK_LINES as f32 * CODE_LINE;
    if clip.is_positive() && !c.chunks.is_empty() {
        let first = ((clip.top() - top.y) / step).floor().max(0.0) as usize;
        let last = ((clip.bottom() - top.y) / step).ceil().max(0.0) as usize;
        for (i, chunk) in c.chunks.iter().enumerate().take(last).skip(first) {
            let at = pos2(top.x, top.y + i as f32 * step);
            let mut part = parts::child_at(ui, i, at, size.x.max(ui.available_width()));
            part.add(Label::new(WidgetText::LayoutJob(chunk.clone())).extend());
        }
    }
    ui.advance_cursor_after_rect(Rect::from_min_size(top, size));
}

fn copy_button(ui: &mut Ui, head: Rect, text: &str) {
    let id = ui.scope_id().with("copy");
    let now = ui.input(|i| i.time);
    let copied = ui.ctx().data(|d| d.get_temp::<f64>(id)).is_some_and(|t| now - t < 1.6);
    let (glyph, label, color) = if copied {
        (Glyph::Check, bflink_i18n::tr("Скопировано"), theme::OK)
    } else {
        (Glyph::Copy, bflink_i18n::tr("Копировать"), theme::TEXT3)
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(11.5), color);
    let size = vec2(galley.size().x + 32.0, 22.0);
    let rect = Rect::from_min_size(pos2(head.right() - size.x - 4.0, head.center().y - 11.0), size);
    let r = ui.interact(rect, id, egui::Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, label));
    let color = if r.hovered() && !copied { theme::TEXT } else { color };
    if r.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(6), theme::BG3);
    }
    let mark = Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), vec2(12.0, 12.0));
    parts::paint(ui.painter(), mark, glyph, color);
    let pos = pos2(rect.left() + 24.0, rect.center().y - galley.size().y * 0.5);
    ui.painter().galley_with_override_text_color(pos, galley, color);
    if r.clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.ctx().data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(1_650));
    }
}

/// Ширины столбцов: узкие получают своё, остаток делят широкие.
fn fit_columns(natural: &[f32], available: f32, least: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..natural.len()).collect();
    order.sort_by(|&a, &b| natural[a].total_cmp(&natural[b]));
    let mut out = vec![0.0; natural.len()];
    let mut left = available;
    for (n, &i) in order.iter().enumerate() {
        let share = left / (natural.len() - n) as f32;
        out[i] = natural[i].min(share.max(least));
        left -= out[i];
    }
    out
}

fn table(ui: &mut Ui, t: &Table, heights: &mut Heights) {
    let available = ui.available_width();
    let widths = heights.columns.entry(t.group).or_insert_with(|| {
        let natural: Vec<f32> = (0..t.align.len())
            .map(|c| {
                let cells = t.head.get(c).into_iter().chain(t.rows.iter().filter_map(|r| r.get(c)));
                cells
                    .map(|cell| {
                        let mut job = (*cell.job).clone();
                        job.wrap.max_width = f32::INFINITY;
                        ui.fonts_mut(|f| f.layout_job(job)).size().x + 21.0
                    })
                    .fold(48.0, f32::max)
            })
            .collect();
        fit_columns(&natural, available, 72.0)
    });
    let widths = widths.clone();
    let total: f32 = widths.iter().sum();
    if total > available + 1.0 {
        egui::ScrollArea::horizontal()
            .id_salt("table")
            .auto_shrink([false, true])
            .show(ui, |ui| table_rows(ui, t, &widths, total));
    } else {
        table_rows(ui, t, &widths, total);
    }
}

fn table_rows(ui: &mut Ui, t: &Table, widths: &[f32], total: f32) {
    let top = ui.cursor().min;
    let back = ui.painter().add(Shape::Noop);
    let mut y = top.y;
    let head = (!t.head.is_empty()).then_some(&t.head);
    for (n, row) in head.into_iter().chain(&t.rows).enumerate() {
        let (mut x, mut tallest) = (top.x, 18.0f32);
        for (c, cell) in row.iter().enumerate() {
            let rect = Rect::from_min_size(Pos2::new(x + 10.0, y + 6.0), vec2(widths[c] - 20.0, TALL));
            let align = t.align.get(c).copied().unwrap_or(Align::Min);
            let mut child = ui.new_child(UiBuilder::new().id_salt((n, c)).max_rect(rect).layout(UiLayout::top_down(align)));
            rich(&mut child, cell);
            tallest = tallest.max(child.min_rect().height());
            x += widths[c];
        }
        let bottom = y + tallest + 12.0;
        if n == 0 && !t.head.is_empty() {
            let rect = Rect::from_min_max(pos2(top.x, y), pos2(top.x + total, bottom));
            let round = CornerRadius { nw: theme::RADIUS_S, ne: theme::RADIUS_S, sw: 0, se: 0 };
            ui.painter().set(back, Shape::rect_filled(rect, round, theme::BG2));
        } else {
            ui.painter().hline(top.x..=top.x + total, y, Stroke::new(1.0, theme::LINE));
        }
        y = bottom;
    }
    let all = Rect::from_min_max(top, pos2(top.x + total, y));
    ui.painter().rect_stroke(all, CornerRadius::same(theme::RADIUS_S), Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
    ui.advance_cursor_after_rect(all);
}

// ------------------------------------------------------------ кеш

struct Entry {
    stamp: (usize, u64, bool, Look),
    doc: Rc<Doc>,
    heights: Heights,
    used: u64,
}

/// Разобранные тексты по ключу (запись ленты).
#[derive(Default)]
pub struct Cache {
    docs: HashMap<u64, Entry>,
    clock: u64,
}

impl Cache {
    pub fn show(&mut self, ui: &mut Ui, key: u64, text: &str) {
        self.draw(ui, key, text, Look::Markdown);
    }

    pub fn plain(&mut self, ui: &mut Ui, key: u64, text: &str, size: f32, color: Color32) {
        self.draw(ui, key, text, Look::Plain { size, color });
    }

    pub fn mono(&mut self, ui: &mut Ui, key: u64, text: &str, color: Color32) {
        self.draw(ui, key, text, Look::Mono(color));
    }

    pub fn diff(&mut self, ui: &mut Ui, key: u64, text: &str) {
        self.draw(ui, key, text, Look::Diff);
    }

    fn draw(&mut self, ui: &mut Ui, key: u64, text: &str, look: Look) {
        self.clock += 1;
        let stamp = (text.len(), ends_hash(text), parts::bold_ready(ui.ctx()), look);
        let parse = || match look {
            Look::Markdown => parse(text, stamp.2),
            _ => verbatim(text, look),
        };
        if self.docs.len() > 600 {
            let mut used: Vec<u64> = self.docs.values().map(|e| e.used).collect();
            used.sort_unstable();
            let limit = used[used.len() / 2];
            self.docs.retain(|_, e| e.used > limit);
        }
        let e = self.docs.entry(key).or_insert_with(|| Entry {
            stamp,
            doc: Rc::new(parse()),
            heights: Heights::default(),
            used: 0,
        });
        if e.stamp != stamp {
            let grew = e.doc.blocks.len();
            e.doc = Rc::new(parse());
            e.stamp = stamp;
            // дописан последний блок: его высоту надо снять заново
            for h in e.heights.all.iter_mut().skip(grew.saturating_sub(2)) {
                h.1 = false;
            }
            e.heights.columns.clear();
        }
        e.used = self.clock;
        let doc = e.doc.clone();
        show_doc(ui, &doc, &mut e.heights);
    }

    /// Насколько выросло содержимое выше экрана с прошлого вызова.
    pub fn take_shift(&mut self, key: u64) -> f32 {
        self.docs.get_mut(&key).map_or(0.0, |e| std::mem::take(&mut e.heights.shift))
    }
}

/// Записи не правятся, а только дописываются: длины и концов достаточно, чтобы заметить это.
fn ends_hash(text: &str) -> u64 {
    let b = text.as_bytes();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b[..b.len().min(64)].hash(&mut h);
    b[b.len().saturating_sub(64)..].hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Структура документа одной строкой на блок.
    fn dump(text: &str) -> Vec<String> {
        parse(text, false)
            .blocks
            .iter()
            .map(|b| {
                let body = match &b.kind {
                    Kind::Text(r) => format!("p {}", r.job.text),
                    Kind::Heading(n, r) => format!("h{n} {}", r.job.text),
                    Kind::Item(m, r) => format!("{m:?} {}", r.job.text),
                    Kind::Code(c) => format!("code[{}] {}", c.label, c.text),
                    Kind::Table(t) => format!(
                        "table {}",
                        std::iter::once(&t.head)
                            .chain(&t.rows)
                            .map(|r| r.iter().map(|c| c.job.text.as_str()).collect::<Vec<_>>().join("/"))
                            .collect::<Vec<_>>()
                            .join(";")
                    ),
                    Kind::Rule => "---".into(),
                };
                format!("{}{}{body}", ">".repeat(b.quote as usize), " ".repeat(b.indent as usize))
            })
            .collect()
    }

    fn links(text: &str) -> Vec<(String, String)> {
        let r = Inline::rich(text, SIZE, PROSE, false, false);
        let chars: Vec<char> = r.job.text.chars().collect();
        r.links.into_iter().map(|(at, url)| (chars[at].iter().collect(), url)).collect()
    }

    fn styled(text: &str) -> Vec<(String, bool, bool, bool)> {
        let r = Inline::rich(text, SIZE, PROSE, false, true);
        r.job
            .sections
            .iter()
            .map(|s| {
                let f = &s.format;
                let part = r.job.text[s.byte_range.start.0..s.byte_range.end.0].to_string();
                let mono = f.font_id.family == egui::FontFamily::Monospace;
                (part, matches!(f.font_id.family, egui::FontFamily::Name(_)), f.italics, mono)
            })
            .collect()
    }

    #[test]
    fn blocks_are_recognised() {
        let text = "# Итог\nПервая строка\nвторая\n\n- один\n  - вложен\n- [x] сделано\n1. раз\n\n> цитата\n> ещё\n\n---\n```rs\nfn a() {}\n```";
        assert_eq!(
            dump(text),
            [
                "h1 Итог",
                "p Первая строка\nвторая",
                "Bullet один",
                " Bullet вложен",
                "Task(true) сделано",
                "Number(\"1.\") раз",
                ">p цитата\nещё",
                "---",
                "code[Rust] fn a() {}",
            ]
        );
    }

    #[test]
    fn tables_keep_cells_and_ignore_pipes_in_code() {
        let text = "| Файл | Размер |\n|:---|---:|\n| `a|b` | 1 |\n| x \\| y |\n\nдальше";
        assert_eq!(dump(text), ["table Файл/Размер;a|b/1;x | y/", "p дальше"]);
        // строка с чертой без разделителя — просто текст
        assert_eq!(dump("a | b\nc | d"), ["p a | b\nc | d"]);
    }

    #[test]
    fn code_in_a_list_and_a_quote_loses_only_their_indent() {
        assert_eq!(dump("1. шаг\n   ```py\n   if x:\n       y()\n   ```"), ["Number(\"1.\") шаг", " code[Python] if x:\n    y()"]);
        assert_eq!(dump("> ```\n> x\n> ```\nпосле"), [">code[] x", "p после"]);
    }

    #[test]
    fn inline_marks() {
        let plain = |s: &str| (s.to_string(), false, false, false);
        assert_eq!(
            styled("а **б** *в* `г*` ***д***"),
            [
                plain("а "),
                ("б".into(), true, false, false),
                plain(" "),
                ("в".into(), false, true, false),
                plain(" "),
                ("г*".into(), false, false, true),
                plain(" "),
                ("д".into(), true, true, false),
            ]
        );
        // звёздочки масок, подчёркивания имён и умножение остаются как есть
        for text in ["*.sqf и *.hpp", "snake_case_name", "2 * 3 * 4", "**не закрыто", "`нет пары", "a __init__.py b"] {
            assert_eq!(Inline::rich(text, SIZE, PROSE, false, false).job.text, text);
        }
    }

    #[test]
    fn only_web_addresses_become_links() {
        assert_eq!(links("см. [доки](https://a.example/x \"т\")"), [("доки".into(), "https://a.example/x".into())]);
        assert_eq!(links("(https://a.example/b)."), [("https://a.example/b".into(), "https://a.example/b".into())]);
        for bad in [
            "[x](file:///c:/a.exe)",
            "[x](javascript:alert(1))",
            "[x](src/main.rs)",
            "[x](https://good.example@evil.example/)",
            "[x](https://)",
            "https://",
        ] {
            assert!(links(bad).is_empty(), "{bad}");
        }
        // куда вела бы ссылка, видно в тексте
        assert_eq!(Inline::rich("[x](file:///c:/a.exe)", SIZE, PROSE, false, false).job.text, "x (file:///c:/a.exe)");
    }

    #[test]
    fn verbatim_text_is_not_interpreted() {
        let text = "# не заголовок\n* не список\nсм. https://a.example/x, и всё";
        let doc = verbatim(text, Look::Plain { size: 14.0, color: PROSE });
        let Kind::Text(r) = &doc.blocks[0].kind else { panic!() };
        assert_eq!(r.job.text, text);
        assert_eq!(r.links.len(), 1);
        assert_eq!(verbatim(&"строка\n".repeat(5_000), Look::Mono(PROSE)).blocks.len(), 12);
    }

    #[test]
    fn a_cut_answer_is_always_parsed() {
        let text = "## Заголовок\n**жир** и [ссылка](https://a.example)\n\n| a | b |\n|---|---|\n| `1` | *2* |\n\n1. x\n   - y\n\n```js\nlet a = `1`;\n```\n> ~~q~~ \\* <br> конец";
        for (cut, _) in text.char_indices() {
            parse(&text[..cut], true);
        }
    }

    fn frame(ctx: &egui::Context, size: egui::Vec2, scroll: f32, add: &mut dyn FnMut(&mut Ui)) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            egui::ScrollArea::vertical().vertical_scroll_offset(scroll).show(ui, |ui| add(ui));
        })
        .textures_delta
        .clear();
    }

    /// Мегабайты в одном сообщении: журналы, вставленные файлы, строки без переносов.
    #[test]
    fn huge_input_stays_fast() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let table = format!("|a|b|\n|-|-|\n{}", "|1|2|\n".repeat(20_000));
        let inputs = [
            "x".repeat(1_000_000),
            "слово ".repeat(200_000),
            "строка журнала\n".repeat(80_000),
            format!("```rust\n{}```", "let a = 1; // x\n".repeat(60_000)),
            format!("```\n{}\n```", "y".repeat(1_000_000)),
            "*".repeat(100_000),
            "[".repeat(100_000),
            "`a ``b ".repeat(20_000),
            "**a _b ".repeat(20_000),
            "> ".repeat(50_000),
            "- ".repeat(50_000),
            table,
        ];
        for (n, text) in inputs.iter().enumerate() {
            let started = Instant::now();
            let mut cache = Cache::default();
            for scroll in [0.0, 5_000.0, 5_000.0] {
                frame(&ctx, vec2(700.0, 600.0), scroll, &mut |ui| cache.show(ui, n as u64, text));
            }
            // отладочная сборка на занятом ПК: предел с большим запасом, ловит только квадрат
            assert!(started.elapsed().as_secs() < 20, "ввод {n}: {:?}", started.elapsed());
        }
    }

    #[test]
    fn column_widths_share_what_is_left() {
        assert_eq!(fit_columns(&[50.0, 80.0], 400.0, 40.0), [50.0, 80.0]);
        assert_eq!(fit_columns(&[50.0, 900.0, 300.0], 400.0, 40.0), [50.0, 175.0, 175.0]);
        // не влезает даже минимум — таблица прокрутится вбок
        assert_eq!(fit_columns(&[900.0, 900.0, 900.0], 90.0, 72.0), [72.0; 3]);
    }

    #[test]
    fn heights_do_not_depend_on_what_is_visible() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let text = "# A\nтекст **б** `c`\n\n- x\n- y\n\n```rust\nfn a() {}\n```\n\n|a|b|\n|-|-|\n|1|2|\n\n".repeat(8);
        let mut cache = Cache::default();
        let mut seen = Vec::new();
        for scroll in [0.0, 0.0, 900.0, 300.0] {
            frame(&ctx, vec2(500.0, 200.0), scroll, &mut |ui| {
                let from = ui.cursor().top();
                cache.show(ui, 1, &text);
                seen.push((ui.cursor().top() - from).round());
            });
        }
        // первый кадр — без полужирного шрифта, поэтому сравниваем остальные
        assert!(seen[1..].windows(2).all(|w| w[0] == w[1]), "{seen:?}");
        assert_eq!(cache.take_shift(1), 0.0);
    }
}
