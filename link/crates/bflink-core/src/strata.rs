//! Strata — локальный движок владельца: где он установлен, какие модели в нём подготовлены и
//! отвечает ли его сервер. Файлы Strata здесь только читаются.
//!
//! Модуль лежит в ядре, потому что о Strata спрашивают двое: запуск моделей (`bflink-engines`)
//! и BF-Code. Запросы идут только на `127.0.0.1`: адрес собирается из номера порта, поэтому ключ
//! не может уйти на другой компьютер.
//!
//! Не путать с движком `rustingstrata`: это другая программа.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

/// Id движка в настройках и имя его PID-файла.
pub const ENGINE: &str = "strata";
/// Порты, на которых приложение Strata открывает свой сервер модели.
pub const APP_PORTS: RangeInclusive<u16> = 18500..=18520;
/// Обычный порт общего шлюза приложения Strata.
pub const GATEWAY_PORT: u16 = 47831;

const MAX_INSTALLS: usize = 20;
const MAX_PACKS: usize = 128;
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

// ---------------------------------------------------------------- где установлена

/// Откуда искать. Отдельная структура, чтобы проверять поиск на временных папках.
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// Путь с вкладки «Движки»: папка Strata, её `control` или папка с `strata-*.json`.
    pub own: Option<PathBuf>,
    /// `STRATA_INSTALL_DIR`: если задана, другие папки с моделями не смотрим — как сама Strata.
    pub explicit: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
    pub localappdata: Option<PathBuf>,
}

impl Places {
    pub fn from_env(own: &str) -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let own = own.trim();
        Self {
            own: if own.is_empty() {
                var("BLACKFOX_ENGINE_STRATA")
            } else {
                Some(own.into())
            },
            explicit: var("STRATA_INSTALL_DIR"),
            appdata: var("APPDATA"),
            localappdata: var("LOCALAPPDATA"),
        }
    }

    fn app_settings(&self) -> Value {
        self.localappdata.as_ref().map_or(Value::Null, |d| {
            read_json(&d.join("Strata").join("app-settings.json"))
        })
    }

    /// Папки с `strata-*.json` в том порядке, в каком их смотрит Strata.
    pub fn installs(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = Vec::new();
        let mut add = |p: PathBuf| {
            if p.is_absolute() && !found.contains(&p) && !in_trash(&p) && p.is_dir() {
                found.push(p);
            }
        };
        if let Some(own) = &self.own {
            add(folder(own));
        }
        if let Some(p) = &self.explicit {
            add(p.clone());
            return found;
        }
        let listed = |settings: &Value| -> Vec<PathBuf> {
            settings["installs"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_INSTALLS)
                .filter_map(|v| v.as_str().filter(|s| !s.is_empty()).map(PathBuf::from))
                .collect()
        };
        if let Some(d) = &self.appdata {
            listed(&read_json(&d.join("Strata").join("settings.json")))
                .into_iter()
                .for_each(&mut add);
        }
        if let Some(d) = &self.localappdata {
            add(d.join("Strata").join("install"));
        }
        listed(&self.app_settings()).into_iter().for_each(&mut add);
        found
    }

    /// Папка управления Strata (`python\python.exe` и `serve\server.py`), если она известна без
    /// настроек модели: по своему пути или папке данных приложения.
    pub fn control(&self) -> Option<PathBuf> {
        let data = self.app_settings()["data_dir"].as_str().map(PathBuf::from);
        self.own
            .as_ref()
            .map(|p| folder(p))
            .into_iter()
            .chain(data)
            .flat_map(|d| [d.clone(), d.join("control")])
            .find(|d| is_control(d))
            // установка без приложения: папку управления помнят настройки моделей
            .or_else(|| {
                self.installs()
                    .iter()
                    .flat_map(|d| config_files(d))
                    .filter_map(|f| read_json(&f)["cwd"].as_str().map(PathBuf::from))
                    .find(|d| is_control(d))
            })
    }

    /// Модели всех папок; если id повторяется, действует первая найденная — как в Strata.
    pub fn packs(&self) -> Vec<Pack> {
        let control = self.control();
        let mut packs: Vec<Pack> = Vec::new();
        for dir in self.installs() {
            for file in config_files(&dir) {
                if packs.len() >= MAX_PACKS {
                    return packs;
                }
                if let Some(p) = read_pack(&file, control.as_deref()) {
                    if !packs.iter().any(|x| x.id == p.id) {
                        packs.push(p);
                    }
                }
            }
        }
        packs
    }

    /// Модель по id: остальные настройки не разбираются.
    pub fn pack(&self, id: &str) -> Option<Pack> {
        if !valid_id(id) {
            return None;
        }
        let control = self.control();
        self.installs()
            .iter()
            .find_map(|d| read_pack(&d.join(format!("strata-{id}.json")), control.as_deref()))
    }
}

/// Файлы настроек моделей в папке.
fn config_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| config_id(p).is_some())
        .collect();
    files.sort();
    files
}

/// Id модели из имени файла `strata-<id>.json`.
fn config_id(file: &Path) -> Option<&str> {
    let id = file
        .file_name()?
        .to_str()?
        .strip_prefix("strata-")?
        .strip_suffix(".json")?;
    (!id.ends_with(".shared-settings") && valid_id(id)).then_some(id)
}

/// Папка, на которую указывает путь: сама папка или та, где лежит указанный файл.
fn folder(p: &Path) -> PathBuf {
    if p.is_file() {
        // server.py лежит в control\serve, а нужна control
        let dir = p.parent().unwrap_or(p);
        if dir.file_name().is_some_and(|n| n == "serve") {
            return dir.parent().unwrap_or(dir).to_path_buf();
        }
        return dir.to_path_buf();
    }
    p.to_path_buf()
}

pub fn python(control: &Path) -> PathBuf {
    if cfg!(windows) {
        control.join("python").join("python.exe")
    } else {
        control.join("python").join("bin").join("python3")
    }
}

pub fn server_py(control: &Path) -> PathBuf {
    control.join("serve").join("server.py")
}

/// Рабочая папка управления. От удалённых и переехавших установок остаются папки без сервера.
fn is_control(dir: &Path) -> bool {
    python(dir).is_file() && server_py(dir).is_file()
}

pub fn version(control: &Path) -> String {
    std::fs::read_to_string(control.join("VERSION"))
        .map(|s| s.trim().chars().take(32).collect())
        .unwrap_or_default()
}

fn in_trash(p: &Path) -> bool {
    p.components().any(|c| {
        let name = c.as_os_str().to_string_lossy().to_lowercase();
        name == "$recycle.bin"
            || name == "recycler"
            || name == ".trash"
            || name.starts_with(".trash-")
    })
}

fn read_json(path: &Path) -> Value {
    let small = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_CONFIG_BYTES);
    if !small {
        return Value::Null;
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or(Value::Null)
}

// ---------------------------------------------------------------- модели

/// Модель, подготовленная в Strata.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pack {
    /// Имя файла настроек без `strata-` и `.json`.
    pub id: String,
    pub name: String,
    pub config: PathBuf,
    /// Папка управления; пусто — не найдена.
    pub control: Option<PathBuf>,
    /// Архитектура; пусто — основной движок Strata.
    pub arch: String,
    /// Контекст из параметров движка; 0 — в настройках не указан.
    pub ctx: u32,
    pub vision: bool,
    /// Размер файлов модели на диске.
    pub size_bytes: u64,
    /// Файлы и папки из настроек, которых нет на месте.
    pub missing: Vec<PathBuf>,
    /// При таком запуске сервер Strata переписал бы свои настройки. Это дело самой Strata,
    /// поэтому первый запуск должен пройти в ней.
    pub needs_strata: bool,
}

impl Pack {
    /// Модель намного больше памяти ПК: эксперты читаются с диска на каждый токен, и ответа
    /// агенту приходится ждать минутами.
    pub fn slow_for_agent(&self, ram_total_gb: f64) -> bool {
        let gb = self.size_bytes as f64 / (1u64 << 30) as f64;
        ram_total_gb > 0.0 && gb > ram_total_gb * 3.0
    }
}

fn valid_id(id: &str) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    id.len() <= 128
        && id.chars().next().is_some_and(ok)
        && id.chars().all(|c| ok(c) || matches!(c, '_' | '-' | '.'))
        && !id.contains("..")
}

/// Ключи, после которых в `args` идёт путь; `true` — папка.
const PATH_FLAGS: [(&str, bool); 7] = [
    ("--pack", true),
    ("--mtp", true),
    ("--native", false),
    ("--native-dense-gguf", false),
    ("--ple-gguf", false),
    ("--expert-profile", false),
    ("--model", false),
];

fn ctx_flags(arch: &str) -> &'static [&'static str] {
    match arch {
        "hy4-flash" => &["--context"],
        "ling32" => &["--ctx"],
        "nemochonk" => &["--ctx", "--max-context"],
        "qwen4exp_q4_lite" => &["--max-ctx", "--max-context", "--ctx"],
        _ => &["--max-context"],
    }
}

fn read_pack(file: &Path, control: Option<&Path>) -> Option<Pack> {
    let id = config_id(file)?;
    if std::fs::symlink_metadata(file)
        .ok()?
        .file_type()
        .is_symlink()
    {
        return None;
    }
    let cfg = read_json(file);
    let exe = cfg["exe"].as_str()?;
    let tokenizer = cfg["tokenizer"].as_str()?;
    let args: Vec<&str> = cfg["args"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let text = |key: &str| cfg[key].as_str().unwrap_or("").trim().to_string();
    let value = |flag: &str| {
        let at = args.iter().position(|a| *a == flag)?;
        args.get(at + 1).copied().filter(|v| !v.starts_with("--"))
    };

    let cwd = PathBuf::from(text("cwd"));
    let control = Some(cwd.as_path())
        .into_iter()
        .chain(control)
        .find(|d| is_control(d))
        .map(Path::to_path_buf);
    let base = control.clone().unwrap_or(cwd);
    let arch = text("arch");

    let mut paths: Vec<(PathBuf, bool)> = PATH_FLAGS
        .iter()
        .filter_map(|(flag, dir)| value(flag).map(|v| (base.join(v), *dir)))
        .collect();
    // у одних движков --vision — путь, у других — просто включатель
    paths.extend(value("--vision").map(|v| (base.join(v), false)));
    paths.extend(
        cfg["vision"]["mmproj"]
            .as_str()
            .map(|v| (base.join(v), false)),
    );
    let mut size_bytes = 0;
    let mut missing = Vec::new();
    let mut seen = BTreeSet::new();
    for (path, dir) in paths {
        for part in parts(&path) {
            if !seen.insert(part.clone()) {
                continue;
            }
            match std::fs::metadata(&part) {
                Ok(m) if m.is_dir() == dir => {
                    size_bytes += if dir { dir_size(&part, 3) } else { m.len() };
                }
                _ => missing.push(part),
            }
        }
    }
    // у NemoChonk сервер сам достраивает недостающие файлы токенизатора
    let tokenizer = base.join(tokenizer);
    if arch != "nemochonk" && !tokenizer.is_dir() {
        missing.push(tokenizer);
    }

    let name = text("model_name");
    let old_qwen4 = exe.contains("strata-q4-lite") && value("--pack").is_none();
    let hip_without_card = cfg["backend"] == "hip" && cfg["gpu"].is_null();
    Some(Pack {
        id: id.to_string(),
        name: if name.is_empty() {
            id.to_string()
        } else {
            name
        },
        config: file.to_path_buf(),
        control,
        ctx: ctx_flags(&arch)
            .iter()
            .find_map(|f| value(f)?.parse().ok())
            .unwrap_or(0),
        arch,
        vision: args.contains(&"--vision") || cfg["vision"].is_object(),
        size_bytes,
        missing,
        needs_strata: old_qwen4 || hip_without_card,
    })
}

/// Все части файла `имя-00001-of-00006.gguf`. Ссылка на другую часть означает только её саму.
fn parts(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let total = name.split_once("-00001-of-").and_then(|(head, tail)| {
        let (n, ext) = tail.split_once('.')?;
        Some((
            head,
            n.parse::<u32>().ok().filter(|n| *n <= 999)?,
            n.len(),
            ext,
        ))
    });
    match total {
        Some((head, count, width, ext)) => (1..=count)
            .map(|i| path.with_file_name(format!("{head}-{i:05}-of-{count:0width$}.{ext}")))
            .collect(),
        None => vec![path.to_path_buf()],
    }
}

fn dir_size(dir: &Path, depth: u32) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_file() => m.len(),
            Ok(m) if m.is_dir() && depth > 0 => dir_size(&e.path(), depth - 1),
            _ => 0,
        })
        .sum()
}

// ---------------------------------------------------------------- работающий сервер

/// Ответ `GET /health` сервера Strata (без ключа).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerInfo {
    pub model: String,
    pub ctx: u32,
    pub images: bool,
    pub key_required: bool,
    /// `false` — модель выгружена и загрузится с первым запросом.
    pub loaded: bool,
}

pub fn parse_health(body: &str) -> Option<ServerInfo> {
    let v: Value = serde_json::from_str(body).ok()?;
    if v["service"] != ENGINE {
        return None;
    }
    Some(ServerInfo {
        model: v["model"].as_str().unwrap_or("").to_string(),
        ctx: v["max_context"].as_u64().unwrap_or(0) as u32,
        images: v["images"] == true,
        key_required: v["api_key"] == true,
        loaded: v["loaded"] != false,
    })
}

/// Strata на этом порту? Запоминает ответ для [`is_strata`].
pub fn probe(port: u16, timeout: Duration) -> Option<ServerInfo> {
    let info = request(port, "GET", "/health", None, timeout)
        .ok()
        .filter(|r| r.0 == 200)
        .and_then(|r| parse_health(&r.1));
    if let Ok(mut seen) = SEEN.lock() {
        if info.is_some() {
            seen.insert(port);
        } else {
            seen.remove(&port);
        }
    }
    info
}

/// Порты, где последний опрос видел Strata.
static SEEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

/// Видел ли последний опрос Strata по этому адресу.
pub fn seen(base: &str) -> bool {
    loopback_port(base).is_some_and(|port| SEEN.lock().is_ok_and(|s| s.contains(&port)))
}

/// Отвечает ли по этому адресу Strata. Запросов не делает: знает о своём запуске и о том, что
/// видел последний опрос.
pub fn is_strata(home: &Path, base: &str) -> bool {
    seen(base) || Run::key_for(home, base).is_some()
}

/// Порт адреса `http://127.0.0.1:ПОРТ` — и только такого.
pub fn loopback_port(base: &str) -> Option<u16> {
    let port = base.strip_prefix("http://127.0.0.1:")?;
    port.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| port.parse().ok())?
}

/// Запрос к серверу на этом ПК: код и тело ответа. HTTP/1.0 — чтобы ответ пришёл одним куском и
/// соединение закрылось; сам сервер Strata отвечает так же.
pub fn request(
    port: u16,
    method: &str,
    path: &str,
    key: Option<&str>,
    timeout: Duration,
) -> std::io::Result<(u16, String)> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // закрытый порт Windows держит около двух секунд, а живой сервер на этом ПК отвечает сразу
    let mut stream = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_millis(400)))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let auth = key.map_or(String::new(), |k| format!("Authorization: Bearer {k}\r\n"));
    let body = if method == "POST" { "{}" } else { "" };
    write!(
        stream,
        "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{auth}\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )?;
    let mut raw = Vec::new();
    stream.take(4 * MAX_CONFIG_BYTES).read_to_end(&mut raw)?;
    let raw = String::from_utf8_lossy(&raw);
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or(std::io::ErrorKind::InvalidData)?;
    Ok((status, body.to_string()))
}

/// Запуск Strata этой программой: порт и ключ, созданный для него. Лежит отдельно от PID-файла и
/// лога, чтобы ключ не попал в них; вместе с остановкой сервера файл удаляется.
#[derive(Clone, PartialEq)]
pub struct Run {
    pub pid: u32,
    pub port: u16,
    pub key: String,
}

impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Run {{ pid: {}, port: {}, key: *** }}",
            self.pid, self.port
        )
    }
}

impl Run {
    fn path(home: &Path) -> PathBuf {
        home.join("strata").join("run.json")
    }

    pub fn load(home: &Path) -> Option<Self> {
        let v = read_json(&Self::path(home));
        Some(Self {
            pid: v["pid"].as_u64()? as u32,
            port: u16::try_from(v["port"].as_u64()?).ok()?,
            key: v["key"].as_str()?.to_string(),
        })
    }

    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        let path = Self::path(home);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let v = json!({ "pid": self.pid, "port": self.port, "key": self.key });
        std::fs::write(path, v.to_string())
    }

    pub fn clear(home: &Path) {
        let _ = std::fs::remove_file(Self::path(home));
    }

    /// Ключ запущенной Link Strata — только для её собственного адреса.
    pub fn key_for(home: &Path, base: &str) -> Option<String> {
        let port = loopback_port(base)?;
        Self::load(home).filter(|r| r.port == port).map(|r| r.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn control(dir: &Path) -> PathBuf {
        write(&python(dir), "");
        write(&server_py(dir), "");
        write(&dir.join("VERSION"), "0.1.87\n");
        dir.to_path_buf()
    }

    /// Папки, как их создаёт приложение Strata, но во временном каталоге.
    fn layout() -> (tempfile::TempDir, Places) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let data = root.join("data");
        let cwd = control(&data.join("control"));
        let m = data.join("models");
        for i in 1..=3 {
            write(&m.join(format!("Big-0000{i}-of-00003.gguf")), "12345");
        }
        write(&m.join("Ple-00002-of-00002.gguf"), "12");
        write(&data.join("packs/big/a.bin"), "1234567");
        write(&data.join("packs/big/tokenizer/vocab.json"), "{}");
        let local = root.join("local");
        let install = local.join("Strata/install");
        let big = json!({
            "exe": "component:strata-engine", "cwd": cwd, "model_name": "Big Model",
            "tokenizer": data.join("packs/big/tokenizer"),
            "args": ["--pack", data.join("packs/big"), "--native", m.join("Big-00001-of-00003.gguf"),
                     "--ple-gguf", m.join("Ple-00002-of-00002.gguf"),
                     "--max-context", "131072", "--vision", "--spec", "2"],
        });
        write(&install.join("strata-big.json"), &format!("\u{feff}{big}"));
        write(&install.join("strata-big.shared-settings.json"), "{}");
        write(&install.join("strata-big.json.bak"), &big.to_string());
        write(&install.join("strata-broken.json"), "{");
        write(&install.join("strata-Bad Name.json"), &big.to_string());
        let nemo = json!({
            "exe": "component:strata-nemochonk", "cwd": cwd, "arch": "nemochonk",
            "tokenizer": m.join("нет"),
            "args": ["--model", m.join("нет.strata"), "--ctx", "4096", "--vision", m.join("v.strata")],
        });
        write(&install.join("strata-nemo.json"), &nemo.to_string());
        write(
            &local.join("Strata/app-settings.json"),
            &json!({"data_dir": data, "installs": [install, "относительный"]}).to_string(),
        );
        let places = Places {
            localappdata: Some(local),
            ..Places::default()
        };
        (tmp, places)
    }

    #[test]
    fn finds_packs_from_app_settings_and_reads_their_facts() {
        let (tmp, places) = layout();
        let packs = places.packs();
        assert_eq!(
            packs.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["big", "nemo"]
        );
        let big = &packs[0];
        assert_eq!(
            (big.name.as_str(), big.ctx, big.vision),
            ("Big Model", 131_072, true)
        );
        // три части файла, одна часть второго, папка с токенизатором
        assert_eq!(big.size_bytes, 15 + 2 + 7 + 2);
        assert!(
            big.missing.is_empty() && !big.needs_strata,
            "{:?}",
            big.missing
        );
        assert_eq!(big.control, Some(tmp.path().join("data/control")));
        let nemo = &packs[1];
        assert_eq!((nemo.name.as_str(), nemo.ctx), ("nemo", 4096));
        // токенизатор NemoChonk сервер создаёт сам
        assert_eq!(nemo.missing.len(), 2, "{:?}", nemo.missing);
        assert_eq!(places.pack("big").as_ref(), Some(big));
        assert!(places.pack("../big").is_none());
    }

    #[test]
    fn missing_part_and_dead_control_are_reported() {
        let (tmp, places) = layout();
        fs::remove_file(tmp.path().join("data/models/Big-00002-of-00003.gguf")).unwrap();
        fs::remove_file(python(&tmp.path().join("data/control"))).unwrap();
        let big = places.pack("big").unwrap();
        assert_eq!(big.missing.len(), 1);
        assert!(big.missing[0].ends_with("Big-00002-of-00003.gguf"));
        assert_eq!(big.control, None);
    }

    #[test]
    fn explicit_folder_replaces_the_rest_and_own_control_helps_moved_configs() {
        let (tmp, mut places) = layout();
        let other = tmp.path().join("other");
        write(
            &other.join("strata-moved.json"),
            &json!({"exe": "x", "tokenizer": other, "args": [], "cwd": "Z:\\нет"}).to_string(),
        );
        places.explicit = Some(other);
        let packs = places.packs();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "moved");
        assert_eq!(packs[0].control, Some(tmp.path().join("data/control")));
        // указан сам server.py
        let own = Places {
            own: Some(tmp.path().join("data/control/serve/server.py")),
            ..Places::default()
        };
        assert_eq!(own.control(), Some(tmp.path().join("data/control")));
    }

    #[test]
    fn configs_that_strata_would_rewrite_are_marked() {
        let tmp = tempfile::tempdir().unwrap();
        let pack = |cfg: Value| {
            let file = tmp.path().join("strata-x.json");
            fs::write(&file, cfg.to_string()).unwrap();
            read_pack(&file, None).unwrap().needs_strata
        };
        let t = tmp.path();
        assert!(pack(
            json!({"exe": "component:strata-q4-lite", "tokenizer": t, "args": []})
        ));
        assert!(!pack(
            json!({"exe": "component:strata-q4-lite", "tokenizer": t, "args": ["--pack", t]})
        ));
        assert!(pack(
            json!({"exe": "a", "tokenizer": t, "args": [], "backend": "hip"})
        ));
        assert!(!pack(
            json!({"exe": "a", "tokenizer": t, "args": [], "backend": "hip", "gpu": 0})
        ));
    }

    #[test]
    fn slow_is_judged_by_memory_not_by_name() {
        let pack = |gb: u64| Pack {
            size_bytes: gb << 30,
            ..Pack::default()
        };
        assert!(pack(158).slow_for_agent(32.0));
        assert!(!pack(56).slow_for_agent(32.0));
        assert!(!pack(158).slow_for_agent(0.0));
    }

    #[test]
    fn key_goes_only_to_the_address_of_our_server() {
        let home = tempfile::tempdir().unwrap();
        let run = Run {
            pid: 1,
            port: 18600,
            key: "secret".into(),
        };
        run.save(home.path()).unwrap();
        let key = |base: &str| Run::key_for(home.path(), base);
        assert_eq!(key("http://127.0.0.1:18600").as_deref(), Some("secret"));
        for other in [
            "http://127.0.0.1:18601",
            "http://192.0.2.1:18600",
            "http://127.0.0.1:18600@evil.example",
            "http://127.0.0.1:18600.evil.example",
            "https://127.0.0.1:18600",
            "http://127.0.0.1:",
        ] {
            assert_eq!(key(other), None, "{other}");
        }
        assert!(is_strata(home.path(), "http://127.0.0.1:18600"));
        assert!(!format!("{run:?}").contains("secret"));
        Run::clear(home.path());
        assert_eq!(key("http://127.0.0.1:18600"), None);
    }

    #[test]
    fn only_a_strata_answer_counts() {
        assert_eq!(parse_health(r#"{"status":"ok"}"#), None);
        let s = parse_health(
            r#"{"status":"ok","service":"strata","model":"m","max_context":4096,
                "images":true,"api_key":true,"loaded":false}"#,
        )
        .unwrap();
        assert_eq!(
            s,
            ServerInfo {
                model: "m".into(),
                ctx: 4096,
                images: true,
                key_required: true,
                loaded: false
            }
        );
    }
}
