//! Текущий ход агента: что модель пишет прямо сейчас и какие инструменты уже отработали.
//!
//! Модель вызывает инструменты объектом JSON прямо в тексте ответа. Человеку он не нужен:
//! здесь поток делится на обычный текст, рассуждения и вызов. Объект приходит по кускам,
//! поэтому разбор терпит обрыв на любом символе.

use std::time::Instant;

use bflink_i18n::tr;

/// Сколько сырого текста хода держать для «Подробно».
const RAW_LIMIT: usize = 200_000;

// ------------------------------------------------------------ инструменты

/// Вид действия: от него зависят значок и цвет карточки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Read,
    Search,
    Edit,
    Run,
    Git,
    Web,
    Image,
    Link,
    Agent,
    Plan,
    Other,
}

impl Kind {
    /// Чтение и поиск идут длинными сериями — в ленте они складываются в одну строку.
    pub fn groups(self) -> bool {
        matches!(self, Kind::Read | Kind::Search)
    }
}

/// Вид, подпись во время работы и подпись после неё.
pub fn describe(action: &str) -> (Kind, &'static str, &'static str) {
    match action {
        "read" | "doc_read" | "sheet_read" | "outline" | "file_info" | "json_query" | "archive_list" => {
            (Kind::Read, tr("Читает"), tr("Прочитано"))
        }
        "list" | "tree" => (Kind::Read, tr("Смотрит папку"), tr("Просмотрена папка")),
        "glob" | "grep" | "search" | "tool_help" | "mcp_tools" => (Kind::Search, tr("Ищет"), tr("Поиск")),
        "edit" | "multi_edit" | "replace_lines" | "insert_lines" => (Kind::Edit, tr("Правит"), tr("Изменено")),
        "write" | "create" | "doc_write" | "sheet_write" | "artifact_save" => {
            (Kind::Edit, tr("Пишет"), tr("Записано"))
        }
        "delete" => (Kind::Edit, tr("Удаляет"), tr("Удалено")),
        "archive_extract" => (Kind::Edit, tr("Распаковывает"), tr("Распаковано")),
        "archive_create" => (Kind::Edit, tr("Упаковывает"), tr("Упаковано")),
        "shell" => (Kind::Run, tr("Выполняет"), tr("Команда")),
        "shell_output" => (Kind::Run, tr("Читает вывод команды"), tr("Вывод команды прочитан")),
        "shell_stop" => (Kind::Run, tr("Останавливает команду"), tr("Команда остановлена")),
        "test" => (Kind::Run, tr("Запускает тесты"), tr("Тесты")),
        "terminal_read" => (Kind::Run, tr("Читает терминал"), tr("Терминал прочитан")),
        "calc" => (Kind::Other, tr("Считает"), tr("Вычислено")),
        "git_status" | "git_diff" | "git_log" => (Kind::Git, tr("Смотрит git"), tr("Проверен git")),
        "git_branch" => (Kind::Git, tr("Создаёт ветку"), tr("Ветка создана")),
        "git_commit" => (Kind::Git, tr("Делает коммит"), tr("Коммит")),
        "git_push" => (Kind::Git, tr("Отправляет в git"), tr("Отправлено в git")),
        "web_fetch" | "http" | "browser_open" => (Kind::Web, tr("Открывает"), tr("Открыто")),
        "image_info" | "image_edit" => (Kind::Image, tr("Обрабатывает картинку"), tr("Картинка обработана")),
        "screen_shot" => (Kind::Image, tr("Снимает экран"), tr("Снимок экрана")),
        "windows_list" | "computer_click" | "computer_type" => {
            (Kind::Other, tr("Управляет компьютером"), tr("Действие на компьютере"))
        }
        "mcp_call" | "tool" | "connector" => (Kind::Link, tr("Вызывает инструмент"), tr("Инструмент")),
        "skill_load" | "skill_list" => (Kind::Plan, tr("Загружает скилл"), tr("Скилл")),
        "subagent" => (Kind::Agent, tr("Запускает субагента"), tr("Субагент")),
        "side_session" | "handoff" | "send_message" | "list_agents" => {
            (Kind::Agent, tr("Обращается к другой сессии"), tr("Другая сессия"))
        }
        "chapter" => (Kind::Plan, tr("Начинает этап"), tr("Этап")),
        "tasks" => (Kind::Plan, tr("Обновляет список задач"), tr("Список задач обновлён")),
        "plan" => (Kind::Plan, tr("Составляет план"), tr("План")),
        "memory_write" => (Kind::Plan, tr("Запоминает"), tr("Запомнено")),
        "now" | "env_info" => (Kind::Other, tr("Смотрит сведения о системе"), tr("Сведения о системе")),
        _ => (Kind::Other, tr("Выполняет"), tr("Выполнено")),
    }
}

/// Строка шага из истории: «3 · read src/main.rs», у субагента — «3 · explore › read …».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step<'a> {
    /// Имя субагента; пусто — действует главный агент.
    pub who: &'a str,
    pub action: &'a str,
    pub arg: &'a str,
}

pub fn parse_step(text: &str) -> Option<Step<'_>> {
    let (number, rest) = text.split_once(" · ")?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (who, rest) = match rest.split_once(" › ") {
        Some((who, rest)) if !who.is_empty() && !who.contains(' ') => (who, rest),
        _ => ("", rest),
    };
    let (action, arg) = rest.split_once(' ').unwrap_or((rest, ""));
    let word = !action.is_empty() && action.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    word.then_some(Step { who, action, arg: arg.trim() })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CardState {
    Running,
    Done { ok: bool, millis: u64 },
    /// Ход оборвался, пока инструмент работал.
    Stopped,
}

/// Карточка инструмента. Живёт, пока открыта программа: в файле сессии остаётся строка шага.
pub struct ToolCard {
    pub action: String,
    pub arg: String,
    pub state: CardState,
    /// Начало ответа инструмента.
    pub preview: String,
    /// Что модель написала перед вызовом.
    pub note: String,
    pub since: Instant,
}

impl ToolCard {
    pub fn running(&self) -> bool {
        self.state == CardState::Running
    }

    pub fn failed(&self) -> bool {
        matches!(self.state, CardState::Done { ok: false, .. })
    }
}

// ------------------------------------------------------------ черновик шага

/// Недописанный вызов инструмента.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    /// Пусто — имя ещё не дописано.
    pub action: String,
    pub arg: String,
    /// Ответ пользователю внутри `done`: его можно показывать, пока он печатается.
    pub message: Option<String>,
    /// Сколько байт вызова уже пришло.
    pub size: usize,
}

/// Текст шага, разложенный на части.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Draft {
    pub thought: String,
    pub prose: String,
    pub call: Option<Call>,
}

impl Draft {
    pub fn of(text: &str) -> Self {
        let (thought, body) = split_think(text);
        let (prose, call) = split_call(body);
        Self { thought, prose: prose.to_string(), call }
    }

    /// Готовый для чтения ответ: сообщение из `done`, а без вызова — сам текст.
    pub fn answer(&self) -> &str {
        match &self.call {
            Some(c) => c.message.as_deref().unwrap_or(""),
            None => &self.prose,
        }
    }
}

/// Рассуждения в `<think>`. Закрывающий тег без открывающего — тоже они: открывающий
/// часть моделей получает из шаблона запроса и в ответе не повторяет.
fn split_think(text: &str) -> (String, &str) {
    if let Some(end) = text.rfind("</think>") {
        let thought = text[..end].replace("<think>", "").replace("</think>", "");
        return (thought.trim().to_string(), text[end + "</think>".len()..].trim_start());
    }
    match text.find("<think>") {
        Some(at) => (text[at + "<think>".len()..].trim().to_string(), text[..at].trim_end()),
        None => ("".into(), text),
    }
}

fn split_call(s: &str) -> (&str, Option<Call>) {
    for (at, _) in s.match_indices('{') {
        let line = s[..at].rsplit('\n').next().unwrap_or("").trim();
        let own_line = line.is_empty() || line == "```json" || line == "```";
        let Some(call) = probe(&s[at..], own_line) else { continue };
        let mut prose = s[..at].trim_end();
        // ограда ```json открыта ради вызова и к тексту не относится
        for fence in ["```json", "```"] {
            if let Some(p) = prose.strip_suffix(fence) {
                prose = p.trim_end();
                break;
            }
        }
        return (prose, Some(call));
    }
    (s, None)
}

/// Вызов ли это инструмента. `None` — обычный текст или код со скобкой.
fn probe(s: &str, own_line: bool) -> Option<Call> {
    let obj = Fields::scan(s)?;
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| obj.get(k))
            .filter(|v| v.raw.starts_with('"'))
            .map(|v| unescape(v.raw))
    };
    let has_args = ARGS.iter().any(|k| obj.get(k).is_some());
    let name = obj
        .get("action")
        .or_else(|| obj.get("tool"))
        .or_else(|| obj.get("tool_name"))
        .or_else(|| obj.get("name").filter(|_| has_args));
    let Some(name) = name else {
        // ключа действия ещё нет: либо он впереди, либо это просто пример JSON в ответе
        let partial = obj.partial_key.as_deref().unwrap_or("");
        let maybe = !partial.is_empty() && ["action", "tool"].iter().any(|k| k.starts_with(partial));
        let early = own_line && obj.items.len() < 3 && s.len() < 2_000;
        let pending = !obj.closed && ((maybe && obj.items.is_empty()) || early);
        return pending.then(|| Call { size: s.len(), ..Call::default() });
    };
    // аргументы бывают и рядом с действием, и внутри "args"
    let nested = ARGS.iter().find_map(|k| obj.get(k)).and_then(|v| Fields::scan(v.raw));
    let inner = |keys: &[&str]| {
        nested.as_ref().and_then(|n| {
            keys.iter()
                .find_map(|k| n.get(k))
                .filter(|v| v.raw.starts_with('"'))
                .map(|v| unescape(v.raw))
        })
    };
    let action = if name.complete && name.raw.starts_with('"') { unescape(name.raw) } else { String::new() };
    let message = (action == "done").then(|| text(&["message", "answer", "value"])).flatten();
    let arg = if action == "mcp_call" {
        [text(&["server"]), text(&["tool"])].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    } else {
        text(&WHAT).or_else(|| inner(&WHAT)).unwrap_or_default()
    };
    Some(Call { action, arg, message, size: s.len() })
}

const ARGS: [&str; 4] = ["args", "arguments", "parameters", "input"];
const WHAT: [&str; 9] = ["path", "file_path", "query", "pattern", "command", "cmd", "url", "title", "name"];

struct Value<'a> {
    raw: &'a str,
    complete: bool,
}

/// Поля верхнего уровня объекта JSON, который может быть оборван.
struct Fields<'a> {
    items: Vec<(&'a str, Value<'a>)>,
    partial_key: Option<String>,
    closed: bool,
}

impl<'a> Fields<'a> {
    fn get(&self, key: &str) -> Option<&Value<'a>> {
        self.items.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// `None` — это точно не объект JSON.
    fn scan(s: &'a str) -> Option<Self> {
        let b = s.as_bytes();
        let mut out = Fields { items: Vec::new(), partial_key: None, closed: false };
        if b.first() != Some(&b'{') {
            return None;
        }
        let mut i = skip_ws(b, 1);
        loop {
            match b.get(i) {
                None => return Some(out),
                Some(b'}') => {
                    out.closed = true;
                    return Some(out);
                }
                Some(b'"') => {}
                Some(_) => return None,
            }
            let (end, complete) = string_end(b, i);
            if !complete {
                out.partial_key = Some(s[i + 1..end].to_string());
                return Some(out);
            }
            let key = &s[i + 1..end - 1];
            i = skip_ws(b, end);
            match b.get(i) {
                None => return Some(out),
                Some(b':') => i = skip_ws(b, i + 1),
                Some(_) => return None,
            }
            if i >= b.len() {
                return Some(out);
            }
            let (end, complete) = value_end(b, i);
            out.items.push((key, Value { raw: &s[i..end], complete }));
            i = skip_ws(b, end);
            match b.get(i) {
                None => return Some(out),
                Some(b',') => i = skip_ws(b, i + 1),
                Some(b'}') => {}
                Some(_) => return None,
            }
        }
    }
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// Конец строки, открытой кавычкой в `i`, и закрыта ли она.
fn string_end(b: &[u8], i: usize) -> (usize, bool) {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return (j + 1, true),
            _ => j += 1,
        }
    }
    (b.len(), false)
}

fn value_end(b: &[u8], i: usize) -> (usize, bool) {
    match b[i] {
        b'"' => string_end(b, i),
        b'{' | b'[' => {
            let (mut depth, mut j) = (0usize, i);
            while j < b.len() {
                match b[j] {
                    b'"' => {
                        j = string_end(b, j).0;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return (j + 1, true);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            (b.len(), false)
        }
        _ => {
            let mut j = i;
            while j < b.len() && !matches!(b[j], b',' | b'}' | b']') && !b[j].is_ascii_whitespace() {
                j += 1;
            }
            // слово вместо значения не сдвигает разбор — вызывающий увидит лишний символ
            (j, j < b.len())
        }
    }
}

/// Строка JSON без кавычек и экранирования; обрыв посреди `\u…` отбрасывается.
fn unescape(raw: &str) -> String {
    let body = raw.strip_prefix('"').unwrap_or(raw);
    let (end, complete) = string_end(raw.as_bytes(), 0);
    let body = if raw.starts_with('"') && complete { &body[..end - 2] } else { body };
    let mut out = String::with_capacity(body.len());
    let mut it = body.chars();
    let mut high: Option<u32> = None;
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => {}
            Some('b' | 'f') => {}
            Some('u') => {
                let hex: String = it.by_ref().take(4).collect();
                let Some(code) = (hex.len() == 4).then(|| u32::from_str_radix(&hex, 16).ok()).flatten() else {
                    break;
                };
                match (high.take(), code) {
                    (_, 0xD800..=0xDBFF) => high = Some(code),
                    (Some(h), 0xDC00..=0xDFFF) => {
                        let full = 0x10000 + ((h - 0xD800) << 10) + (code - 0xDC00);
                        out.extend(char::from_u32(full));
                    }
                    _ => out.extend(char::from_u32(code)),
                }
            }
            Some(c) => out.push(c),
            None => break,
        }
    }
    out
}

// ------------------------------------------------------------ ход

/// Поток одного хода. Текст относится к текущему шагу: следующий шаг начинает его заново,
/// а показанное раньше остаётся в карточках инструментов.
pub struct Live {
    text: String,
    reasoning: String,
    /// Рассуждения предыдущих шагов.
    thoughts: String,
    pub raw: String,
    pub show_raw: bool,
    draft: Draft,
    parsed: bool,
    step_over: bool,
    /// Номер инструмента в ходе → запись ленты с его карточкой.
    pub open: Vec<(u32, String)>,
    pub started: Instant,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            text: String::new(),
            reasoning: String::new(),
            thoughts: String::new(),
            raw: String::new(),
            show_raw: false,
            draft: Draft::default(),
            parsed: true,
            step_over: false,
            open: Vec::new(),
            started: Instant::now(),
        }
    }
}

impl Live {
    pub fn push_text(&mut self, chunk: &str) {
        self.begin_step_if_over();
        self.text.push_str(chunk);
        self.push_raw(chunk);
        self.parsed = false;
    }

    pub fn push_reasoning(&mut self, chunk: &str) {
        self.begin_step_if_over();
        self.reasoning.push_str(chunk);
        self.push_raw(chunk);
    }

    fn push_raw(&mut self, chunk: &str) {
        if self.raw.len() + chunk.len() <= RAW_LIMIT {
            self.raw.push_str(chunk);
        }
    }

    /// Модель дописала шаг. Текст ещё на экране: сотрёт его следующий шаг или карточка.
    pub fn end_step(&mut self) {
        self.step_over = true;
    }

    fn begin_step_if_over(&mut self) {
        if self.step_over {
            self.clear_step();
        }
    }

    /// Убирает текст шага и возвращает написанное перед вызовом инструмента.
    pub fn clear_step(&mut self) -> String {
        let draft = std::mem::take(self.draft_mut());
        for part in [&self.reasoning, &draft.thought] {
            if !part.trim().is_empty() {
                if !self.thoughts.is_empty() {
                    self.thoughts.push_str("\n\n");
                }
                self.thoughts.push_str(part.trim());
            }
        }
        if !self.raw.is_empty() && !self.raw.ends_with("\n\n") {
            self.push_raw("\n\n");
        }
        self.text.clear();
        self.reasoning.clear();
        self.parsed = true;
        self.step_over = false;
        draft.prose
    }

    fn draft_mut(&mut self) -> &mut Draft {
        if !self.parsed {
            self.draft = Draft::of(&self.text);
            self.parsed = true;
        }
        &mut self.draft
    }

    pub fn draft(&mut self) -> &Draft {
        self.draft_mut()
    }

    /// Рассуждения шага: из отдельного потока или из `<think>` в тексте.
    pub fn thought(&mut self) -> &str {
        if self.reasoning.trim().is_empty() {
            &self.draft_mut().thought
        } else {
            self.reasoning.trim()
        }
    }

    /// Все рассуждения хода — для записи в историю.
    pub fn all_thoughts(mut self) -> String {
        self.clear_step();
        self.thoughts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_never_reaches_the_reader_at_any_cut() {
        let full = "Посмотрю файл.\n```json\n{\"action\":\"read\",\"path\":\"src/main.rs\"}\n```";
        for (cut, _) in full.char_indices().skip(1) {
            let d = Draft::of(&full[..cut]);
            assert!(!d.prose.contains("action") && !d.prose.contains("{"), "{cut}: {:?}", d.prose);
        }
        let d = Draft::of(full);
        assert_eq!(d.prose, "Посмотрю файл.");
        let call = d.call.unwrap();
        assert_eq!((call.action.as_str(), call.arg.as_str()), ("read", "src/main.rs"));
    }

    #[test]
    fn the_final_answer_is_readable_while_it_is_typed() {
        let full = r#"{"action":"done","message":"Готово:\n**строка** \"в кавычках\" \u0416 \ud83d\ude00 и C:\\Temp"}"#;
        let mut last = 0;
        for (cut, _) in full.char_indices().skip(1) {
            let d = Draft::of(&full[..cut]);
            assert!(!d.answer().contains("action"), "{:?}", d.answer());
            assert!(d.answer().len() >= last, "ответ не должен укорачиваться: {:?}", d.answer());
            last = d.answer().len();
        }
        assert_eq!(Draft::of(full).answer(), "Готово:\n**строка** \"в кавычках\" Ж \u{1F600} и C:\\Temp");
    }

    #[test]
    fn other_call_shapes_are_recognised() {
        let d = Draft::of(r#"{"tool":"grep","arguments":{"pattern":"TODO"}}"#);
        assert_eq!(d.call.map(|c| (c.action, c.arg)), Some(("grep".into(), "TODO".into())));
        let d = Draft::of(r#"{"path":"a.rs","action":"read"}"#);
        assert_eq!(d.call.map(|c| (c.action, c.arg)), Some(("read".into(), "a.rs".into())));
        let d = Draft::of(r#"{"action":"mcp_call","server":"docs","tool":"find","args":{"q":1}}"#);
        assert_eq!(d.call.map(|c| c.arg), Some("docs · find".into()));
    }

    #[test]
    fn code_and_json_examples_stay_in_the_text() {
        for text in [
            "Так:\n```rust\nfn main() {\n    println!(\"{}\", 1);\n}\n```",
            "Файл настроек:\n```json\n{\"name\": \"demo\", \"port\": 8080}\n```\nГотово.",
            "class A\n{\n  int x;\n};",
            "множество {1, 2, 3} и {\"a\"}",
        ] {
            let d = Draft::of(text);
            assert_eq!((d.prose.as_str(), d.call), (text, None));
        }
    }

    #[test]
    fn reasoning_tags_are_split_off() {
        let d = Draft::of("<think>так, {\"action\"</think>Ответ");
        assert_eq!((d.thought.as_str(), d.prose.as_str()), ("так, {\"action\"", "Ответ"));
        assert_eq!(Draft::of("<think>ещё дум").thought, "ещё дум");
        assert_eq!(Draft::of("без открытия</think>Ответ").prose, "Ответ");
    }

    #[test]
    fn a_new_step_starts_with_an_empty_draft() {
        let mut l = Live::default();
        l.push_reasoning("сначала прочитать");
        l.push_text("Читаю. {\"action\":\"read\",\"path\":\"a\"}");
        l.end_step();
        assert_eq!(l.clear_step(), "Читаю.");
        l.push_text("Ответ");
        assert_eq!(l.draft().prose, "Ответ");
        l.end_step();
        l.push_text("Второй");
        assert_eq!(l.draft().prose, "Второй");
        assert!(l.raw.contains("\"action\"") && l.raw.contains("Второй"), "сырой текст хода сохраняется");
        assert_eq!(l.all_thoughts(), "сначала прочитать");
    }

    #[test]
    fn step_lines_are_parsed_and_notes_are_not() {
        assert_eq!(parse_step("3 · read src/main.rs"), Some(Step { who: "", action: "read", arg: "src/main.rs" }));
        assert_eq!(parse_step("12 · tasks "), Some(Step { who: "", action: "tasks", arg: "" }));
        assert_eq!(parse_step("4 · explore › grep a › b"), Some(Step { who: "explore", action: "grep", arg: "a › b" }));
        for note in ["Скилл /debug подобран к задаче", "Подставлен @a.rs", "x · read", "1 · Чтение"] {
            assert_eq!(parse_step(note), None);
        }
    }

    #[test]
    fn every_known_tool_has_its_own_title() {
        let generic = describe("нет такого").1;
        for t in bflink_code::tools::catalog() {
            if matches!(t.name, "done" | "shell") {
                continue;
            }
            assert_ne!(describe(t.name).1, generic, "{}", t.name);
        }
    }
}
