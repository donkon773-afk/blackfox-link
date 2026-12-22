//! Манифест `blackfox.app.v1`: чтение, проверка, папка с манифестами.

use std::fmt;
use std::path::{Path, PathBuf};

use bflink_i18n::{tr, trs};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA: &str = "blackfox.app.v1";
/// Манифест — страница текста; больше читать незачем.
const MAX_FILE: u64 = 64 * 1024;

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub about: String,
    /// `#rrggbb` — цвет карточки.
    #[serde(default)]
    pub color: String,
    /// Одна-две буквы на карточке.
    #[serde(default)]
    pub glyph: String,
    /// Полный путь; пусто — только у программ, которые отсюда не запускают.
    #[serde(default)]
    pub exe: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Рабочая папка; пусто — папка программы.
    #[serde(default)]
    pub cwd: String,
    /// Имя процесса; пусто — имя файла `exe`.
    #[serde(default)]
    pub process: String,
    #[serde(default)]
    pub ports: Vec<u16>,
    #[serde(default)]
    pub health: Health,
    #[serde(default)]
    pub open: Open,
    #[serde(default)]
    pub launch: LaunchRule,
    /// Служба, от которой зависят другие: отсюда её не запускают.
    #[serde(default)]
    pub protected: bool,
    /// MCP-сервер программы, если он есть.
    #[serde(default)]
    pub mcp: Option<McpInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthKind {
    /// Есть процесс с этим именем и путём.
    Process,
    /// Порт слушает наша программа.
    Tcp,
    /// То же и ещё ответ 2xx по `url`.
    Http,
    /// OnePC Plus: процесс и порт. Его защищённый файл связи не читаем — там ключ.
    OnepcDpapi,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub kind: HealthKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

impl Default for Health {
    fn default() -> Self {
        Self { kind: HealthKind::Process, url: String::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Open {
    /// Можно ли открыть программу кнопкой. `false` — программа терминала или служба.
    #[serde(default = "yes")]
    pub exe: bool,
}

impl Default for Open {
    fn default() -> Self {
        Self { exe: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    /// Человек нажал — открываем.
    User,
    /// Ещё один вопрос перед запуском: программа займёт память или видеокарту.
    #[default]
    Confirm,
    Never,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LaunchRule {
    #[serde(default)]
    pub policy: Policy,
    /// ИИ-агент может запускать сам; иначе он только просит, а решает человек.
    #[serde(default)]
    pub agent: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct McpInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Адрес без токена: токен в манифесте — ошибка.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

/// Что не так с манифестом. Коды общие с `hub/apps.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadManifest {
    pub code: &'static str,
    /// Подробность от разборщика (английский текст или пусто). Содержимого файла здесь нет.
    pub detail: String,
}

fn bad(code: &'static str) -> BadManifest {
    BadManifest { code, detail: String::new() }
}

impl fmt::Display for BadManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self.code {
            "schema" => trs(format!("неизвестная версия формата, нужна {SCHEMA}")),
            "id" => tr("id: латинские буквы, цифры и дефис").into(),
            "title" => tr("нет названия программы").into(),
            "exe" => tr("exe: нужен полный путь к файлу .exe на диске этого ПК").into(),
            "cwd" => tr("cwd: нужен полный путь к папке").into(),
            "process" => tr("process: нужно имя файла .exe без пути").into(),
            "ports" => tr("ports: нужны номера портов от 1 до 65535").into(),
            "health" => tr("health: проверка по HTTP — только адрес этого ПК (127.0.0.1)").into(),
            "color" => tr("color: цвет в виде #rrggbb").into(),
            "glyph" => tr("glyph: не больше двух символов").into(),
            "mcp" => tr("mcp: нужно имя и одно из двух — command или url").into(),
            "secret" => tr("в манифесте похоже на ключ или токен: уберите его оттуда").into(),
            "name" => tr("имя файла должно совпадать с id").into(),
            "read" => tr("файл не читается").into(),
            _ => tr("не тот тип или значение поля").to_string(),
        };
        f.write_str(&text)?;
        if self.detail.is_empty() { Ok(()) } else { write!(f, " ({})", self.detail) }
    }
}

impl std::error::Error for BadManifest {}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, BadManifest> {
        let format = |e: serde_json::Error| BadManifest { code: "format", detail: e.to_string() };
        // «Блокнот» сохраняет UTF-8 с меткой порядка байтов
        let raw: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(format)?;
        if !raw.is_object() {
            return Err(bad("format"));
        }
        // сначала версия: у следующей версии поля могут быть другого типа
        if raw["schema"].as_str() != Some(SCHEMA) {
            return Err(bad("schema"));
        }
        let mut m: Manifest = serde_json::from_value(raw).map_err(format)?;
        m.check()?;
        if m.process.is_empty() {
            m.process = file_name(&m.exe).into();
        }
        Ok(m)
    }

    fn check(&self) -> Result<(), BadManifest> {
        let ensure = |ok: bool, code| if ok { Ok(()) } else { Err(bad(code)) };
        // нулевой символ оборвал бы путь или командную строку на полуслове
        let mut run = self.args.iter().chain([&self.exe, &self.cwd, &self.process]);
        ensure(!run.any(|s| s.contains('\0')), "format")?;
        ensure(is_id(&self.id), "id")?;
        ensure(!self.title.trim().is_empty() && self.title.chars().count() <= 60, "title")?;
        ensure(
            if self.exe.is_empty() {
                self.launch.policy == Policy::Never
            } else {
                is_absolute(&self.exe) && is_exe(&self.exe)
            },
            "exe",
        )?;
        ensure(self.cwd.is_empty() || is_absolute(&self.cwd), "cwd")?;
        ensure(
            if self.process.is_empty() {
                !self.exe.is_empty()
            } else {
                !self.process.contains(['/', '\\', ':']) && is_exe(&self.process)
            },
            "process",
        )?;
        let by_port = matches!(self.health.kind, HealthKind::Tcp | HealthKind::Http);
        ensure(
            !self.ports.contains(&0) && self.ports.len() <= 16 && !(by_port && self.ports.is_empty()),
            "ports",
        )?;
        ensure(self.health.kind != HealthKind::Http || local_url(&self.health.url).is_some(), "health")?;
        ensure(self.color.is_empty() || is_color(&self.color), "color")?;
        ensure(self.glyph.chars().count() <= 2, "glyph")?;
        let mut texts: Vec<&str> = self.args.iter().map(String::as_str).collect();
        texts.push(&self.health.url);
        if let Some(mcp) = &self.mcp {
            let web = mcp.url.starts_with("http://") || mcp.url.starts_with("https://");
            ensure(
                is_mcp_name(&mcp.name)
                    && mcp.command.is_empty() != mcp.url.is_empty()
                    && (mcp.url.is_empty() || web),
                "mcp",
            )?;
            texts.push(&mcp.url);
            texts.extend(mcp.args.iter().map(String::as_str));
            // у шины Multi-Harness токен записывают прямо в путь
            ensure(!mcp.url.split('/').skip(3).any(looks_random), "secret")?;
        }
        ensure(!texts.into_iter().any(names_secret), "secret")
    }

    /// Папка, в которой программа начинает работу.
    pub fn work_dir(&self) -> PathBuf {
        if self.cwd.is_empty() {
            Path::new(&self.exe).parent().unwrap_or(Path::new("")).to_path_buf()
        } else {
            PathBuf::from(&self.cwd)
        }
    }

    /// Описание на языке интерфейса: переводится только текст из шаблона, а слова владельца
    /// показываются как есть.
    pub fn about_text(&self) -> &str {
        match crate::discover::template_about(&self.id) {
            Some(about) if about == self.about => tr(about),
            _ => &self.about,
        }
    }
}

fn is_id(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_mcp_name(s: &str) -> bool {
    is_id(&s.replace('_', "-"))
}

fn is_exe(s: &str) -> bool {
    s.len() > 4 && s.to_ascii_lowercase().ends_with(".exe")
}

/// `C:\папка\…` без `..`. Сетевые папки не годятся: файл там может подменить другой ПК.
fn is_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/')
        && !s.split(['\\', '/']).any(|part| part == "..")
}

fn is_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
}

/// Адрес этого ПК: (узел для соединения, порт, путь).
pub(crate) fn local_url(url: &str) -> Option<(&'static str, u16, &str)> {
    let rest = url.strip_prefix("http://")?;
    let cut = rest.find('/').unwrap_or(rest.len());
    let (host, path) = rest.split_at(cut);
    // `parse` принял бы и «+80»
    let number = |p: &str| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten();
    let (name, port) = match host.strip_prefix("[::1]") {
        Some("") => ("[::1]", 80),
        Some(p) => ("[::1]", number(p.strip_prefix(':')?)?),
        None => match host.split_once(':') {
            Some((h, p)) => (h, number(p)?),
            None => (host, 80),
        },
    };
    let host = match name {
        "127.0.0.1" | "localhost" => "127.0.0.1",
        "[::1]" => "::1",
        _ => return None,
    };
    let clean = path.bytes().all(|b| b.is_ascii_graphic());
    (port != 0 && clean).then_some((host, port, if path.is_empty() { "/" } else { path }))
}

/// `--api-key=…`, `?token=…` и подобное.
fn names_secret(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    ["token=", "secret=", "password=", "api_key=", "api-key=", "apikey=", "bearer "].iter().any(|k| s.contains(k))
}

/// Длинный кусок пути из букв и цифр подряд — почти наверняка токен.
fn looks_random(part: &str) -> bool {
    part.len() >= 20 && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Папка манифестов: `BLACKFOX_ECOSYSTEM\apps` или `%APPDATA%\BlackFox\ecosystem\apps`.
pub fn apps_dir() -> PathBuf {
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("BLACKFOX_ECOSYSTEM")
        .unwrap_or_else(|| var("APPDATA").unwrap_or_default().join("BlackFox").join("ecosystem"))
        .join("apps")
}

#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub apps: Vec<Manifest>,
    /// `(имя файла, причина)`: сломанный манифест не должен прятать остальные.
    pub bad: Vec<(String, BadManifest)>,
}

/// Читает все `*.json` папки. Нет папки — пустой список: программы ещё не описаны.
pub fn load_dir(dir: &Path) -> Loaded {
    let mut out = Loaded::default();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .collect();
    files.sort();
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match load_file(&path) {
            Ok(m) => out.apps.push(m),
            Err(e) => out.bad.push((name, e)),
        }
    }
    out.apps.sort_by_key(|m| (crate::discover::order(&m.id), m.id.clone()));
    out
}

fn load_file(path: &Path) -> Result<Manifest, BadManifest> {
    let read = || BadManifest { code: "read", detail: String::new() };
    if std::fs::metadata(path).map_err(|_| read())?.len() > MAX_FILE {
        return Err(read());
    }
    let m = Manifest::parse(&std::fs::read_to_string(path).map_err(|_| read())?)?;
    // одно имя — один файл: иначе два манифеста спорили бы за один id
    if path.file_stem().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(&m.id)) {
        Ok(m)
    } else {
        Err(bad("name"))
    }
}
