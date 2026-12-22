//! Копии файлов перед правками агента и возврат к ним.
//!
//! Перед первой за ход правкой файла его прежние байты сохраняются в профиле:
//! `checkpoints/<сессия>/<ход>.json` — список файлов, `checkpoints/<сессия>/blobs/<sha256>` —
//! содержимое. Копируются только правки действиями агента: то, что изменили команды `shell`,
//! тесты и инструменты плагинов, сюда не попадает.
//!
//! Для интерфейса:
//! - [`list`] — ходы сессии с правками, новые первыми;
//! - [`restore_turn`] — вернуть файлы к состоянию **до** хода (отменяются и все следующие);
//! - [`restore_file`] — то же для одного файла;
//! - [`RestoreError::Changed`] — файлы менял кто-то ещё: спросить пользователя и повторить
//!   с `force = true`;
//! - [`command`] — готовая команда `!rewind` с текстовым ответом.
//!
//! Возврат сам сохраняет текущие файлы как ход с `undo = true`, поэтому его можно отменить.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::util::{atomic_write, bfcode_home, clip_chars, format_ts, now_millis, now_unix, sha256_hex};
use crate::Project;

/// Файл больше этого не копируется: правка идёт, но вернуть её нельзя.
const MAX_FILE: u64 = 32 * 1024 * 1024;
/// Сколько места занимают копии всех сессий вместе; лишние старые ходы удаляются.
const MAX_TOTAL: u64 = 512 * 1024 * 1024;
const MAX_AGE_SECS: u64 = 30 * 24 * 3600;
/// Очистка не должна удалить копию, на которую ещё не записана ссылка, и читать список,
/// который в это время заменяют.
static WRITING: Mutex<()> = Mutex::new(());

/// Файл, изменённый за ход.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFile {
    /// Путь от папки проекта, через `/`.
    pub path: String,
    /// Sha256 содержимого до хода; `None` — файла не было.
    pub before: Option<String>,
    /// Sha256 после последней правки хода; `None` — файл удалён.
    pub after: Option<String>,
    /// Прежнее содержимое сохранено. Без копии (файл слишком велик) вернуть его нельзя.
    #[serde(default)]
    pub saved: bool,
}

/// Ход, в котором агент менял файлы.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Checkpoint {
    pub turn: String,
    pub created_at: u64,
    /// Начало сообщения пользователя.
    pub title: String,
    pub root: String,
    pub files: Vec<SavedFile>,
    /// Ход уже отменён возвратом.
    #[serde(default)]
    pub reverted: bool,
    /// Это не ход агента, а копия файлов перед возвратом.
    #[serde(default)]
    pub undo: bool,
    /// Ходы, отменённые этим возвратом: после его отмены они снова в силе.
    #[serde(default)]
    pub undone: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreError {
    /// После правок агента эти файлы изменил кто-то другой, или у файла нет копии из-за
    /// размера. С `force` изменённые возвращаются, а файлы без копии пропускаются.
    Changed(Vec<String>),
    Failed(String),
}

impl From<String> for RestoreError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

fn home() -> PathBuf {
    bfcode_home().join("checkpoints")
}

fn session_dir(session_id: &str) -> PathBuf {
    // номер сессии становится именем папки: посторонние символы в нём не нужны
    let plain = !session_id.is_empty() && session_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    home().join(if plain { session_id.to_string() } else { sha256_hex(session_id.as_bytes())[..24].to_string() })
}

fn blob(session_id: &str, sha: &str) -> PathBuf {
    session_dir(session_id).join("blobs").join(sha)
}

/// Sha256 файла; `None` — файла нет.
fn state_of(path: &Path) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(data) => Ok(Some(sha256_hex(&data))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write_index(session_id: &str, cp: &Checkpoint) -> Result<(), String> {
    let data = serde_json::to_vec(cp).map_err(|e| e.to_string())?;
    let path = session_dir(session_id).join(format!("{}.json", cp.turn));
    // заменить файл, который в этот миг читает другой экземпляр программы, Windows не даёт
    let mut tries = 0;
    loop {
        match atomic_write(&path, &data) {
            Err(e) if tries < 5 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            res => return res.map_err(|e| e.to_string()),
        }
    }
}

/// Записывает копии файлов одного хода. Файлы на диске появляются с первой правкой.
pub struct Recorder {
    session_id: String,
    cp: Checkpoint,
}

impl Recorder {
    pub fn new(session_id: &str, root: &Path, title: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        Self {
            session_id: session_id.to_string(),
            cp: Checkpoint {
                // время в начале имени даёт порядок ходов
                turn: format!("{:015}-{:04}", now_millis(), SEQ.fetch_add(1, Ordering::Relaxed) % 10_000),
                created_at: now_unix(),
                title: clip_chars(title.trim(), 120).to_string(),
                root: root.to_string_lossy().into_owned(),
                ..Default::default()
            },
        }
    }

    /// Сохраняет файлы перед правкой: путь от папки проекта и полный путь. Повторные правки
    /// за ход копию не меняют.
    pub fn before(&mut self, files: &[(String, PathBuf)]) -> Result<(), String> {
        if self.cp.files.is_empty() {
            cleanup();
        }
        let _guard = WRITING.lock();
        let known = self.cp.files.len();
        for (rel, path) in files {
            let rel = rel_key(rel);
            if self.cp.files.iter().any(|f| f.path == rel) {
                continue;
            }
            let mut file = SavedFile { path: rel, saved: true, ..Default::default() };
            match fs::metadata(path) {
                Err(_) => {}
                Ok(m) if !m.is_file() => continue,
                Ok(m) if m.len() > MAX_FILE => file.saved = false,
                Ok(_) => {
                    let data = fs::read(path).map_err(|e| e.to_string())?;
                    let sha = sha256_hex(&data);
                    let to = blob(&self.session_id, &sha);
                    if !to.is_file() {
                        atomic_write(&to, &data).map_err(|e| e.to_string())?;
                    }
                    file.before = Some(sha);
                }
            }
            // до правки файл в прежнем состоянии: если ход оборвётся, возврат это поймёт
            file.after = file.before.clone();
            self.cp.files.push(file);
        }
        if self.cp.files.len() > known {
            write_index(&self.session_id, &self.cp)?;
        }
        Ok(())
    }

    /// Запоминает, какими файлы стали после правки: по этому видно чужие изменения.
    pub fn after(&mut self, files: &[(String, PathBuf)]) {
        let _guard = WRITING.lock();
        let mut any = false;
        for (rel, path) in files {
            let rel = rel_key(rel);
            if let Some(f) = self.cp.files.iter_mut().find(|f| f.path == rel) {
                any = true;
                if let Ok(now) = state_of(path) {
                    f.after = now;
                }
            }
        }
        if any {
            let _ = write_index(&self.session_id, &self.cp);
        }
    }
}

pub fn rel_key(rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    rel.split('/').filter(|p| !p.is_empty() && *p != ".").collect::<Vec<_>>().join("/")
}

/// Ходы сессии, в которых файлы действительно менялись, новые первыми.
pub fn list(session_id: &str) -> Vec<Checkpoint> {
    let _guard = WRITING.lock();
    let mut out: Vec<Checkpoint> = fs::read_dir(session_dir(session_id))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect();
    for cp in &mut out {
        cp.files.retain(|f| f.before != f.after || !f.saved);
    }
    out.retain(|cp| !cp.files.is_empty());
    out.sort_by(|a, b| b.turn.cmp(&a.turn));
    out
}

/// Возвращает все файлы хода `turn` и следующих за ним к состоянию до этого хода.
/// Ответ — пути возвращённых файлов.
pub fn restore_turn(session_id: &str, turn: &str, force: bool) -> Result<Vec<String>, RestoreError> {
    restore(session_id, turn, None, force)
}

/// Возвращает один файл к состоянию до хода `turn`.
pub fn restore_file(session_id: &str, turn: &str, path: &str, force: bool) -> Result<Vec<String>, RestoreError> {
    restore(session_id, turn, Some(&rel_key(path)), force)
}

fn restore(session_id: &str, turn: &str, only: Option<&str>, force: bool) -> Result<Vec<String>, RestoreError> {
    let all = list(session_id);
    let Some(target) = all.iter().find(|c| c.turn == turn) else {
        return Err(RestoreError::Failed(bflink_i18n::tr("Такой точки возврата нет").into()));
    };
    let root = target.root.clone();
    // от старых к новым: «до» берётся из первого хода, «после» — из последнего
    let mut chain: BTreeMap<String, SavedFile> = BTreeMap::new();
    // файлы, которые кто-то менял между ходами: возврат стёр бы и эту работу
    let mut foreign: HashSet<String> = HashSet::new();
    let later: Vec<&Checkpoint> = all.iter().rev().filter(|c| c.turn.as_str() >= turn && c.root == root).collect();
    for cp in &later {
        for f in cp.files.iter().filter(|f| only.is_none_or(|o| o == f.path)) {
            let known = chain.entry(f.path.clone()).or_insert_with(|| SavedFile { after: f.before.clone(), ..f.clone() });
            if known.after != f.before {
                foreign.insert(f.path.clone());
            }
            known.after = f.after.clone();
        }
    }
    if chain.is_empty() {
        return Err(RestoreError::Failed(bflink_i18n::tr("Этот файл в выбранном ходе не менялся").into()));
    }
    // пути проверяются заново: на месте файла могла появиться ссылка наружу
    let project = Project::new(&root).map_err(|e| e.to_string())?;
    let (mut changed, mut todo) = (Vec::new(), Vec::new());
    for f in chain.into_values() {
        let Ok(path) = project.path(&f.path).map_err(drop).and_then(|p| if f.saved { Ok(p) } else { Err(()) }) else {
            changed.push(f.path);
            continue;
        };
        let now = state_of(&path)?;
        if now == f.before {
            continue;
        }
        if now != f.after || foreign.contains(&f.path) {
            changed.push(f.path.clone());
        }
        let data = match &f.before {
            // копия читается до первой записи: возврат не должен оборваться на середине
            Some(sha) => Some(fs::read(blob(session_id, sha)).map_err(|e| format!("{}: {e}", f.path))?),
            None => None,
        };
        todo.push(((f.path, path), data));
    }
    if !changed.is_empty() && !force {
        return Err(RestoreError::Changed(changed));
    }
    let mut undo = Recorder::new(session_id, Path::new(&root), "!rewind");
    undo.cp.undo = true;
    if only.is_none() {
        undo.cp.undone = later.iter().filter(|c| !c.undo && !c.reverted).map(|c| c.turn.clone()).collect();
    }
    let targets: Vec<(String, PathBuf)> = todo.iter().map(|(t, _)| t.clone()).collect();
    if !targets.is_empty() {
        undo.before(&targets)?;
    }
    let mut failed = None;
    let mut done = Vec::new();
    for ((rel, path), data) in todo {
        let res = match data {
            Some(d) => atomic_write(&path, &d),
            None => fs::remove_file(&path),
        };
        match res {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                failed = Some(format!("{rel}: {e}"));
                break;
            }
            _ => done.push(rel),
        }
    }
    if !targets.is_empty() {
        undo.after(&targets);
    }
    if let Some(e) = failed {
        return Err(RestoreError::Failed(e));
    }
    if only.is_none() {
        for cp in later {
            let _ = write_index(session_id, &Checkpoint { reverted: true, ..cp.clone() });
        }
        for cp in all.iter().filter(|c| target.undone.contains(&c.turn)) {
            let _ = write_index(session_id, &Checkpoint { reverted: false, ..cp.clone() });
        }
    }
    Ok(done)
}

/// Команда `!rewind [list | номер] [force]`: без аргументов отменяет последний ход с правками.
pub fn command(session_id: &str, args: &str) -> String {
    let words: Vec<String> = args.split_whitespace().map(str::to_lowercase).collect();
    let force = words.iter().any(|w| w == "force");
    let turns = list(session_id);
    let live: Vec<&Checkpoint> = turns.iter().filter(|c| !c.reverted && !c.undo).collect();
    if words.iter().any(|w| w == "list") {
        if live.is_empty() {
            return bflink_i18n::tr("Правок, которые можно вернуть, нет.").into();
        }
        let rows: Vec<String> = live
            .iter()
            .enumerate()
            .take(20)
            .map(|(i, c)| {
                let files: Vec<&str> = c.files.iter().take(6).map(|f| f.path.as_str()).collect();
                format!("{}. {} — {} — {}", i + 1, format_ts(c.created_at), c.title, files.join(", "))
            })
            .collect();
        return format!("{}\n{}", bflink_i18n::tr("Ходы с правками (!rewind <номер> вернёт файлы к состоянию до хода):"), rows.join("\n"));
    }
    let number = words.iter().find_map(|w| w.parse::<usize>().ok()).unwrap_or(1);
    let Some(cp) = number.checked_sub(1).and_then(|i| live.get(i)) else {
        return bflink_i18n::tr("Правок, которые можно вернуть, нет.").into();
    };
    match restore_turn(session_id, &cp.turn, force) {
        Ok(files) if files.is_empty() => {
            // всё уже в прежнем состоянии: следующий !rewind должен взять предыдущий ход
            let _ = write_index(session_id, &Checkpoint { reverted: true, ..(*cp).clone() });
            bflink_i18n::tr("Файлы уже в прежнем состоянии.").into()
        }
        Ok(files) => format!("{} {}", bflink_i18n::tr("Возвращены файлы:"), files.join(", ")),
        Err(RestoreError::Changed(files)) => format!(
            "{} {}\n{}",
            bflink_i18n::tr("Ничего не возвращено: после правок агента эти файлы изменились или слишком велики для копии:"),
            files.join(", "),
            bflink_i18n::tr("Чтобы всё равно вернуть прежнее содержимое: !rewind force")
        ),
        Err(RestoreError::Failed(e)) => format!("{} {e}", bflink_i18n::tr("Не удалось вернуть файлы:")),
    }
}

/// Удаляет копии сессии вместе с ней.
pub fn delete_session(session_id: &str) {
    let _ = fs::remove_dir_all(session_dir(session_id));
}

/// Удаляет ходы старше месяца и самые старые сверх общего предела.
pub fn cleanup() {
    cleanup_in(&home(), MAX_TOTAL, now_unix().saturating_sub(MAX_AGE_SECS));
}

fn cleanup_in(home: &Path, max_total: u64, oldest: u64) {
    let _guard = WRITING.lock();
    let read = |p: &Path| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let mut turns: Vec<(PathBuf, Checkpoint)> = Vec::new();
    let sessions: Vec<PathBuf> = read(home).into_iter().filter(|p| p.is_dir()).collect();
    for path in sessions.iter().flat_map(|s| read(s)).filter(|p| p.is_file()) {
        if let Some(cp) = fs::read(&path).ok().and_then(|d| serde_json::from_slice(&d).ok()) {
            turns.push((path, cp));
        }
    }
    turns.sort_by(|a, b| b.1.turn.cmp(&a.1.turn));
    let mut keep: HashSet<PathBuf> = HashSet::new();
    let (mut total, mut full) = (0, false);
    for (path, cp) in turns {
        let blobs = path.with_file_name("blobs");
        let new: HashSet<PathBuf> = cp.files.iter().filter_map(|f| f.before.as_ref()).map(|s| blobs.join(s)).filter(|p| !keep.contains(p)).collect();
        total += new.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum::<u64>();
        // цепочка возврата рвётся на первом удалённом ходе, поэтому более старые тоже не нужны
        full |= total > max_total || cp.created_at < oldest;
        if full {
            let _ = fs::remove_file(path);
        } else {
            keep.extend(new);
        }
    }
    for session in sessions {
        for b in read(&session.join("blobs")).into_iter().filter(|p| !keep.contains(p)) {
            let _ = fs::remove_file(b);
        }
        // непустые папки система не удалит
        let _ = fs::remove_dir(session.join("blobs"));
        let _ = fs::remove_dir(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Папка профиля общая для процесса: тесты этого файла различаются сессиями.
    fn setup(name: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("bfcode-cp-{}", std::process::id()));
        std::env::set_var("BFLINK_HOME", dir.join("home"));
        let work = dir.join(name);
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        (work, format!("s-{name}"))
    }

    fn edit(rec: &mut Recorder, root: &Path, rel: &str, text: Option<&str>) {
        let f = [(rel.to_string(), root.join(rel))];
        rec.before(&f).unwrap();
        match text {
            Some(t) => fs::write(root.join(rel), t).unwrap(),
            None => fs::remove_file(root.join(rel)).unwrap(),
        }
        rec.after(&f);
    }

    #[test]
    fn turns_are_rewound_one_by_one() {
        let (root, sid) = setup("rewind");
        fs::write(root.join("a.txt"), "1").unwrap();
        fs::write(root.join("gone.txt"), "g").unwrap();
        let mut one = Recorder::new(&sid, &root, "первый");
        edit(&mut one, &root, "a.txt", Some("2"));
        edit(&mut one, &root, "./a.txt", Some("3"));
        edit(&mut one, &root, "new.txt", Some("n"));
        let mut two = Recorder::new(&sid, &root, "второй");
        edit(&mut two, &root, "a.txt", Some("4"));
        edit(&mut two, &root, "gone.txt", None);
        let turns = list(&sid);
        assert_eq!(turns.iter().map(|c| (c.title.as_str(), c.files.len())).collect::<Vec<_>>(), [("второй", 2), ("первый", 2)]);

        assert!(command(&sid, "").contains("a.txt"));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "3");
        assert_eq!(fs::read_to_string(root.join("gone.txt")).unwrap(), "g");
        assert!(command(&sid, "").contains("new.txt"));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "1");
        assert!(!root.join("new.txt").exists());
        assert!(!command(&sid, "").contains("a.txt"), "возвращать больше нечего");
    }

    #[test]
    fn older_turn_undoes_the_later_ones_too() {
        let (root, sid) = setup("chain");
        for (i, text) in ["1", "2"].iter().enumerate() {
            let mut rec = Recorder::new(&sid, &root, &format!("ход {i}"));
            edit(&mut rec, &root, &format!("f{i}.txt"), Some(text));
            edit(&mut rec, &root, "общий.txt", Some(text));
        }
        let first = list(&sid).last().unwrap().turn.clone();
        restore_turn(&sid, &first, false).unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        // сам возврат тоже можно отменить
        let undo = list(&sid).into_iter().find(|c| c.undo).unwrap();
        restore_turn(&sid, &undo.turn, false).unwrap();
        assert_eq!(fs::read_to_string(root.join("общий.txt")).unwrap(), "2");
        // отменённые ходы снова в силе, и их можно вернуть ещё раз
        assert_eq!(list(&sid).iter().filter(|c| !c.undo && !c.reverted).count(), 2);
        restore_turn(&sid, &first, false).unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn foreign_changes_are_not_overwritten_silently() {
        let (root, sid) = setup("foreign");
        fs::write(root.join("a.txt"), "old").unwrap();
        let mut rec = Recorder::new(&sid, &root, "x");
        edit(&mut rec, &root, "a.txt", Some("agent"));
        fs::write(root.join("a.txt"), "user").unwrap();
        let turn = list(&sid)[0].turn.clone();
        assert_eq!(restore_file(&sid, &turn, "a.txt", false), Err(RestoreError::Changed(vec!["a.txt".into()])));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "user");
        assert_eq!(restore_file(&sid, &turn, "a.txt", true), Ok(vec!["a.txt".into()]));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "old");
    }

    #[test]
    fn edits_between_turns_are_not_lost_silently() {
        let (root, sid) = setup("between");
        fs::write(root.join("a.txt"), "old").unwrap();
        edit(&mut Recorder::new(&sid, &root, "один"), &root, "a.txt", Some("agent"));
        fs::write(root.join("a.txt"), "user").unwrap();
        edit(&mut Recorder::new(&sid, &root, "два"), &root, "a.txt", Some("agent 2"));
        let first = list(&sid).last().unwrap().turn.clone();
        assert_eq!(restore_turn(&sid, &first, false), Err(RestoreError::Changed(vec!["a.txt".into()])));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "agent 2");
        // последний ход возвращается без вопроса: работа человека при этом остаётся
        assert!(command(&sid, "").contains("a.txt"));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "user");
        assert_eq!(restore_turn(&sid, &first, false), Err(RestoreError::Changed(vec!["a.txt".into()])));
        assert_eq!(restore_turn(&sid, &first, true), Ok(vec!["a.txt".into()]));
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "old");
    }

    #[test]
    fn old_copies_are_removed_first() {
        let (root, sid) = setup("limit");
        let dir = session_dir(&sid);
        for i in 0..3 {
            fs::write(root.join("big.txt"), format!("{i}").repeat(1000)).unwrap();
            let mut rec = Recorder::new(&sid, &root, &format!("ход {i}"));
            edit(&mut rec, &root, "big.txt", Some("x"));
        }
        // отдельная папка: предел общий для всех сессий, а соседние тесты идут одновременно
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        fs::rename(&dir, home.join("s")).unwrap();
        cleanup_in(&home, 2500, 0);
        let left = |p: &str| fs::read_dir(home.join(p)).unwrap().count();
        assert_eq!((left("s"), left("s/blobs")), (3, 2), "два новых хода и папка копий");
        cleanup_in(&home, 2500, u64::MAX);
        assert_eq!(left("."), 0, "старые ходы уходят вместе с сессией");
    }

    #[test]
    fn deleted_session_takes_its_copies() {
        let (root, sid) = setup("delete");
        edit(&mut Recorder::new(&sid, &root, "x"), &root, "a.txt", Some("x"));
        assert!(session_dir(&sid).exists());
        delete_session(&sid);
        assert!(!session_dir(&sid).exists());
    }
}
