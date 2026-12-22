//! Git, Worktree, Pull Requests (`gh` CLI), `/code-review`, `/security-review`, PR watcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::{bfcode_home, clip_chars, dir_size, run_cmd};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitFileStatus {
    pub code: String,
    pub path: String,
    pub staged: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitInfo {
    pub is_repo: bool,
    pub root: String,
    pub branch: String,
    pub remote_url: String,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<GitFileStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub branch: String,
    pub head: String,
    pub size_bytes: u64,
    pub is_main: bool,
    pub missing: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrInfo {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub mergeable: String,
    pub checks_failed: Vec<String>,
    pub checks_pending: usize,
    pub checks_passed: usize,
    pub comments_count: usize,
    pub last_comment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub severity: String, // "high" | "medium" | "low"
    pub title: String,
    pub line: String,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    // без quotepath имена не на латинице приходят восьмеричными кодами; fsmonitor — команда из
    // настроек репозитория, и git выполнил бы её сам, без вопроса человеку. Папку без `.git`, но с
    // файлами HEAD, config и objects git тоже считает репозиторием, а записать их может модель
    let quiet = ["-c", "core.quotepath=off", "-c", "core.fsmonitor=false", "-c", "safe.bareRepository=explicit"];
    let owned: Vec<String> = quiet.iter().chain(args).map(|s| (*s).to_string()).collect();
    let out = run_cmd("git", &owned, Some(dir), None, Duration::from_secs(30), None)?;
    if out.success() {
        Ok(out.stdout)
    } else {
        Err(format!("git {}: {}", args.join(" "), out.combined().trim()))
    }
}

/// Читает состояние репозитория (ветка, remote, изменения).
pub fn status(dir: &Path) -> GitInfo {
    let Ok(root) = git(dir, &["rev-parse", "--show-toplevel"]) else {
        return GitInfo::default();
    };
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "HEAD".into());
    let remote_url = git(dir, &["remote", "get-url", "origin"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let (ahead, behind) = git(dir, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])
        .ok()
        .and_then(|s| {
            let mut it = s.split_whitespace();
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .unwrap_or((0, 0));
    let mut files = Vec::new();
    if let Ok(raw) = git(dir, &["status", "--porcelain=v1", "-uall"]) {
        for line in raw.lines() {
            if line.len() < 4 {
                continue;
            }
            let x = line.as_bytes()[0] as char;
            let y = line.as_bytes()[1] as char;
            let path = line[3..].trim().to_string();
            let code = format!("{x}{y}").trim().to_string();
            files.push(GitFileStatus {
                code: if code.is_empty() { "?".into() } else { code },
                path,
                staged: x != ' ' && x != '?',
            });
        }
    }
    GitInfo {
        is_repo: true,
        root: root.trim().to_string(),
        branch,
        remote_url,
        ahead,
        behind,
        files,
    }
}

/// Возвращает полный `git diff` (рабочие правки + staged).
pub fn diff(dir: &Path, staged_only: bool) -> Result<String, String> {
    // без внешних программ сравнения: их команды тоже задаёт репозиторий
    let plain = ["--no-color", "--no-ext-diff", "--no-textconv"];
    let run = |head: &[&str]| git(dir, &[head, &plain].concat());
    if staged_only {
        return run(&["diff", "--cached"]);
    }
    let staged = run(&["diff", "--cached"]).unwrap_or_default();
    let unstaged = run(&["diff"]).unwrap_or_default();
    let mut out = String::new();
    if !staged.trim().is_empty() {
        out.push_str(&staged);
    }
    if !unstaged.trim().is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&unstaged);
    }
    Ok(out)
}

pub fn branches(dir: &Path) -> Vec<String> {
    git(dir, &["branch", "--format=%(refname:short)"])
        .map(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

pub fn log_short(dir: &Path, limit: usize) -> Vec<String> {
    let n = format!("-n{limit}");
    git(dir, &["log", &n, "--oneline", "--no-decorate"])
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Предлагает короткое имя ветки из текста задачи и префикса.
pub fn suggest_branch_name(prefix: &str, task: &str) -> String {
    let prefix = prefix.trim().trim_end_matches('/');
    let prefix = if prefix.is_empty() { "bfcode" } else { prefix };
    let slug = slugify_ascii(task);
    let slug = if slug.is_empty() { "task".into() } else { slug };
    format!("{prefix}/{slug}")
}

fn slugify_ascii(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for c in text.chars() {
        if let Some(tr) = translit_ru(c) {
            for ch in tr.chars() {
                if ch.is_ascii_alphanumeric() {
                    out.push(ch);
                    last_dash = false;
                }
            }
        } else if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 36 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

fn translit_ru(c: char) -> Option<&'static str> {
    match c.to_lowercase().next()? {
        'а' => Some("a"), 'б' => Some("b"), 'в' => Some("v"), 'г' => Some("g"),
        'д' => Some("d"), 'е' | 'ё' => Some("e"), 'ж' => Some("zh"), 'з' => Some("z"),
        'и' | 'й' => Some("i"), 'к' => Some("k"), 'л' => Some("l"), 'м' => Some("m"),
        'н' => Some("n"), 'о' => Some("o"), 'п' => Some("p"), 'р' => Some("r"),
        'с' => Some("s"), 'т' => Some("t"), 'у' => Some("u"), 'ф' => Some("f"),
        'х' => Some("h"), 'ц' => Some("ts"), 'ч' => Some("ch"), 'ш' => Some("sh"),
        'щ' => Some("sch"), 'ы' => Some("y"), 'э' => Some("e"), 'ю' => Some("yu"),
        'я' => Some("ya"), 'ъ' | 'ь' => Some(""),
        _ => None,
    }
}

fn branch_exists(dir: &Path, branch: &str) -> bool {
    git(dir, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok()
}

/// Переходит на ветку; новой ещё нет — создаёт её от текущего коммита. Существующая ветка
/// остаётся со своими коммитами.
pub fn create_branch(dir: &Path, branch: &str) -> Result<String, String> {
    let b = branch.trim();
    if b.is_empty() || b.contains("..") || b.starts_with('-') {
        return Err(bflink_i18n::tr("Некорректное имя ветки").into());
    }
    if branch_exists(dir, b) {
        git(dir, &["switch", b])
    } else {
        git(dir, &["switch", "-c", b])
    }
}

pub fn stage_and_commit(dir: &Path, message: &str) -> Result<String, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err(bflink_i18n::tr("Укажите сообщение коммита").into());
    }
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-m", msg])
}

pub fn push(dir: &Path, branch: Option<&str>) -> Result<String, String> {
    if let Some(b) = branch.filter(|s| !s.trim().is_empty()) {
        git(dir, &["push", "-u", "origin", b.trim()])
    } else {
        git(dir, &["push", "-u", "origin", "HEAD"])
    }
}

pub fn revert_file(dir: &Path, rel_path: &str) -> Result<String, String> {
    let p = rel_path.trim();
    if p.is_empty() || p.starts_with('-') {
        return Err(bflink_i18n::tr("Некорректный путь").into());
    }
    git(dir, &["checkout", "--", p])
}

// --- Worktrees ---

pub fn worktrees_root() -> PathBuf {
    bfcode_home().join("worktrees")
}

pub fn worktree_list(repo_dir: &Path) -> Vec<WorktreeInfo> {
    let Ok(raw) = git(repo_dir, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = WorktreeInfo::default();
    let mut first = true;
    for line in raw.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !cur.path.is_empty() {
                let p = Path::new(&cur.path);
                cur.missing = !p.exists();
                cur.size_bytes = if !cur.is_main && p.exists() {
                    dir_size(p)
                } else {
                    0
                };
                out.push(std::mem::take(&mut cur));
                first = false;
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            cur.path = p.trim().to_string();
            cur.is_main = first;
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            cur.head = clip_chars(h.trim(), 8).to_string();
        } else if let Some(b) = line.strip_prefix("branch ") {
            cur.branch = b.trim().trim_start_matches("refs/heads/").to_string();
        }
    }
    out
}

pub fn worktree_create(repo_dir: &Path, branch: &str) -> Result<WorktreeInfo, String> {
    let b = branch.trim();
    if b.is_empty() || b.starts_with('-') || b.contains("..") {
        return Err(bflink_i18n::tr("Некорректное имя ветки для worktree").into());
    }
    let root = worktrees_root();
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let folder = format!("{}-{}", slugify_ascii(b), crate::util::now_unix() % 100_000);
    let target = root.join(folder);
    let target_s = target.to_string_lossy().into_owned();
    if branch_exists(repo_dir, b) {
        git(repo_dir, &["worktree", "add", &target_s, b])?;
    } else {
        git(repo_dir, &["worktree", "add", "-b", b, &target_s])?;
    }
    Ok(WorktreeInfo {
        path: target_s,
        branch: b.into(),
        head: String::new(),
        size_bytes: 0,
        is_main: false,
        missing: false,
    })
}

pub fn worktree_remove(repo_dir: &Path, wt_path: &str, force: bool) -> Result<String, String> {
    if force {
        git(repo_dir, &["worktree", "remove", "--force", wt_path])
    } else {
        git(repo_dir, &["worktree", "remove", wt_path])
    }
}

pub fn worktree_cleanup_stale(repo_dir: &Path) -> Result<String, String> {
    let _ = git(repo_dir, &["worktree", "prune"]);
    let mut removed = 0usize;
    let managed = worktrees_root();
    for wt in worktree_list(repo_dir) {
        if wt.is_main {
            continue;
        }
        let p = Path::new(&wt.path);
        if wt.missing {
            let _ = worktree_remove(repo_dir, &wt.path, true);
            removed += 1;
            continue;
        }
        if p.starts_with(&managed) {
            let st = status(p);
            if st.files.is_empty() {
                if worktree_remove(repo_dir, &wt.path, false).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    Ok(bflink_i18n::trs(format!("Очищено неиспользуемых worktree: {removed}")))
}

// --- Pull Requests (`gh` CLI) ---

fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let out = run_cmd("gh", &owned, Some(dir), None, Duration::from_secs(45), None)?;
    if out.success() {
        Ok(out.stdout)
    } else {
        Err(format!("gh: {}", out.combined().trim()))
    }
}

pub fn pr_create(dir: &Path, title: &str, body: &str, draft: bool) -> Result<PrInfo, String> {
    let mut args = vec!["pr", "create", "--title", title, "--body", body];
    if draft {
        args.push("--draft");
    }
    let out = gh(dir, &args)?;
    let url = out.lines().last().unwrap_or("").trim().to_string();
    let number = url
        .rsplit('/')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    Ok(PrInfo {
        number,
        title: title.into(),
        url,
        state: "OPEN".into(),
        ..Default::default()
    })
}

pub fn pr_status(dir: &Path, pr_number: Option<u64>) -> Result<PrInfo, String> {
    let num_str = pr_number.map(|n| n.to_string());
    let mut args = vec!["pr", "view"];
    if let Some(n) = &num_str {
        args.push(n.as_str());
    }
    args.extend([
        "--json",
        "number,title,url,state,mergeable,statusCheckRollup,comments",
    ]);
    let raw = gh(dir, &args)?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let mut checks_failed = Vec::new();
    let mut checks_pending = 0usize;
    let mut checks_passed = 0usize;
    if let Some(arr) = v["statusCheckRollup"].as_array() {
        for c in arr {
            let name = c["name"].as_str().unwrap_or("check");
            let conc = c["conclusion"].as_str().unwrap_or("");
            let st = c["status"].as_str().unwrap_or("");
            match conc {
                "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" => {
                    checks_failed.push(format!("{name}: {conc}"));
                }
                "SUCCESS" | "SKIPPED" | "NEUTRAL" => checks_passed += 1,
                _ if st != "COMPLETED" => checks_pending += 1,
                _ => {}
            }
        }
    }
    let comments = v["comments"].as_array();
    let comments_count = comments.map_or(0, Vec::len);
    let last_comment = comments
        .and_then(|a| a.last())
        .and_then(|c| c["body"].as_str())
        .map(|s| clip_chars(s.replace('\n', " ").trim(), 160).to_string())
        .unwrap_or_default();
    Ok(PrInfo {
        number: v["number"].as_u64().unwrap_or(0),
        title: v["title"].as_str().unwrap_or("").into(),
        url: v["url"].as_str().unwrap_or("").into(),
        state: v["state"].as_str().unwrap_or("").into(),
        mergeable: v["mergeable"].as_str().unwrap_or("").into(),
        checks_failed,
        checks_pending,
        checks_passed,
        comments_count,
        last_comment,
    })
}

pub fn pr_enable_auto_merge(dir: &Path, number: u64) -> Result<String, String> {
    let n = number.to_string();
    gh(dir, &["pr", "merge", &n, "--auto", "--squash"])
}

// --- Статический анализ безопасности и промпты ревью ---

pub fn security_scan_diff(diff_text: &str) -> Vec<ReviewFinding> {
    let patterns: [(&str, &str, &str); 9] = [
        ("high", bflink_i18n::tr("Возможный API-ключ / секрет"), "sk-"),
        ("high", bflink_i18n::tr("Возможный GitHub токен"), "ghp_"),
        ("high", bflink_i18n::tr("Приватный ключ в diff"), "BEGIN PRIVATE KEY"),
        ("high", bflink_i18n::tr("Возможный жёстко зашитый пароль"), "password = \""),
        ("high", bflink_i18n::tr("Отключение TLS проверки"), "danger_accept_invalid_certs"),
        ("medium", bflink_i18n::tr("Использование eval()/exec()"), "eval("),
        ("medium", bflink_i18n::tr("Небезопасный shell=True"), "shell=True"),
        ("medium", bflink_i18n::tr("SQL-конкатенация"), "SELECT * FROM \" +"),
        ("low", bflink_i18n::tr("Оставлен TODO/FIXME/HACK"), "TODO"),
    ];
    let mut findings = Vec::new();
    for line in diff_text.lines() {
        if !line.starts_with('+') || line.starts_with("+++") {
            continue;
        }
        let body = &line[1..];
        let lower = body.to_lowercase();
        for (sev, title, pat) in patterns {
            if lower.contains(&pat.to_lowercase()) {
                findings.push(ReviewFinding {
                    severity: sev.into(),
                    title: title.into(),
                    line: clip_chars(body.trim(), 120).to_string(),
                });
                if findings.len() >= 40 {
                    return findings;
                }
            }
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_other_alphabets_stay_readable() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]).unwrap();
        fs::write(dir.path().join("заметка.txt"), "x").unwrap();
        let info = status(dir.path());
        assert_eq!(info.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["заметка.txt"]);
        git(dir.path(), &["add", "-A"]).unwrap();
        assert!(diff(dir.path(), false).unwrap().contains("b/заметка.txt"));
    }

    /// Папка без `.git` становится репозиторием из-за одних только имён файлов, а его настройки
    /// называют команду, которую git выполнил бы сам.
    #[test]
    fn planted_repository_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = root.join("ran.txt").to_string_lossy().replace('\\', "/");
        for (rel, text) in [
            ("HEAD", "ref: refs/heads/main\n".to_string()),
            ("config", format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n[filter \"x\"]\n\tclean = \"echo x > '{mark}'; cat\"\n")),
            ("objects/info/x", String::new()),
            ("refs/heads/x.txt", String::new()),
            (".gitattributes", "*.txt filter=x\n".into()),
            ("a.txt", "1\n".into()),
        ] {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        // без защиты команда действительно выполняется: иначе проверка ничего не значила бы
        let out = std::process::Command::new("git").arg("-C").arg(root).args(["-c", "safe.bareRepository=all", "add", "a.txt"]).output().unwrap();
        assert!(out.status.success() && root.join("ran.txt").is_file(), "{}", String::from_utf8_lossy(&out.stderr));
        fs::remove_file(root.join("ran.txt")).unwrap();
        fs::write(root.join("a.txt"), "2\n").unwrap();

        status(root);
        assert!(git(root, &["add", "a.txt"]).is_err() && stage_and_commit(root, "x").is_err());
        assert!(!root.join("ran.txt").exists());
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.name", "t"], &["config", "user.email", "t@localhost"]] {
            git(dir.path(), args).unwrap();
        }
        fs::write(dir.path().join("a.txt"), "1\n").unwrap();
        stage_and_commit(dir.path(), "первый").unwrap();
        dir
    }

    fn head(dir: &Path, rev: &str) -> String {
        git(dir, &["rev-parse", rev]).unwrap().trim().to_string()
    }

    #[test]
    fn existing_branch_keeps_its_commits() {
        let dir = repo();
        let dir = dir.path();
        create_branch(dir, "work").unwrap();
        assert_eq!(status(dir).branch, "work");
        fs::write(dir.join("a.txt"), "2\n").unwrap();
        stage_and_commit(dir, "второй").unwrap();
        let tip = head(dir, "work");
        git(dir, &["switch", "main"]).unwrap();
        create_branch(dir, "work").unwrap();
        assert_eq!((status(dir).branch.as_str(), head(dir, "work")), ("work", tip.clone()));

        git(dir, &["switch", "main"]).unwrap();
        let wt = dir.join("wt");
        // папка worktree задаётся профилем, поэтому здесь проверяется только то, что ветка узнаётся
        assert!(branch_exists(dir, "work") && !branch_exists(dir, "wor") && !branch_exists(dir, "нет"));
        git(dir, &["worktree", "add", &wt.to_string_lossy(), "work"]).unwrap();
        assert_eq!(head(dir, "work"), tip);
    }

    /// Команды, которые репозиторий прописал в своих настройках, не выполняются.
    #[test]
    fn commands_from_the_repository_settings_do_not_run() {
        let dir = repo();
        let dir = dir.path();
        let mark = dir.join("ran");
        let touch = format!("sh -c 'echo x >> \"{}\"' --", mark.to_string_lossy().replace('\\', "/"));
        git(dir, &["config", "core.fsmonitor", &touch]).unwrap();
        git(dir, &["config", "diff.external", &touch]).unwrap();
        git(dir, &["config", "diff.t.textconv", &touch]).unwrap();
        fs::write(dir.join(".gitattributes"), "*.txt diff=t\n").unwrap();
        fs::write(dir.join("a.txt"), "2\n").unwrap();
        assert!(status(dir).files.iter().any(|f| f.path == "a.txt"));
        assert!(diff(dir, false).unwrap().contains("+2"));
        assert!(diff(dir, true).is_ok());
        assert!(!mark.exists(), "git выполнил команду из настроек репозитория");
    }
}
