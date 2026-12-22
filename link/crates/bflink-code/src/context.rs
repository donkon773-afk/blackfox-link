//! Контекст модели: оценка токенов, бюджет и переписка одного хода.
//!
//! [`History`] держит переписку так, чтобы она всегда помещалась в окно модели, и при этом
//! никогда не теряет системный промпт и задачу пользователя. Сначала сжимаются большие
//! ответы инструментов, начиная со старых, и только потом выбрасываются самые старые пары.

use std::collections::VecDeque;

use serde_json::Value;

use crate::providers::RichMessage;
use crate::util::clip_chars;

/// Сколько вывода инструмента модель видит целиком.
pub const OUTPUT_CHARS: usize = 8000;
/// Служебные токены вокруг одного сообщения (роль и разделители шаблона чата).
const MESSAGE_OVERHEAD: usize = 4;
/// Картинка в запросе: точное число зависит от модели, берём с запасом.
const IMAGE_TOKENS: usize = 1000;

/// Вес символа в сотых долях токена. Кириллица в распространённых словарях стоит почти
/// вдвое дороже латиницы, поэтому делить длину текста на четыре для русского нельзя.
fn token_weight(c: char) -> usize {
    match c {
        ' ' => 5,
        '\t' => 30,
        '\r' => 0,
        '\n' => 60,
        'a'..='z' | 'A'..='Z' => 25,
        '0'..='9' => 80,
        c if c.is_ascii() => 55,
        '\u{0400}'..='\u{052F}' => 45,
        '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}' => 100,
        c if (c as u32) >= 0x1F000 => 200,
        _ => 70,
    }
}

/// Примерное число токенов в тексте (с небольшим запасом).
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().map(token_weight).sum::<usize>().div_ceil(100)
}

/// Сколько переписки помещается в модель. Если сервер назвал размер окна, счёт идёт в
/// токенах; если нет — в символах, по прежнему пределу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    limit: usize,
    tokens: bool,
}

impl Budget {
    pub fn chars(limit: usize) -> Self {
        Self { limit, tokens: false }
    }

    /// Окно `window` токенов, из которого `answer` оставлено под ответ модели.
    pub fn window(window: usize, answer: usize) -> Self {
        // оценка неточна: пятипроцентный запас дешевле отказа сервера
        let limit = window.saturating_sub(answer).saturating_sub(window / 20);
        Self { limit: limit.max(256), tokens: true }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    fn weight(&self, c: char) -> usize {
        if self.tokens {
            token_weight(c)
        } else {
            100
        }
    }

    pub fn cost(&self, text: &str) -> usize {
        text.chars().map(|c| self.weight(c)).sum::<usize>().div_ceil(100)
    }

    fn message(&self, m: &RichMessage) -> usize {
        if self.tokens {
            self.cost(&m.text) + MESSAGE_OVERHEAD + m.images.len() * IMAGE_TOKENS
        } else {
            self.cost(&m.text)
        }
    }

    /// Начало текста, которое стоит не больше `limit`.
    pub fn clip<'a>(&self, text: &'a str, limit: usize) -> &'a str {
        let mut sum = 0;
        for (i, c) in text.char_indices() {
            sum += self.weight(c);
            if sum > limit * 100 {
                return &text[..i];
            }
        }
        text
    }

    /// Конец текста, который стоит не больше `limit`.
    fn clip_tail<'a>(&self, text: &'a str, limit: usize) -> &'a str {
        let mut sum = 0;
        for (i, c) in text.char_indices().rev() {
            sum += self.weight(c);
            if sum > limit * 100 {
                return &text[i + c.len_utf8()..];
            }
        }
        text
    }

    /// Начало и конец длинного текста с пометкой о пропуске; короткий возвращается как есть.
    pub fn shorten(&self, text: &str, limit: usize) -> String {
        if self.cost(text) <= limit {
            return text.to_string();
        }
        let mark = format!("\n[… cut, was {} characters …]\n", text.chars().count());
        let room = limit.saturating_sub(self.cost(&mark));
        let head = self.clip(text, room * 2 / 3);
        let tail = self.clip_tail(&text[head.len()..], room / 3);
        format!("{head}{mark}{tail}")
    }
}

/// Раздел системного промпта. При нехватке места первыми сокращаются разделы с меньшим `rank`.
pub struct Section {
    pub rank: u8,
    pub text: String,
}

/// Собирает разделы в исходном порядке так, чтобы вместе они стоили не больше `limit`.
pub fn fit_sections(budget: Budget, limit: usize, mut parts: Vec<Section>) -> String {
    let mut over = parts.iter().map(|p| budget.cost(&p.text)).sum::<usize>().saturating_sub(limit);
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|&i| parts[i].rank);
    for i in order {
        if over == 0 {
            break;
        }
        let have = budget.cost(&parts[i].text);
        let mut keep = have.saturating_sub(over);
        // от раздела в несколько слов толку нет — убираем целиком
        if keep < budget.limit / 100 {
            keep = 0;
        }
        parts[i].text = if keep == 0 { String::new() } else { cut_section(budget, &parts[i].text, keep) };
        over = over.saturating_sub(have - budget.cost(&parts[i].text).min(have));
    }
    parts.into_iter().map(|p| p.text).collect()
}

/// Обрезает раздел по целой строке: половина JSON-примера хуже, чем его отсутствие.
fn cut_section(budget: Budget, text: &str, keep: usize) -> String {
    const MARK: &str = "\n[truncated]\n";
    let head = budget.clip(text, keep.saturating_sub(budget.cost(MARK)));
    let head = head.rfind('\n').filter(|&i| i > head.len() / 2).map_or(head, |i| &head[..i]);
    format!("{head}{MARK}")
}

/// Один шаг: что ответила модель и что вернул инструмент.
struct Step {
    brief: String,
    /// Ответ модели дословно.
    said: String,
    /// Разобранное действие: из него собирается короткая запись. `Null` — ответ не разобран.
    call: Value,
    output: String,
    short: bool,
}

impl Step {
    /// Сокращает сказанное моделью, оставляя правильный JSON: обрывок в истории она
    /// повторяла бы как образец.
    fn shorten_said(&mut self, budget: Budget, limit: usize) {
        if budget.cost(&self.said) <= limit {
            return;
        }
        self.said = if self.call.is_null() {
            budget.shorten(&self.said, limit)
        } else {
            shorten_values(budget, &mut self.call, limit / 3);
            self.call.to_string()
        };
    }
}

/// Переписка одного хода: системный промпт, прошлые сообщения, задача и шаги.
pub struct History {
    budget: Budget,
    system: String,
    past: VecDeque<RichMessage>,
    task: RichMessage,
    steps: VecDeque<Step>,
    /// Что было в выброшенных шагах — по нескольку слов, чтобы модель не начинала сначала.
    dropped: Vec<String>,
    /// Напоминание о языке ответа ([`History::answer_like`]).
    language: String,
}

impl History {
    /// `extras` — тексты упомянутых файлов и вложений: они сокращаются раньше самой задачи.
    pub fn new(
        budget: Budget,
        system: String,
        past: Vec<RichMessage>,
        task: &str,
        extras: &[String],
        images: Vec<String>,
    ) -> Self {
        let text = fit_task(budget, budget.limit / 2, task, extras);
        let mut h = Self {
            budget,
            system,
            past: past.into(),
            task: RichMessage { role: "user", text, images },
            steps: VecDeque::new(),
            dropped: Vec::new(),
            language: String::new(),
        };
        // прошлая переписка не должна занять место, нужное шагам этого хода
        let room = budget.limit * 7 / 10;
        while h.past.len() > 1 && h.used() > room {
            h.past.pop_front();
        }
        // остальное решает fit(): последнее прошлое сообщение останется, если помещается
        h.fit();
        h
    }

    /// Называет язык ответа по сообщению пользователя: после ряда английских выводов малая модель
    /// забывает общую просьбу из системного промпта. Строка стоит в конце каждого вывода, а не
    /// только последнего: иначе она переезжала бы с шага на шаг, и сервер каждый раз заново
    /// обрабатывал бы уже прочитанное. Сами слова пользователя без приложений уходят как есть: в
    /// следующем ходе они повторятся такими же. В сессию строка не попадает.
    pub fn answer_like(mut self, user_text: &str) -> Self {
        if let Some(name) = cyrillic_language(user_text) {
            self.language = format!("\n\n[Any text for the user must be in {name}, unless they asked for another language.]");
            if self.task.text != user_text {
                self.task.text.push_str(&self.language);
            }
            self.fit();
        }
        self
    }

    fn note(&self) -> String {
        if self.dropped.is_empty() {
            return String::new();
        }
        // последние шаги важнее первых
        let mut list = String::new();
        for d in self.dropped.iter().rev() {
            if list.chars().count() + d.chars().count() > 600 {
                break;
            }
            list = if list.is_empty() { d.clone() } else { format!("{d}; {list}") };
        }
        format!("\n\n[Already done in this turn, details removed to save space: {list}]")
    }

    fn used(&self) -> usize {
        self.messages().iter().map(|m| self.budget.message(m)).sum()
    }

    /// Сообщения для модели. Роли чередуются: шаблоны некоторых моделей не принимают двух
    /// сообщений одной роли подряд.
    pub fn messages(&self) -> Vec<RichMessage> {
        let mut out = Vec::with_capacity(2 + self.past.len() + self.steps.len() * 2);
        out.push(RichMessage::text("system", self.system.clone()));
        out.extend(self.past.iter().cloned());
        let mut task = self.task.clone();
        task.text.push_str(&self.note());
        out.push(task);
        for s in &self.steps {
            out.push(RichMessage::text("assistant", s.said.clone()));
            out.push(RichMessage::text("user", format!("{}{}", s.output, self.language)));
        }
        let mut merged: Vec<RichMessage> = Vec::with_capacity(out.len());
        for m in out {
            match merged.last_mut() {
                // ответ без вопроса остаётся после выброса старых сообщений
                Some(last) if last.role == "system" && m.role == "assistant" => {}
                Some(last) if last.role == m.role => {
                    last.text.push_str("\n\n");
                    last.text.push_str(&m.text);
                    last.images.extend(m.images);
                }
                _ => merged.push(m),
            }
        }
        merged
    }

    /// Записывает шаг и приводит переписку к размеру окна. `brief` — действие в двух словах,
    /// `said` — ответ модели, `call` — разобранное из него действие (или список).
    pub fn push(&mut self, brief: impl Into<String>, said: &str, call: Value, output: &str) {
        let output = clip_output(output, OUTPUT_CHARS);
        self.steps.push_back(Step { brief: brief.into(), said: said.to_string(), call, output, short: false });
        self.fit();
    }

    /// Сокращает переписку: сервер не принял запрос такой длины, значит окно меньше, чем
    /// считалось. Отсчёт — от отправленного, а не от предела, до которого он мог не дойти.
    pub fn shrink(&mut self) {
        self.budget.limit = (self.used().min(self.budget.limit) * 6 / 10).max(256);
        if self.budget.cost(&self.system) > self.budget.limit / 2 {
            self.system = cut_section(self.budget, &self.system, self.budget.limit / 2);
        }
        self.fit();
    }

    /// Заполнение контекста в символах: сколько занято и сколько поместилось бы такого же
    /// текста. Шкале нужны одни и те же единицы, в чём бы ни считался бюджет.
    pub fn fill(&self) -> (usize, usize) {
        let messages = self.messages();
        let chars: usize = messages.iter().map(|m| m.text.chars().count()).sum();
        if !self.budget.tokens {
            return (chars, self.budget.limit);
        }
        let cost = messages.iter().map(|m| self.budget.message(m)).sum::<usize>().max(1);
        // округление убирает дрожание предела от шага к шагу
        (chars, (chars * self.budget.limit / cost).div_ceil(500) * 500)
    }

    fn fit(&mut self) {
        if self.used() <= self.budget.limit {
            return;
        }
        // Освобождаем с запасом: иначе переписка менялась бы с начала на каждом шаге, а
        // сервер каждый раз заново обрабатывал бы весь запрос вместо одного нового сообщения.
        let goal = self.budget.limit * 8 / 10;
        let short = (self.budget.limit / 25).clamp(60, 600);
        for i in 0..self.steps.len().saturating_sub(1) {
            if self.used() <= goal {
                return;
            }
            let s = &mut self.steps[i];
            if !s.short {
                s.short = true;
                s.output = self.budget.shorten(&s.output, short);
                s.shorten_said(self.budget, short);
            }
        }
        while self.used() > goal {
            if self.past.pop_front().is_some() {
                continue;
            }
            if self.steps.len() < 2 {
                break;
            }
            if let Some(s) = self.steps.pop_front() {
                self.dropped.push(s.brief);
            }
        }
        // остался один шаг, и он сам больше окна
        let over = self.used().saturating_sub(self.budget.limit);
        if over > 0 {
            if let Some(s) = self.steps.back_mut() {
                s.shorten_said(self.budget, self.budget.limit / 8);
            }
            let over = self.used().saturating_sub(self.budget.limit);
            if let Some(s) = self.steps.back_mut() {
                let have = self.budget.cost(&s.output);
                s.output = self.budget.shorten(&s.output, have.saturating_sub(over).max(60));
            }
        }
    }
}

/// Ответ инструмента для модели: длинный обрезается с явной пометкой, иначе модель примет
/// оборванный файл за целый.
pub fn clip_output(text: &str, limit: usize) -> String {
    let head = clip_chars(text, limit);
    if head.len() == text.len() {
        return text.to_string();
    }
    format!("{head}\n[… cut, was {} characters …]", text.chars().count())
}

/// Русский или украинский, если пользователь пишет на нём. Решают слова, а не буквы: путь или имя
/// функции в просьбе часто длиннее её самой.
fn cyrillic_language(text: &str) -> Option<&'static str> {
    let cyrillic = |c: char| ('\u{400}'..='\u{52f}').contains(&c);
    let (mut own, mut other) = (0, 0);
    for word in text.split_whitespace() {
        if word.contains(cyrillic) {
            own += 1;
        } else if word.contains(char::is_alphabetic) {
            other += 1;
        }
    }
    if own == 0 || own < other {
        return None;
    }
    let (mut uk, mut ru) = (0, 0);
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'і' | 'ї' | 'є' | 'ґ' => uk += 1,
            'ы' | 'э' | 'ъ' | 'ё' => ru += 1,
            'а'..='я' => {}
            // другой язык с кириллицей: лучше промолчать, чем назвать не тот
            c if cyrillic(c) => return None,
            _ => {}
        }
    }
    // в коротком сообщении особых букв может не быть: тогда решают частые слова
    if uk == ru {
        const RU: [&str; 21] = [
            "и", "что", "как", "если", "или", "почему", "только", "нужно", "надо", "где", "сделай", "проверь", "исправь", "добавь", "продолжай", "покажи",
            "открой", "обнови", "создай", "найди", "удали",
        ];
        const UK: [&str; 14] = ["та", "що", "як", "якщо", "або", "чому", "треба", "де", "щоб", "чи", "зроби", "виправ", "додай", "продовжуй"];
        for word in text.to_lowercase().split(|c: char| !c.is_alphabetic()) {
            ru += usize::from(RU.contains(&word));
            uk += usize::from(UK.contains(&word));
        }
    }
    Some(match uk.cmp(&ru) {
        std::cmp::Ordering::Greater => "Ukrainian",
        std::cmp::Ordering::Less => "Russian",
        // лучше не назвать язык, чем назвать не тот
        std::cmp::Ordering::Equal => "the language of their message (Russian or Ukrainian), not in English",
    })
}

/// Задача и приложенные тексты. Слова пользователя сохраняются целиком, пока помещаются;
/// оставшееся место делится между файлами поровну.
fn fit_task(budget: Budget, limit: usize, task: &str, extras: &[String]) -> String {
    let mut out = budget.shorten(task, limit);
    let mut room = limit.saturating_sub(budget.cost(&out));
    for (i, e) in extras.iter().enumerate() {
        let share = room / (extras.len() - i);
        let part = budget.shorten(e, share.max(40));
        room = room.saturating_sub(budget.cost(&part));
        out.push_str("\n\n");
        out.push_str(&part);
    }
    out
}

/// Сокращает длинные строки действия (например, `content` у `write`).
fn shorten_values(budget: Budget, v: &mut Value, limit: usize) {
    match v {
        Value::String(s) if budget.cost(s) > limit => *s = budget.shorten(s, limit),
        Value::Array(a) => {
            a.truncate(8);
            a.iter_mut().for_each(|x| shorten_values(budget, x, limit));
        }
        Value::Object(o) => o.values_mut().for_each(|x| shorten_values(budget, x, limit)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn act(h: &mut History, call: Value, output: &str) {
        let brief = format!("{} {}", call["action"].as_str().unwrap_or(""), call["path"].as_str().unwrap_or(""));
        h.push(brief, &call.to_string(), call, output);
    }

    #[test]
    fn russian_costs_more_than_english() {
        let ru = "Проверь, пожалуйста, почему сервер падает при запуске второй карты, и опиши причину.";
        let en = "Please check why the server crashes when the second card starts and describe the cause.";
        let per = |t: &str| t.chars().count() as f64 / estimate_tokens(t) as f64;
        assert!((2.0..3.0).contains(&per(ru)), "{}", per(ru));
        assert!((3.5..5.0).contains(&per(en)), "{}", per(en));
    }

    #[test]
    fn task_and_system_survive_any_pressure() {
        for budget in [Budget::chars(3000), Budget::window(2048, 512)] {
            let role = |i: usize| ["user", "assistant"][i % 2];
            let past = (0..10).map(|i| RichMessage::text(role(i), format!("старое {i} {}", "я".repeat(300)))).collect();
            let mut h = History::new(budget, "СИСТЕМА".into(), past, "ЗАДАЧА пользователя", &[], Vec::new());
            for i in 0..12 {
                act(&mut h, json!({"action": "read", "path": format!("f{i}")}), &"текст ".repeat(800));
                let m = h.messages();
                assert_eq!((m[0].role, m[0].text.as_str()), ("system", "СИСТЕМА"));
                assert!(m.iter().any(|x| x.text.starts_with("ЗАДАЧА пользователя")), "шаг {i}");
                assert!(m[m.len() - 2].text.contains(&format!("f{i}")), "последнее действие на месте");
                assert!(h.used() <= budget.limit(), "{} > {}", h.used(), budget.limit());
                assert!(m.windows(2).all(|p| p[0].role != p[1].role), "роли чередуются");
            }
            assert!(h.messages().iter().any(|m| m.text.contains("read f1")), "след выброшенных шагов");
        }
    }

    #[test]
    fn old_outputs_shrink_before_anything_is_dropped() {
        let past = vec![RichMessage::text("user", "прошлый вопрос"), RichMessage::text("assistant", "прошлый ответ")];
        let mut h = History::new(Budget::chars(12_000), "s".into(), past, "t", &[], Vec::new());
        act(&mut h, json!({"action": "read", "path": "a"}), &"a".repeat(6000));
        act(&mut h, json!({"action": "read", "path": "b"}), &"b".repeat(6500));
        let m = h.messages();
        assert!(m.iter().any(|x| x.text == "прошлый вопрос"), "прошлое ещё помещается");
        assert_eq!(m.len(), 8);
        assert!(m[5].text.contains("cut") && m[5].text.chars().count() < 700);
        assert_eq!(m[7].text.chars().count(), 6500, "свежий вывод целый");
    }

    #[test]
    fn language_is_named_only_when_it_is_clear() {
        for (text, want) in [
            ("Проверь файл и опиши ошибку", Some("Russian")),
            ("Перевір файл і опиши помилку", Some("Ukrainian")),
            ("Открой src/components/SettingsPanel.tsx", Some("Russian")),
            ("Почини это: error[E0382]: borrow of moved value in main.rs line 10", None),
            ("Обнови документацию проекта и тесты", Some("Russian")),
            ("Зроби тести та запусти", Some("Ukrainian")),
            ("Запусти main.py", Some("the language of their message (Russian or Ukrainian), not in English")),
            ("Fix the bug in main.rs", None),
            ("Праверце файл і скажыце, што ў ім", None),
            ("```123```", None),
            ("", None),
        ] {
            assert_eq!(cyrillic_language(text), want, "{text}");
        }
    }

    #[test]
    fn language_note_stays_in_place_from_step_to_step() {
        let note = "must be in Ukrainian";
        let budget = Budget::chars(6000);
        let mut h = History::new(budget, "s".into(), vec![RichMessage::text("user", "Перше"), RichMessage::text("assistant", "Так")], "Друге", &[], Vec::new())
            .answer_like("Зроби це і поясни");
        let mut before = h.messages();
        assert!(before[3].text.starts_with("Друге") && before[3].text.contains(note));
        assert!(!before[1].text.contains(note), "прошлые сообщения не меняются");
        for i in 0..3 {
            act(&mut h, json!({"action": "read", "path": format!("f{i}")}), "output");
            let now = h.messages();
            assert!(now.last().unwrap().text.ends_with("another language.]"));
            // отправленное раньше остаётся тем же: сервер обрабатывает только новое
            assert!(before.iter().zip(&now).all(|(a, b)| a.text == b.text && a.role == b.role));
            before = now;
        }
        act(&mut h, json!({"action": "read", "path": "big"}), &"x".repeat(9000));
        assert!(h.used() <= budget.limit() && h.messages().last().unwrap().text.contains(note), "место под строку учтено");
    }

    #[test]
    fn long_written_content_stays_valid_json() {
        let mut h = History::new(Budget::chars(6000), "s".into(), Vec::new(), "t", &[], Vec::new());
        act(&mut h, json!({"action": "write", "path": "a.rs", "content": "x\n".repeat(2500)}), "ok");
        act(&mut h, json!({"action": "test"}), &"y".repeat(3000));
        let m = h.messages();
        let v: Value = serde_json::from_str(&m[2].text).expect("действие осталось JSON");
        assert_eq!(v["path"], "a.rs");
        assert!(m[2].text.len() < 1000);
    }

    #[test]
    fn sections_are_cut_by_rank() {
        let b = Budget::chars(10_000);
        let s = |rank, c: &str, n| Section { rank, text: format!("{}\n", c.repeat(n)) };
        let out = fit_sections(b, 1000, vec![s(9, "a", 600), s(1, "b", 600), s(5, "c", 300)]);
        assert!(out.contains(&"a".repeat(600)) && out.contains(&"c".repeat(300)));
        assert!(!out.contains(&"b".repeat(200)), "малый ранг уходит первым");
        assert!(b.cost(&out) <= 1000);
    }

    #[test]
    fn attachments_give_way_to_the_task() {
        let b = Budget::chars(2000);
        let h = History::new(b, "s".into(), Vec::new(), &"ц".repeat(700), &["Ф".repeat(5000)], Vec::new());
        let t = &h.messages()[1].text;
        assert!(t.starts_with(&"ц".repeat(700)) && t.contains("cut"));
        assert!(t.chars().count() <= 1010);
    }
}
