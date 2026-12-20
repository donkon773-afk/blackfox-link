//! Единый diff для просмотра правки перед записью.
//!
//! BFCode меняет ровно одно вхождение текста или создаёт файл, поэтому изменение всегда
//! одним куском: общий префикс и суффикс строк отбрасываются, остаток — удалённые и
//! добавленные строки. Это точно и линейно по времени даже для файла в 512 КиБ.

const CONTEXT: usize = 3;

/// Формат как у `difflib.unified_diff` и `git diff`: `--- a/…`, `+++ b/…`, один `@@`.
/// Пустая строка, если текст не изменился.
pub fn unified(name: &str, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    if a == b {
        return String::new();
    }
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let start = pre.saturating_sub(CONTEXT);
    let after = suf.min(CONTEXT);
    let (a_mid, b_mid) = (a.len() - suf, b.len() - suf);
    let mut out = format!(
        "--- a/{name}\n+++ b/{name}\n@@ -{} +{} @@\n",
        range(start, a_mid + after),
        range(start, b_mid + after)
    );
    let mut push = |mark: char, line: &str| {
        out.push(mark);
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    };
    a[start..pre].iter().for_each(|l| push(' ', l));
    a[pre..a_mid].iter().for_each(|l| push('-', l));
    b[pre..b_mid].iter().for_each(|l| push('+', l));
    a[a_mid..a_mid + after].iter().for_each(|l| push(' ', l));
    out
}

/// Диапазон строк в заголовке куска (правила `difflib._format_range_unified`).
fn range(start: usize, stop: usize) -> String {
    match stop - start {
        1 => (start + 1).to_string(),
        0 => format!("{start},0"),
        n => format!("{},{n}", start + 1),
    }
}

/// Статистика добавленных и удалённых строк в unified diff.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffStats {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

pub fn stats(diff: &str) -> DiffStats {
    let mut s = DiffStats::default();
    for line in diff.lines() {
        if line.starts_with("+++ ") {
            s.files += 1;
        } else if line.starts_with('+') {
            s.added += 1;
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            s.removed += 1;
        }
    }
    s
}

/// Разбивает многофайловый unified diff на пары `(имя_файла, diff)`.
pub fn split_files(diff: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut current_name = String::new();
    let mut current_buf = String::new();
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            if !current_buf.is_empty() {
                out.push((current_name.clone(), std::mem::take(&mut current_buf)));
            }
            current_name = line
                .split_whitespace()
                .last()
                .unwrap_or("diff")
                .trim_start_matches("b/")
                .to_string();
        } else if line.starts_with("+++ b/") && current_name.is_empty() {
            current_name = line.trim_start_matches("+++ b/").trim().to_string();
        }
        current_buf.push_str(line);
    }
    if !current_buf.is_empty() {
        out.push((
            if current_name.is_empty() {
                bflink_i18n::tr("изменения").into()
            } else {
                current_name
            },
            current_buf,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::unified;

    #[test]
    fn one_line_changed_with_context() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let new = "a\nb\nc\nd\nE\nf\ng\nh\n";
        assert_eq!(
            unified("x.txt", old, new),
            "--- a/x.txt\n+++ b/x.txt\n@@ -2,7 +2,7 @@\n b\n c\n d\n-e\n+E\n f\n g\n h\n"
        );
    }

    #[test]
    fn new_file_and_missing_newline() {
        assert_eq!(
            unified("n.py", "", "print(1)"),
            "--- a/n.py\n+++ b/n.py\n@@ -0,0 +1 @@\n+print(1)\n\\ No newline at end of file\n"
        );
        assert_eq!(unified("same", "x\n", "x\n"), "");
    }

    #[test]
    fn repeated_lines_do_not_overlap() {
        // префикс и суффикс не должны «съесть» одни и те же строки
        let d = unified("r", "x\nx\n", "x\nx\nx\n");
        let added = d.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++"));
        assert_eq!(added.count(), 1, "{d}");
        assert!(d.ends_with(" x\n x\n+x\n"), "{d}");
    }
}
