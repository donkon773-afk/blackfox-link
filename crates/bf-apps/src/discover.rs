//! Где на этом ПК лежат программы BlackFox и манифесты для них.
//!
//! В шаблонах (`templates/apps.json`) нет путей конкретного ПК: только имена файлов и обычные
//! папки установки. Программа ищется по ярлыкам «Пуска» и рабочего стола, в этих папках,
//! рядом с нами (общий выпуск) и, наконец, среди запущенных.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Map, Value};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
};

use crate::manifest::{Manifest, SCHEMA, file_name};
use crate::probe::Snapshot;
use crate::{lnk, win};

#[derive(Debug, Deserialize)]
struct Template {
    find: Find,
    app: Map<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
struct Find {
    /// Имена файлов программы, лучшее первым.
    exe: Vec<String>,
    #[serde(default)]
    dirs: Vec<String>,
    /// Лежит в одной папке с другой программой.
    #[serde(default)]
    beside: String,
    #[serde(default)]
    listener: Option<Listener>,
}

/// Служба узнаётся по своему порту: сценарий под `pythonw.exe` иначе не найти.
#[derive(Debug, Deserialize)]
struct Listener {
    port: u16,
    process: Vec<String>,
}

impl Template {
    fn text(&self, key: &str) -> &str {
        self.app.get(key).and_then(Value::as_str).unwrap_or("")
    }
}

fn templates() -> &'static [Template] {
    static ALL: OnceLock<Vec<Template>> = OnceLock::new();
    ALL.get_or_init(|| serde_json::from_str(include_str!("../templates/apps.json")).expect("шаблоны вшиты в программу"))
}

/// Место программы в списке: как в шаблонах, добавленные владельцем — после них.
pub(crate) fn order(id: &str) -> usize {
    templates().iter().position(|t| t.text("id") == id).unwrap_or(usize::MAX)
}

pub(crate) fn template_about(id: &str) -> Option<&'static str> {
    templates().iter().find(|t| t.text("id") == id).map(|t| t.text("about"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    exe: PathBuf,
    /// Рабочая папка из ярлыка: некоторые программы ищут данные от неё.
    cwd: Option<PathBuf>,
}

/// Что известно о ПК на время одного поиска.
#[derive(Default)]
pub struct Sources {
    shortcuts: Vec<Place>,
    /// Папки общего выпуска: рядом с нами и соседние.
    release: Vec<PathBuf>,
    seen: Snapshot,
}

impl Sources {
    /// Смотрит ярлыки, соседние папки и запущенные программы. Ничего не запускает.
    pub fn look() -> Self {
        let mut links = Vec::new();
        for id in [FOLDERID_Programs, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_PublicDesktop] {
            if let Some(dir) = win::known_folder(&id) {
                collect_links(&dir, 0, &mut links);
            }
        }
        let here = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
        let release = here
            .iter()
            .flat_map(|d| [d.clone(), d.join("link"), d.join("hub"), d.join("harness"), d.join("onepc")])
            .chain(here.iter().filter_map(|d| d.parent()).flat_map(|up| {
                [up.to_path_buf(), up.join("link"), up.join("hub"), up.join("harness"), up.join("onepc")]
            }))
            .collect();
        let mut seen = Snapshot::take(&[]);
        for p in &mut seen.processes {
            let wanted = templates().iter().any(|t| {
                let names = t.find.exe.iter().chain(t.find.listener.iter().flat_map(|l| &l.process));
                names.into_iter().any(|n| n.eq_ignore_ascii_case(&p.name))
            });
            if wanted {
                p.path = win::process_path(p.pid);
            }
        }
        Self { shortcuts: links, release, seen }
    }
}

fn collect_links(dir: &Path, depth: usize, out: &mut Vec<Place>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        // с рабочего стола и из «Пуска» хватает двух уровней папок
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            if depth < 2 {
                collect_links(&path, depth + 1, out);
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            if let Some(s) = lnk::read(&path) {
                let cwd = Some(PathBuf::from(s.work_dir)).filter(|d| d.is_absolute() && d.is_dir());
                out.push(Place { exe: s.target.into(), cwd });
            }
        }
    }
}

/// `%ИМЯ%\папка` → полный путь; нет такой переменной — нет и папки.
fn expand(s: &str) -> Option<PathBuf> {
    let rest = s.strip_prefix('%')?;
    let (name, tail) = rest.split_once('%')?;
    Some(PathBuf::from(std::env::var_os(name)?).join(tail.trim_start_matches('\\')))
}

fn newest(mut found: Vec<Place>) -> Vec<Place> {
    found.retain(|p| p.exe.is_file());
    found.sort_by_key(|p| {
        let t = std::fs::metadata(&p.exe).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        std::cmp::Reverse(t)
    });
    let mut out: Vec<Place> = Vec::new();
    for p in found {
        if !out.iter().any(|q| crate::probe::same_path(&q.exe.to_string_lossy(), &p.exe.to_string_lossy())) {
            out.push(p);
        }
    }
    out
}

/// Все найденные места, лучшее первым: установленное владельцем, общий выпуск, запущенное.
/// Внутри группы — самая новая сборка.
fn places(t: &Template, src: &Sources, link_dir: Option<&Path>) -> Vec<Place> {
    let mut out = Vec::new();
    for name in &t.find.exe {
        let at = |dir: &Path| Place { exe: dir.join(name), cwd: None };
        let mut own: Vec<Place> = src
            .shortcuts
            .iter()
            .filter(|p| file_name(&p.exe.to_string_lossy()).eq_ignore_ascii_case(name))
            .cloned()
            .collect();
        own.extend(t.find.dirs.iter().filter_map(|d| expand(d)).map(|d| at(&d)));
        if !t.find.beside.is_empty() {
            own.extend(link_dir.map(at));
        }
        let near = src.release.iter().map(|d| at(d)).collect();
        let live = src
            .seen
            .processes
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(name))
            .filter_map(|p| Some(Place { exe: p.path.as_ref()?.into(), cwd: None }))
            .collect();
        for group in [own, near, live] {
            out.extend(newest(group));
        }
    }
    let mut unique: Vec<Place> = Vec::new();
    for p in out {
        if !unique.iter().any(|q| crate::probe::same_path(&q.exe.to_string_lossy(), &p.exe.to_string_lossy())) {
            unique.push(p);
        }
    }
    unique
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Манифест уже есть: правки владельца не трогаем.
    Kept,
    NotFound,
    /// Готов к записи; `others` — другие найденные копии программы.
    New { manifest: Box<Manifest>, others: Vec<PathBuf> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub id: String,
    pub title: String,
    pub outcome: Outcome,
}

/// Указания человека: путь к программе (`id`, файл) и к серверу Arma 3 MCP.
#[derive(Debug, Clone, Default)]
pub struct Hints {
    pub apps: Vec<(String, PathBuf)>,
    pub arma3_mcp: Option<PathBuf>,
}

/// Что записать в папку `dir`. Сама ничего не пишет.
pub fn plan(dir: &Path, src: &Sources, hints: &Hints) -> Vec<Plan> {
    let mut link_dir: Option<PathBuf> = None;
    let mut out = Vec::new();
    for t in templates() {
        let id = t.text("id");
        let hint = hints.apps.iter().find(|(i, _)| i == id).map(|(_, p)| Place { exe: p.clone(), cwd: None });
        let mut found: Vec<Place> = hint.into_iter().collect();
        if found.is_empty() {
            found = places(t, src, link_dir.as_deref());
        }
        let by_port = t.find.listener.as_ref().and_then(|l| listening(l, src));
        if id == "link" {
            link_dir = found.first().and_then(|p| p.exe.parent()).map(Path::to_path_buf);
        }
        let outcome = if dir.join(format!("{id}.json")).exists() {
            Outcome::Kept
        } else {
            match (by_port, found.first()) {
                // служба работает прямо сейчас — это она и есть
                (Some((process, place)), _) => build(t, place.as_ref(), &process, &found, hints),
                (None, Some(place)) => build(t, Some(place), "", &found, hints),
                (None, None) => Outcome::NotFound,
            }
        };
        out.push(Plan { id: id.into(), title: t.text("title").into(), outcome });
    }
    out
}

/// Кто слушает порт службы: имя процесса и файл, если это её собственная программа.
fn listening(l: &Listener, src: &Sources) -> Option<(String, Option<Place>)> {
    let owner = |pid: u32| src.seen.processes.iter().find(|p| p.pid == pid);
    let p = src
        .seen
        .listeners
        .iter()
        .filter(|(port, _)| *port == l.port)
        .filter_map(|(_, pid)| owner(*pid))
        .find(|p| l.process.iter().any(|n| n.eq_ignore_ascii_case(&p.name)))?;
    let script = p.name.to_ascii_lowercase().starts_with("python");
    let place = p.path.as_ref().filter(|_| !script).map(|exe| Place { exe: exe.into(), cwd: None });
    Some((p.name.clone(), place))
}

fn build(t: &Template, place: Option<&Place>, process: &str, found: &[Place], hints: &Hints) -> Outcome {
    let exe = place.map(|p| p.exe.to_string_lossy().into_owned()).unwrap_or_default();
    let cwd = place
        .and_then(|p| p.cwd.clone().or_else(|| p.exe.parent().map(Path::to_path_buf)))
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut app = t.app.clone();
    app.insert("schema".into(), SCHEMA.into());
    app.insert("exe".into(), exe.clone().into());
    app.insert("cwd".into(), cwd.into());
    if !process.is_empty() {
        app.insert("process".into(), process.into());
    }
    if let Some(command) = app.get_mut("mcp").and_then(|m| m.get_mut("command")) {
        if command == "{exe}" {
            *command = exe.clone().into();
        }
    }
    if let (true, Some(script)) = (t.text("id") == "war-architect", &hints.arma3_mcp) {
        app.insert(
            "mcp".into(),
            serde_json::json!({"name": "arma3", "command": "python", "args": [script.to_string_lossy()]}),
        );
    }
    // тот же разбор, что и у файла: негодный манифест не должен попасть на диск
    match Manifest::parse(&Value::Object(app).to_string()) {
        Ok(manifest) => Outcome::New {
            others: found.iter().filter(|p| Some(*p) != place).map(|p| p.exe.clone()).collect(),
            manifest: Box::new(manifest),
        },
        Err(_) => Outcome::NotFound,
    }
}

/// Записывает новый манифест. Файл, появившийся после поиска, не перезаписывается.
pub fn write(dir: &Path, m: &Manifest) -> std::io::Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", m.id));
    let mut text = serde_json::to_string_pretty(m).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::File::create_new(&path)?.write_all(text.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{HealthKind, load_dir};
    use crate::probe::Proc;

    fn exe(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), "MZ").unwrap();
        dir.join(name)
    }

    fn new(plans: &[Plan], id: &str) -> Manifest {
        match &plans.iter().find(|p| p.id == id).unwrap().outcome {
            Outcome::New { manifest, .. } => (**manifest).clone(),
            other => panic!("{id}: {other:?}"),
        }
    }

    #[test]
    fn templates_describe_every_program_without_paths() {
        let ids: Vec<&str> = templates().iter().map(|t| t.text("id")).collect();
        assert_eq!(ids, ["link", "bfcode", "bfcloud", "strata", "hub", "harness", "onepc", "war-architect"]);
        for t in templates() {
            assert!(!t.app.contains_key("exe") && !t.app.contains_key("cwd"));
            assert!(t.find.dirs.iter().all(|d| d.starts_with('%')), "{:?}", t.find.dirs);
            // запуск агентом без спроса владелец включает сам
            assert_eq!(t.app["launch"]["agent"], Value::Bool(false));
            // описание переводится по полному совпадению: правка шаблона требует правки перевода
            let catalog = include_str!("../../../link/crates/bflink-i18n/src/catalog.json");
            assert!(catalog.contains(&format!("\"ru\": \"{}\"", t.text("about"))), "{}", t.text("about"));
        }
    }

    #[test]
    fn found_programs_become_manifests_and_edits_survive() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, fresh) = (exe(&tmp.path().join("old"), "bflink.exe"), exe(&tmp.path().join("new"), "bflink.exe"));
        let past = SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(past).unwrap();
        exe(&tmp.path().join("new"), "bfcode.exe");
        let hub = exe(&tmp.path().join("hub"), "bf-hub.exe");
        let proc = |pid, name: &str, path: Option<&Path>| Proc {
            pid,
            ppid: 0,
            name: name.into(),
            path: path.map(|p| p.to_string_lossy().into_owned()),
            session: 1,
        };
        let src = Sources {
            shortcuts: vec![
                Place { exe: old.clone(), cwd: None },
                Place { exe: fresh.clone(), cwd: Some(tmp.path().into()) },
                Place { exe: tmp.path().join("gone").join("strata-desktop.exe"), cwd: None },
            ],
            release: vec![],
            seen: Snapshot {
                session: 1,
                processes: vec![
                    proc(10, "bf-hub.exe", Some(&hub)),
                    proc(11, "pythonw.exe", Some(Path::new(r"C:\Python\pythonw.exe"))),
                    proc(12, "pythonw.exe", Some(Path::new(r"C:\Python\pythonw.exe"))),
                ],
                listeners: vec![(8765, 10), (5833, 12)],
            },
        };
        let dir = tmp.path().join("apps");
        let plans = plan(&dir, &src, &Hints::default());

        // новая сборка лучше старой, рабочая папка — из ярлыка
        let link = new(&plans, "link");
        assert_eq!(PathBuf::from(&link.exe), fresh);
        assert_eq!(link.work_dir(), tmp.path());
        assert!(matches!(&plans[0].outcome, Outcome::New { others, .. } if others == &[old]));
        // рядом с Link
        assert_eq!(PathBuf::from(new(&plans, "bfcode").exe), tmp.path().join("new").join("bfcode.exe"));
        // служба под Python узнана по порту; интерпретатор программой не считается
        let harness = new(&plans, "harness");
        assert_eq!((harness.exe.as_str(), harness.process.as_str()), ("", "pythonw.exe"));
        assert_eq!(harness.health.kind, HealthKind::Http);
        assert_eq!(PathBuf::from(new(&plans, "hub").exe), hub);
        // ярлык на удалённую программу
        let strata = plans.iter().find(|p| p.id == "strata").unwrap();
        assert_eq!(strata.outcome, Outcome::NotFound);

        // план ничего не пишет, запись не затирает правку владельца
        assert!(!dir.exists());
        write(&dir, &link).unwrap();
        let mine = Manifest { title: "Мой Link".into(), ..link.clone() };
        std::fs::write(dir.join("link.json"), serde_json::to_string(&mine).unwrap()).unwrap();
        assert!(write(&dir, &link).is_err());
        assert_eq!(plan(&dir, &src, &Hints::default())[0].outcome, Outcome::Kept);
        assert_eq!(load_dir(&dir).apps, [mine]);
    }

    #[test]
    fn a_hint_wins_and_fills_mcp() {
        let tmp = tempfile::tempdir().unwrap();
        let onepc = exe(tmp.path(), "onepc-plus.exe");
        let war = exe(tmp.path(), "war-architect.exe");
        let hints = Hints {
            apps: vec![("onepc".into(), onepc.clone()), ("war-architect".into(), war)],
            arma3_mcp: Some(tmp.path().join("run_server.py")),
        };
        let plans = plan(&tmp.path().join("apps"), &Sources::default(), &hints);
        assert_eq!(PathBuf::from(new(&plans, "onepc").mcp.unwrap().command), onepc);
        assert_eq!(new(&plans, "war-architect").mcp.unwrap().name, "arma3");
    }
}
