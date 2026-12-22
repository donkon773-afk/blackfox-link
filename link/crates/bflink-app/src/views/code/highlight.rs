//! Лёгкая подсветка кода в переписке: слова, строки, числа и комментарии без разбора
//! грамматики. Ошибиться в редком случае не страшно — важно не подвисать на любом вводе.

use std::ops::Range;

use eframe::egui::Color32;

use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tok {
    Plain,
    Keyword,
    Type,
    Text,
    Number,
    Comment,
    Call,
    /// Переменные `$x`, `_x`, ключи JSON, макросы и атрибуты.
    Mark,
    Added,
    Removed,
}

impl Tok {
    pub fn color(self) -> Color32 {
        match self {
            Tok::Plain => Color32::from_rgb(0xcf, 0xd2, 0xe8),
            Tok::Keyword => Color32::from_rgb(0xfb, 0x9b, 0x5c),
            Tok::Type => Color32::from_rgb(0x8d, 0xb7, 0xff),
            Tok::Text => Color32::from_rgb(0x93, 0xd7, 0xa6),
            Tok::Number => Color32::from_rgb(0xf2, 0xc9, 0x7d),
            Tok::Comment => Color32::from_rgb(0x74, 0x79, 0x9c),
            Tok::Call => Color32::from_rgb(0x7f, 0xd8, 0xe8),
            Tok::Mark => Color32::from_rgb(0xc3, 0xb1, 0xf5),
            Tok::Added => theme::OK,
            Tok::Removed => theme::ERR,
        }
    }
}

struct Lang {
    names: &'static [&'static str],
    /// Как подписать блок.
    label: &'static str,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    /// Регистр не важен (SQF, PowerShell).
    any_case: bool,
}

const RUST: Lang = Lang {
    names: &["rust", "rs"],
    label: "Rust",
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false",
        "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
        "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
    ],
    types: &[
        "bool", "char", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "str", "u8", "u16", "u32", "u64",
        "u128", "usize",
    ],
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: "\"",
    any_case: false,
};

const PYTHON: Lang = Lang {
    names: &["python", "py", "python3"],
    label: "Python",
    keywords: &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
        "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
        "match", "nonlocal", "not", "or", "pass", "raise", "return", "self", "try", "while", "with", "yield",
    ],
    types: &["bool", "bytes", "dict", "float", "int", "list", "object", "set", "str", "tuple"],
    line: &["#"],
    block: None,
    quotes: "\"'",
    any_case: false,
};

const SQF: Lang = Lang {
    names: &["sqf", "sqs", "arma"],
    label: "SQF",
    keywords: &[
        "and", "breakout", "breakto", "breakwith", "call", "case", "catch", "continue", "continuewith", "default",
        "do", "else", "exitwith", "false", "for", "foreach", "from", "if", "isnil", "nil", "not", "or", "params",
        "private", "scopename", "sleep", "spawn", "step", "switch", "then", "throw", "to", "true", "try",
        "waituntil", "while", "with",
    ],
    types: &[
        "allgroups", "allplayers", "allunits", "blufor", "civilian", "diag_log", "east", "execvm", "grpnull",
        "hint", "independent", "missionnamespace", "objnull", "opfor", "player", "remoteexec", "resistance",
        "systemchat", "uinamespace", "west",
    ],
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: "\"'",
    any_case: true,
};

const JS: Lang = Lang {
    names: &["javascript", "js", "jsx", "mjs", "typescript", "ts", "tsx"],
    label: "JavaScript",
    keywords: &[
        "abstract", "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "default",
        "delete", "do", "else", "enum", "export", "extends", "false", "finally", "for", "from", "function", "if",
        "implements", "import", "in", "instanceof", "interface", "let", "new", "null", "of", "private", "public",
        "readonly", "return", "static", "super", "switch", "this", "throw", "true", "try", "type", "typeof",
        "undefined", "var", "void", "while", "yield",
    ],
    types: &["any", "boolean", "never", "number", "object", "string", "unknown"],
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: "\"'`",
    any_case: false,
};

const JSON: Lang = Lang {
    names: &["json", "jsonc", "json5"],
    label: "JSON",
    keywords: &["false", "null", "true"],
    types: &[],
    line: &["//"],
    block: None,
    quotes: "\"",
    any_case: false,
};

const POWERSHELL: Lang = Lang {
    names: &["powershell", "ps1", "pwsh", "ps"],
    label: "PowerShell",
    keywords: &[
        "begin", "break", "catch", "class", "continue", "do", "else", "elseif", "end", "exit", "filter", "finally",
        "for", "foreach", "function", "if", "in", "param", "process", "return", "switch", "throw", "trap", "try",
        "until", "using", "while",
    ],
    types: &[],
    line: &["#"],
    block: Some(("<#", "#>")),
    quotes: "\"'",
    any_case: true,
};

const C_LIKE: Lang = Lang {
    names: &[
        "c", "h", "cpp", "c++", "cc", "hpp", "cs", "csharp", "java", "kotlin", "kt", "go", "swift", "glsl", "wgsl",
        "hlsl", "ext", "cfg",
    ],
    label: "C",
    keywords: &[
        "auto", "break", "case", "catch", "class", "const", "constexpr", "continue", "default", "defer", "delete",
        "do", "else", "enum", "explicit", "extends", "extern", "false", "final", "finally", "for", "func", "fun",
        "goto", "if", "implements", "import", "in", "inline", "interface", "internal", "let", "namespace", "new",
        "nil", "null", "nullptr", "operator", "override", "package", "private", "protected", "public", "range",
        "return", "sealed", "select", "sizeof", "static", "struct", "switch", "template", "this", "throw", "true",
        "try", "type", "typedef", "typename", "union", "using", "val", "var", "virtual", "volatile", "when", "while",
    ],
    types: &[
        "bool", "boolean", "byte", "char", "double", "float", "int", "int32_t", "int64_t", "long", "object", "short",
        "signed", "size_t", "string", "uint", "uint32_t", "uint64_t", "uint8_t", "unsigned", "void",
    ],
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: "\"'",
    any_case: false,
};

const SHELL: Lang = Lang {
    names: &["bash", "sh", "shell", "zsh", "console"],
    label: "Shell",
    keywords: &[
        "case", "do", "done", "elif", "else", "esac", "exit", "export", "fi", "for", "function", "if", "in", "local",
        "return", "then", "until", "while",
    ],
    types: &[],
    line: &["#"],
    block: None,
    quotes: "\"'",
    any_case: false,
};

const TOML: Lang = Lang {
    names: &["toml", "yaml", "yml", "ini"],
    label: "TOML",
    keywords: &["false", "null", "true"],
    types: &[],
    line: &["#"],
    block: None,
    quotes: "\"'",
    any_case: false,
};

const LANGS: [&Lang; 9] = [&RUST, &PYTHON, &SQF, &JS, &JSON, &POWERSHELL, &C_LIKE, &SHELL, &TOML];

/// Для большего кода раскраска не нужна: его листают, а не читают.
const LIMIT: usize = 200_000;

fn find(lang: &str) -> Option<&'static Lang> {
    let name = lang.trim().to_ascii_lowercase();
    LANGS.into_iter().find(|l| l.names.contains(&name.as_str()))
}

/// Подпись блока: понятное имя, а для незнакомого языка — то, что написала модель.
pub fn label(lang: &str) -> String {
    let short = lang.split_whitespace().next().unwrap_or("");
    match (short.to_ascii_lowercase().as_str(), find(short)) {
        ("ts" | "tsx" | "typescript", _) => "TypeScript".into(),
        ("cpp" | "c++" | "cc" | "hpp", _) => "C++".into(),
        ("cs" | "csharp", _) => "C#".into(),
        ("java", _) => "Java".into(),
        ("go", _) => "Go".into(),
        ("kotlin" | "kt", _) => "Kotlin".into(),
        ("ext" | "cfg", _) => "Config".into(),
        ("yaml" | "yml", _) => "YAML".into(),
        ("ini", _) => "INI".into(),
        ("diff" | "patch", _) => "Diff".into(),
        (_, Some(l)) => l.label.into(),
        _ => short.chars().take(24).collect(),
    }
}

/// Куски текста по порядку, без пропусков и нахлёстов.
pub fn highlight(lang: &str, code: &str) -> Vec<(Range<usize>, Tok)> {
    let short = lang.split_whitespace().next().unwrap_or("");
    if matches!(short.to_ascii_lowercase().as_str(), "diff" | "patch") {
        return diff(code);
    }
    match find(short) {
        Some(l) if code.len() <= LIMIT => scan(l, code),
        _ if code.is_empty() => Vec::new(),
        _ => vec![(0..code.len(), Tok::Plain)],
    }
}

fn diff(code: &str) -> Vec<(Range<usize>, Tok)> {
    let mut out = Out::new(code);
    for line in code.split_inclusive('\n') {
        let tok = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
            Tok::Call
        } else if line.starts_with('+') {
            Tok::Added
        } else if line.starts_with('-') {
            Tok::Removed
        } else {
            Tok::Plain
        };
        out.push(line.len(), tok);
    }
    out.spans
}

struct Out<'a> {
    code: &'a str,
    spans: Vec<(Range<usize>, Tok)>,
    at: usize,
    /// До этого места в строке были только пробелы.
    fresh_line: bool,
}

impl<'a> Out<'a> {
    fn new(code: &'a str) -> Self {
        Self { code, spans: Vec::new(), at: 0, fresh_line: true }
    }

    fn push(&mut self, len: usize, tok: Tok) {
        if len == 0 {
            return;
        }
        let end = self.at + len;
        let piece = &self.code[self.at..end];
        self.fresh_line = match piece.rfind('\n') {
            Some(i) => piece[i..].trim().is_empty(),
            None => self.fresh_line && piece.trim().is_empty(),
        };
        match self.spans.last_mut() {
            Some((r, t)) if *t == tok => r.end = end,
            _ => self.spans.push((self.at..end, tok)),
        }
        self.at = end;
    }
}

fn scan(l: &Lang, code: &str) -> Vec<(Range<usize>, Tok)> {
    let mut out = Out::new(code);
    let json = std::ptr::eq(l, &JSON) || l.label == "JSON";
    let (python, powershell, sqf) = (l.label == "Python", l.label == "PowerShell", l.label == "SQF");
    while out.at < code.len() {
        let rest = &code[out.at..];
        let Some(c) = rest.chars().next() else { break };
        if let Some((open, close)) = l.block.filter(|(open, _)| rest.starts_with(open)) {
            let len = rest[open.len()..].find(close).map_or(rest.len(), |e| open.len() + e + close.len());
            out.push(len, Tok::Comment);
        } else if l.line.iter().any(|p| rest.starts_with(p)) {
            out.push(line_len(rest), Tok::Comment);
        } else if c == '#' && out.fresh_line && !powershell {
            // препроцессор C и SQF, атрибуты Rust
            out.push(line_len(rest), Tok::Mark);
        } else if l.quotes.contains(c) {
            let len = string_len(rest, c, python, powershell || sqf, c == '`');
            let key = json && rest[len..].trim_start().starts_with(':');
            out.push(len, if key { Tok::Mark } else { Tok::Text });
        } else if c.is_ascii_digit() {
            let len = rest
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '_'))
                .unwrap_or(rest.len());
            // «0..10» — диапазон, а не число с двумя точками
            let len = rest[..len].find("..").unwrap_or(len);
            out.push(len, Tok::Number);
        } else if c == '$' || c == '@' {
            let len = 1 + word_len(&rest[1..]);
            out.push(len, if len > 1 { Tok::Mark } else { Tok::Plain });
        } else if c.is_alphabetic() || c == '_' {
            let mut len = word_len(rest);
            if powershell {
                // Get-ChildItem — одно слово
                while rest[len..].starts_with('-') && rest[len + 1..].starts_with(|ch: char| ch.is_alphabetic()) {
                    len += 1 + word_len(&rest[len + 1..]);
                }
            }
            let word = &rest[..len];
            let after = &rest[len..];
            let has = |list: &[&str]| {
                if l.any_case {
                    list.iter().any(|k| k.eq_ignore_ascii_case(word))
                } else {
                    list.contains(&word)
                }
            };
            let tok = if has(l.keywords) {
                Tok::Keyword
            } else if has(l.types) {
                Tok::Type
            } else if (sqf && word.starts_with('_')) || (l.label == "Rust" && after.starts_with('!') && !after.starts_with("!=")) {
                Tok::Mark
            } else if after.starts_with('(') || (powershell && word.contains('-')) || (sqf && word.to_ascii_lowercase().contains("_fnc_")) {
                Tok::Call
            } else if !sqf && !json && c.is_uppercase() && word.chars().any(char::is_lowercase) {
                Tok::Type
            } else {
                Tok::Plain
            };
            out.push(len, tok);
        } else {
            out.push(c.len_utf8(), Tok::Plain);
        }
    }
    out.spans
}

fn line_len(rest: &str) -> usize {
    rest.find('\n').unwrap_or(rest.len())
}

fn word_len(rest: &str) -> usize {
    rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len())
}

/// Длина строкового литерала вместе с кавычками. Незакрытый кончается концом строки.
fn string_len(rest: &str, quote: char, triple: bool, doubled: bool, multiline: bool) -> usize {
    let three = [quote; 3].iter().collect::<String>();
    if triple && rest.starts_with(&three) {
        return rest[3..].find(&three).map_or(rest.len(), |e| e + 6);
    }
    let mut it = rest.char_indices().skip(1).peekable();
    while let Some((i, c)) = it.next() {
        if c == '\n' && !multiline {
            return i;
        }
        if c == '\\' && !doubled {
            it.next();
        } else if c == quote {
            // в SQF и PowerShell кавычка внутри строки пишется дважды
            if doubled && it.peek().is_some_and(|(_, n)| *n == quote) {
                it.next();
            } else {
                return i + c.len_utf8();
            }
        }
    }
    rest.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(lang: &str, code: &str, word: &str) -> Tok {
        let at = code.find(word).unwrap();
        highlight(lang, code).into_iter().find(|(r, _)| r.contains(&at)).unwrap().1
    }

    #[test]
    fn spans_cover_any_text_without_gaps() {
        let nasty = "a\"не закрыта\n/* и \u{1F600} это # $ @ \\ 0..5 'c' \"\"\" x!=1 `t\n``` _я #";
        for l in LANGS.iter().map(|l| l.names[0]).chain(["diff", "нет такого", ""]) {
            for cut in (0..=nasty.len()).filter(|&i| nasty.is_char_boundary(i)) {
                let mut at = 0;
                for (r, _) in highlight(l, &nasty[..cut]) {
                    assert_eq!(r.start, at, "{l}");
                    assert!(r.end > r.start && nasty.is_char_boundary(r.end));
                    at = r.end;
                }
                assert_eq!(at, cut, "{l}");
            }
        }
    }

    #[test]
    fn languages_from_the_task_are_coloured() {
        let rust = "#[test]\nfn run(x: u32) -> Vec<u8> { println!(\"a // b\"); 0..10 } // конец";
        assert_eq!(tok("rust", rust, "fn"), Tok::Keyword);
        assert_eq!(tok("rs", rust, "u32"), Tok::Type);
        assert_eq!(tok("rust", rust, "a // b"), Tok::Text);
        assert_eq!(tok("rust", rust, "// конец"), Tok::Comment);
        assert_eq!(tok("rust", rust, "println"), Tok::Mark);

        let sqf = "private _unit = player; if (alive _unit) THEN { [_unit, \"say \"\"hi\"\"\"] call BIS_fnc_test; };";
        assert_eq!(tok("sqf", sqf, "_unit"), Tok::Mark);
        assert_eq!(tok("sqf", sqf, "THEN"), Tok::Keyword);
        assert_eq!(tok("sqf", sqf, "hi"), Tok::Text);
        assert_eq!(tok("sqf", sqf, "BIS_fnc_test"), Tok::Call);

        let json = "{\"port\": 8080, \"name\": \"demo\", \"on\": true}";
        assert_eq!(tok("json", json, "port"), Tok::Mark);
        assert_eq!(tok("json", json, "demo"), Tok::Text);
        assert_eq!(tok("json", json, "true"), Tok::Keyword);

        let ps = "Get-ChildItem $env:TEMP | ForEach-Object { $_.Name } <# x #>";
        assert_eq!(tok("powershell", ps, "Get-ChildItem"), Tok::Call);
        assert_eq!(tok("ps1", ps, "$env"), Tok::Mark);
        assert_eq!(tok("ps1", ps, "<# x"), Tok::Comment);

        assert_eq!(tok("python", "s = '''a\nb''' # c", "b"), Tok::Text);
        assert_eq!(tok("ts", "const x: string = `a\n${b}`;", "a\n"), Tok::Text);
        assert_eq!(tok("cpp", "#include <x>\nint main() {}", "main"), Tok::Call);
        assert_eq!(tok("diff", "+a\n-b\n c", "-b"), Tok::Removed);
    }

    #[test]
    fn one_very_long_line_does_not_hang() {
        let started = std::time::Instant::now();
        for piece in ["a # ", "\"x\" ", "(", "'", "_a"] {
            let line = piece.repeat(LIMIT / piece.len());
            assert!(!highlight("cpp", &line).is_empty());
        }
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }

    #[test]
    fn labels_are_readable() {
        assert_eq!(label("rs"), "Rust");
        assert_eq!(label("ts"), "TypeScript");
        assert_eq!(label("brainfuck x=1"), "brainfuck");
        assert_eq!(label(""), "");
    }
}
