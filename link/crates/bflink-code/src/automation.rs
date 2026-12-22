//! Автоматизация, системные интеграции и настройки:
//! - Keep awake (Windows `SetThreadExecutionState`)
//! - Настройки Code (`CodeSettings`) и обслуживание диска (`DiskUsage`, очистка scratch/worktree)
//! - Планировщик `/schedule` (cron + one-shot)
//! - Артефакты + установка HTML-артефакта как отдельного приложения Windows (`--app=...` + ярлык)
//! - Встроенный браузер (`launch.json`, headless Chrome/Edge screenshot + DOM + HTTP fallback, viewport, theme, cookies)
//! - Computer use (список окон, скриншот, клик, ввод текста с per-app политикой доступа)
//! - Remote Control (защищённый 256-битным токеном HTTP-сервер с мобильным веб-интерфейсом)

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::attachments::{decode_image_preview, DecodedImage};
use crate::session::{ArtifactRef, OutputStyle, PermissionMode};
use crate::util::{
    atomic_write, bfcode_home, clip_chars, configure_no_window, dir_size, new_id, new_token,
    now_unix, python_bin, run_cmd,
};

// --- Настройки Code и обслуживание ---

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeSettings {
    pub auto_archive_days: u64,
    pub branch_prefix: String,
    pub notify_on_done: bool,
    pub keep_awake_default: bool,
    pub remote_control_default: bool,
    pub remote_control_lan: bool,
    pub remote_control_port: u16,
    pub default_output_style: OutputStyle,
    pub default_permission_mode: PermissionMode,
    pub include_claude_files: bool,
    pub compact_threshold_chars: usize,
    pub custom_status_line: String,
    pub accent_override_hex: String,
    pub browser_cdp_port: u16,
    pub allow_remote_providers: bool,
    /// Подбирать скилл к задаче по ключевым словам, если пользователь не выбрал его сам.
    pub auto_skills: bool,
}

impl Default for CodeSettings {
    fn default() -> Self {
        Self {
            auto_archive_days: 30,
            branch_prefix: "bfcode/".into(),
            notify_on_done: true,
            keep_awake_default: false,
            remote_control_default: false,
            remote_control_lan: false,
            remote_control_port: 47890,
            default_output_style: OutputStyle::Explanatory,
            default_permission_mode: PermissionMode::Ask,
            include_claude_files: true,
            compact_threshold_chars: 28_000,
            custom_status_line: String::new(),
            accent_override_hex: String::new(),
            browser_cdp_port: 9222,
            allow_remote_providers: false,
            auto_skills: true,
        }
    }
}

impl CodeSettings {
    fn path() -> PathBuf {
        bfcode_home().join("settings.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&Self::path(), &data).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiskUsage {
    pub sessions_bytes: u64,
    pub scratch_bytes: u64,
    pub worktrees_bytes: u64,
    pub artifacts_bytes: u64,
    pub browser_bytes: u64,
    pub checkpoints_bytes: u64,
}

impl DiskUsage {
    pub fn total(&self) -> u64 {
        self.sessions_bytes
            + self.scratch_bytes
            + self.worktrees_bytes
            + self.artifacts_bytes
            + self.browser_bytes
            + self.checkpoints_bytes
    }
}

pub fn disk_usage() -> DiskUsage {
    let h = bfcode_home();
    DiskUsage {
        sessions_bytes: dir_size(&h.join("sessions")),
        scratch_bytes: dir_size(&h.join("scratch")),
        worktrees_bytes: dir_size(&h.join("worktrees")),
        artifacts_bytes: dir_size(&h.join("artifacts")),
        browser_bytes: dir_size(&h.join("browser-profile")),
        checkpoints_bytes: dir_size(&h.join("checkpoints")),
    }
}

pub fn cleanup_orphan_scratch(active_ids: &[String]) -> usize {
    let dir = bfcode_home().join("scratch");
    let Ok(rd) = fs::read_dir(&dir) else { return 0 };
    let mut removed = 0;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !active_ids.iter().any(|id| id == &name) && entry.path().is_dir() {
            if fs::remove_dir_all(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

// --- Keep awake ---

pub fn set_keep_awake(active: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
        };
        let flags = if active {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        unsafe {
            SetThreadExecutionState(flags);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = active;
    }
}

// --- Расписания (/schedule) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleJob {
    pub id: String,
    pub name: String,
    pub prompt: String,
    /// Если задан — cron-выражение `мин час день мес дн_нед` (например `0 9 * * *`).
    #[serde(default)]
    pub cron: String,
    /// Для разовых задач: Unix-время запуска (0 — не задано).
    #[serde(default)]
    pub run_at_unix: u64,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub last_run: u64,
    #[serde(default)]
    pub last_minute_key: u64,
    #[serde(default)]
    pub runs: u64,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleStore {
    #[serde(default)]
    pub jobs: Vec<ScheduleJob>,
}

impl ScheduleStore {
    fn path() -> PathBuf {
        bfcode_home().join("schedules.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&Self::path(), &data).map_err(|e| e.to_string())
    }

    /// Проверяет, какие задачи должны запуститься прямо сейчас (UTC).
    pub fn take_due(&mut self, now_secs: u64) -> Vec<ScheduleJob> {
        let min_key = now_secs / 60;
        let mut due = Vec::new();
        for job in &mut self.jobs {
            if !job.enabled {
                continue;
            }
            if job.run_at_unix > 0 && now_secs >= job.run_at_unix {
                job.enabled = false;
                job.last_run = now_secs;
                job.runs += 1;
                due.push(job.clone());
                continue;
            }
            if !job.cron.trim().is_empty() && job.last_minute_key != min_key && cron_matches(&job.cron, now_secs) {
                job.last_minute_key = min_key;
                job.last_run = now_secs;
                job.runs += 1;
                due.push(job.clone());
            }
        }
        if !due.is_empty() {
            let _ = self.save();
        }
        due
    }
}

/// Простой 5-полевой cron-парсер (UTC): `мин час день месяц день_недели(0=вс)`.
pub fn cron_matches(expr: &str, unix_secs: u64) -> bool {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return false;
    }
    let rem = unix_secs % 86_400;
    let minute = (rem / 60) % 60;
    let hour = rem / 3600;
    let days = (unix_secs / 86_400) as i64;
    let dow = ((days + 4).rem_euclid(7)) as u64; // 1970-01-01 = Чт (4)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dom = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    field_match(parts[0], minute, 0, 59)
        && field_match(parts[1], hour, 0, 23)
        && field_match(parts[2], dom, 1, 31)
        && field_match(parts[3], month, 1, 12)
        && field_match(parts[4], dow, 0, 6)
}

fn field_match(field: &str, val: u64, min: u64, max: u64) -> bool {
    if field == "*" {
        return true;
    }
    for part in field.split(',') {
        let part = part.trim();
        let (range, step) = if let Some((r, st)) = part.split_once('/') {
            let Ok(step) = st.parse::<u64>() else { return false };
            if step == 0 {
                return false;
            }
            (r, step)
        } else {
            (part, 1)
        };
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            let (Ok(a), Ok(b)) = (a.parse::<u64>(), b.parse::<u64>()) else {
                return false;
            };
            (a, b)
        } else {
            let Ok(n) = range.parse::<u64>() else { return false };
            (n, n)
        };
        if val >= lo && val <= hi && (val - lo) % step == 0 {
            return true;
        }
    }
    false
}

// --- Артефакты и установка как приложения Windows ---

pub fn save_artifact(session_id: &str, title: &str, ext: &str, content: &str) -> Result<ArtifactRef, String> {
    // расширение присылает модель, а оно становится частью пути
    let safe_ext: String = ext.chars().filter(char::is_ascii_alphanumeric).take(12).collect::<String>().to_ascii_lowercase();
    let safe_ext = if safe_ext.is_empty() { "html" } else { &safe_ext };
    let dir = bfcode_home().join("artifacts").join(session_id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let id = new_id("art");
    let slug: String = title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect();
    let file = dir.join(format!("{}-{}.{}", if slug.is_empty() { "artifact" } else { &slug }, &id[id.len().saturating_sub(5)..], safe_ext));
    atomic_write(&file, content.as_bytes()).map_err(|e| e.to_string())?;
    let kind = match safe_ext {
        "html" | "htm" => "html",
        "md" | "markdown" => "markdown",
        "svg" => "svg",
        "docx" | "pdf" | "pptx" => "document",
        "csv" | "xlsx" => "spreadsheet",
        "zip" | "tar" => "archive",
        _ => "other",
    };
    Ok(ArtifactRef {
        id,
        title: title.into(),
        path: file.to_string_lossy().into_owned(),
        kind: kind.into(),
        private: true,
        created_at: now_unix(),
        installed_shortcut: None,
    })
}

/// Устанавливает HTML-артефакт как отдельное окно-приложение Windows (Edge/Chrome `--app=` + ярлык на рабочем столе).
pub fn install_artifact_as_app(art: &ArtifactRef) -> Result<String, String> {
    let browser = find_chromium().ok_or(bflink_i18n::tr("Не найден Chrome или Microsoft Edge для режима приложения"))?;
    let app_dir = bfcode_home().join("installed-apps");
    fs::create_dir_all(&app_dir).map_err(|e| e.to_string())?;
    let safe: String = art
        .title
        .chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { '_' })
        .take(40)
        .collect();
    let safe = safe.trim().replace(' ', "_");
    let safe = if safe.is_empty() { "BFCode_Artifact".into() } else { safe };
    let url = format!("file:///{}", art.path.replace('\\', "/"));
    let cmd_file = app_dir.join(format!("{safe}.cmd"));
    let bat = format!(
        "@echo off\r\nstart \"\" \"{}\" --app=\"{url}\" --window-size=1200,820\r\n",
        browser.display()
    );
    fs::write(&cmd_file, bat.as_bytes()).map_err(|e| e.to_string())?;
    let desktop = std::env::var_os("USERPROFILE")
        .map(|h| PathBuf::from(h).join("Desktop"))
        .unwrap_or_else(|| app_dir.clone());
    let lnk = desktop.join(format!("{safe}.lnk"));
    let ps = format!(
        "$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut('{}'); $s.TargetPath = '{}'; $s.Description = 'BFCode Artifact'; $s.Save()",
        lnk.to_string_lossy().replace('\'', "''"),
        cmd_file.to_string_lossy().replace('\'', "''"),
    );
    let out = run_cmd(
        "powershell",
        &["-NoProfile".into(), "-Command".into(), ps],
        None,
        None,
        Duration::from_secs(15),
        None,
    )?;
    if out.success() && lnk.exists() {
        Ok(lnk.to_string_lossy().into_owned())
    } else {
        Ok(cmd_file.to_string_lossy().into_owned())
    }
}

/// Открывает файл или URL в системном приложении / браузере.
pub fn open_external(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show: i32,
            ) -> isize;
        }
        const SW_SHOWNORMAL: i32 = 1;
        // нулевой символ оборвал бы строку, и открылось бы не то, что показано человеку
        if target.trim().is_empty() || target.contains('\0') {
            return Err(bflink_i18n::trs(format!("Не удалось открыть {target}")));
        }
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (verb, file) = (wide("open"), wide(target));
        let null = std::ptr::null();
        // Не через `cmd /C start`: в имени файла и в адресе бывает `&`, а для cmd это новая команда.
        // SAFETY: строки оканчиваются нулём и живут до конца вызова, остальные указатели нулевые.
        let code = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), null, null, SW_SHOWNORMAL) };
        // больше 32 — успех, остальное — код ошибки
        if code > 32 {
            Ok(())
        } else {
            Err(bflink_i18n::trs(format!("Не удалось открыть {target}")))
        }
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

// --- Встроенный браузер ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viewport {
    Desktop,
    Tablet,
    Mobile,
}

impl Viewport {
    pub fn size(self) -> (u32, u32) {
        match self {
            Viewport::Desktop => (1280, 800),
            Viewport::Tablet => (768, 1024),
            Viewport::Mobile => (390, 844),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Viewport::Desktop => "Desktop",
            Viewport::Tablet => "Tablet",
            Viewport::Mobile => "Mobile",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchTarget {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub url: String,
}

/// Загружает конфигурации dev-серверов из `.bfcode/launch.json` или `.claude/launch.json`.
pub fn load_launch_targets(project_root: &Path) -> Vec<LaunchTarget> {
    for rel in [".bfcode/launch.json", ".claude/launch.json"] {
        let p = project_root.join(rel);
        let Ok(raw) = fs::read_to_string(&p) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
        if let Some(arr) = v["configurations"].as_array() {
            let mut out = Vec::new();
            for item in arr {
                let Some(name) = item["name"].as_str() else { continue };
                let command = item["runtimeExecutable"]
                    .as_str()
                    .or_else(|| item["command"].as_str())
                    .unwrap_or("")
                    .to_string();
                let args = item["runtimeArgs"]
                    .as_array()
                    .or_else(|| item["args"].as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let port = item["port"].as_u64().unwrap_or(0) as u16;
                let url = item["url"].as_str().map(str::to_string).unwrap_or_else(|| {
                    if port > 0 {
                        format!("http://127.0.0.1:{port}")
                    } else {
                        String::new()
                    }
                });
                out.push(LaunchTarget {
                    name: name.into(),
                    command,
                    args,
                    port,
                    url,
                });
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    Vec::new()
}

pub fn find_chromium() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

#[derive(Debug, Clone)]
pub struct BrowserSnapshot {
    pub url: String,
    pub title: String,
    pub dom_text: String,
    pub console_log: String,
    pub network_log: String,
    pub screenshot: Option<DecodedImage>,
    pub captured_at: u64,
}

/// Загружает страницу в headless Chrome/Edge с сохранением профиля, эмуляцией viewport и темы,
/// делает живой скриншот и читает DOM. При отсутствии браузера — HTTP fetch fallback.
pub fn capture_browser(url: &str, viewport: Viewport, dark_mode: bool) -> Result<BrowserSnapshot, String> {
    capture_page(url, viewport, dark_mode, false)
}

/// Просмотр для человека: адрес или HTML-файл. Файл не открывается как `file://`, иначе страница
/// подгрузила бы любые файлы этого ПК; ей видна только папка сессии или, если страница лежит в
/// другом месте, её собственная папка.
pub fn capture_preview(work_dir: &Path, url: &str, viewport: Viewport, dark_mode: bool) -> Result<BrowserSnapshot, String> {
    let url = url.trim();
    let Some((root, page)) = local_page(work_dir, url) else { return capture_browser(url, viewport, dark_mode) };
    let served = crate::pages::Page::open(&root, &page, true)?;
    let mut snap = capture_browser(&served.url, viewport, dark_mode)?;
    for text in [&mut snap.url, &mut snap.console_log, &mut snap.network_log] {
        *text = text.replace(&served.url, url);
    }
    Ok(snap)
}

/// Файл, который назвали путём (от папки сессии или полным) или адресом `file:///`, и папка для него.
pub(crate) fn local_page(work_dir: &Path, url: &str) -> Option<(PathBuf, PathBuf)> {
    let name = match url.strip_prefix("file:///") {
        Some(rest) => crate::pages::percent_decode(rest.split(['?', '#']).next()?)?,
        None => url.to_string(),
    };
    // с пустым именем это была бы сама папка, а `join` полного пути даёт этот путь
    let page = fs::canonicalize(work_dir.join(&name)).ok().filter(|p| p.is_file())?;
    let work = fs::canonicalize(work_dir).ok().filter(|w| page.starts_with(w));
    let root = work.or_else(|| page.parent().map(Path::to_path_buf))?;
    Some((crate::plain(&root), crate::plain(&page)))
}

/// То же, но странице доступны только этот ПК и узел, с которого она открыта: так открываются
/// страницы, о которых человека не спрашивали.
pub fn capture_browser_offline(url: &str, viewport: Viewport, dark_mode: bool) -> Result<BrowserSnapshot, String> {
    capture_page(url, viewport, dark_mode, true)
}

/// Общие ключи браузера. `offline` закрывает странице остальную сеть: картинка или скрипт с
/// чужого сервера унесли бы в адресе запроса текст проекта.
fn browser_args(profile: &Path, url: &str, offline: bool) -> Vec<String> {
    let mut args = vec![
        "--headless=new".into(),
        "--disable-gpu".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        format!("--user-data-dir={}", profile.display()),
    ];
    if offline {
        let mut rules = String::from("MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1");
        let host = crate::tools::url_host(url);
        // запятая и пробел в имени узла добавили бы свои правила
        if !url.starts_with("file:") && !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')) {
            rules.push_str(&format!(", EXCLUDE {host}"));
        }
        args.push(format!("--host-resolver-rules={rules}"));
        // системный прокси сам нашёл бы любой адрес
        args.push("--no-proxy-server".into());
    }
    args
}

fn capture_page(url: &str, viewport: Viewport, dark_mode: bool, offline: bool) -> Result<BrowserSnapshot, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err(bflink_i18n::tr("Укажите URL или путь к HTML-файлу").into());
    }
    let normalized_url = if Path::new(url).is_file() {
        format!("file:///{}", url.replace('\\', "/"))
    } else if !url.contains("://") {
        format!("http://{url}")
    } else {
        url.to_string()
    };
    // адрес идёт последним аргументом: с дефисом впереди он стал бы ключом браузера
    if normalized_url.starts_with('-') {
        return Err(bflink_i18n::tr("Укажите URL или путь к HTML-файлу").into());
    }
    let mut console_log = Vec::new();
    let mut network_log = Vec::new();
    let (w, h) = viewport.size();

    if let Some(browser) = find_chromium() {
        let profile = bfcode_home().join("browser-profile");
        let _ = fs::create_dir_all(&profile);
        let tmp_png = bfcode_home().join("browser_shot.png");
        let _ = fs::remove_file(&tmp_png);
        let common = browser_args(&profile, &normalized_url, offline);
        let mut args = common.clone();
        args.extend([format!("--window-size={w},{h}"), format!("--screenshot={}", tmp_png.display())]);
        if dark_mode {
            args.push("--force-dark-mode".into());
        }
        args.push(normalized_url.clone());
        let shot_out = run_cmd(
            &browser.to_string_lossy(),
            &args,
            None,
            None,
            Duration::from_secs(25),
            None,
        )?;
        console_log.push(format!("browser: {} (exit={})", browser.display(), shot_out.code));
        if !shot_out.stderr.trim().is_empty() {
            console_log.push(clip_chars(shot_out.stderr.trim(), 1500).to_string());
        }
        let screenshot = if tmp_png.is_file() {
            decode_image_preview(&tmp_png, 1280).ok()
        } else {
            None
        };
        let mut dom_args = common;
        dom_args.extend(["--dump-dom".into(), normalized_url.clone()]);
        let dom_out = run_cmd(
            &browser.to_string_lossy(),
            &dom_args,
            None,
            None,
            Duration::from_secs(20),
            None,
        )
        .ok();
        let raw_dom = dom_out.map(|o| o.stdout).unwrap_or_default();
        let title = extract_html_title(&raw_dom);
        let dom_text = clip_chars(&raw_dom, 16_000).to_string();
        network_log.push(bflink_i18n::trs(format!("GET {normalized_url} (dom={} байт, shot={})", raw_dom.len(), screenshot.is_some())));
        return Ok(BrowserSnapshot {
            url: normalized_url,
            title,
            dom_text,
            console_log: console_log.join("\n"),
            network_log: network_log.join("\n"),
            screenshot,
            captured_at: now_unix(),
        });
    }

    // Fallback без установленного Chrome/Edge: прямой HTTP GET или чтение файла.
    if normalized_url.starts_with("file:///") {
        let path = normalized_url.trim_start_matches("file:///");
        let html = fs::read_to_string(path).map_err(|e| e.to_string())?;
        return Ok(BrowserSnapshot {
            url: normalized_url,
            title: extract_html_title(&html),
            dom_text: clip_chars(&html, 16_000).to_string(),
            console_log: bflink_i18n::tr("Chromium не найден — показано содержимое файла.").into(),
            network_log: "LOCAL FILE".into(),
            screenshot: None,
            captured_at: now_unix(),
        });
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        // перенаправление увело бы запрос на чужой сервер
        .max_redirects(if offline { 0 } else { 10 })
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into();
    let mut resp = agent.get(&normalized_url).call().map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    Ok(BrowserSnapshot {
        url: normalized_url.clone(),
        title: extract_html_title(&body),
        dom_text: clip_chars(&body, 16_000).to_string(),
        console_log: bflink_i18n::tr("Chromium не найден — показан HTTP-ответ.").into(),
        network_log: bflink_i18n::trs(format!("GET {normalized_url} -> HTTP {status} ({} байт)", body.len())),
        screenshot: None,
        captured_at: now_unix(),
    })
}

fn extract_html_title(html: &str) -> String {
    let low = html.to_ascii_lowercase();
    if let Some(a) = low.find("<title") {
        if let Some(gt) = low[a..].find('>') {
            let start = a + gt + 1;
            if let Some(end) = low[start..].find("</title>") {
                return html[start..start + end].trim().to_string();
            }
        }
    }
    String::new()
}

pub fn cookies_path() -> PathBuf {
    bfcode_home().join("browser-profile").join("imported_cookies.txt")
}

// --- Computer use (управление нативными окнами с per-app уровнями доступа) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppAccessLevel {
    #[default]
    Denied,
    ReadOnly,
    ClickOnly,
    Full,
}

impl AppAccessLevel {
    pub const ALL: [AppAccessLevel; 4] = [
        AppAccessLevel::Denied,
        AppAccessLevel::ReadOnly,
        AppAccessLevel::ClickOnly,
        AppAccessLevel::Full,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AppAccessLevel::Denied => bflink_i18n::tr("Запрещено"),
            AppAccessLevel::ReadOnly => bflink_i18n::tr("Только чтение"),
            AppAccessLevel::ClickOnly => bflink_i18n::tr("Только клики"),
            AppAccessLevel::Full => bflink_i18n::tr("Полный доступ"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerPolicy {
    pub rules: BTreeMap<String, AppAccessLevel>,
}

impl Default for ComputerPolicy {
    fn default() -> Self {
        let mut rules = BTreeMap::new();
        for app in ["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe"] {
            rules.insert(app.into(), AppAccessLevel::ReadOnly);
        }
        for app in ["windowsterminal.exe", "powershell.exe", "cmd.exe", "code.exe", "cursor.exe"] {
            rules.insert(app.into(), AppAccessLevel::ClickOnly);
        }
        Self { rules }
    }
}

impl ComputerPolicy {
    fn path() -> PathBuf {
        bfcode_home().join("computer_policy.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&Self::path(), &data).map_err(|e| e.to_string())
    }

    pub fn access_for(&self, process_name: &str) -> AppAccessLevel {
        let low = process_name.to_ascii_lowercase();
        self.rules.get(&low).copied().unwrap_or(AppAccessLevel::ReadOnly)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub title: String,
    pub process: String,
    pub pid: u32,
}

pub fn list_windows() -> Result<Vec<WindowInfo>, String> {
    let ps = "Get-Process | Where-Object { $_.MainWindowTitle -ne '' } | Select-Object @{n='title';e={$_.MainWindowTitle}},@{n='process';e={$_.ProcessName + '.exe'}},@{n='pid';e={$_.Id}} | ConvertTo-Json -Compress";
    let out = run_cmd(
        "powershell",
        &["-NoProfile".into(), "-Command".into(), ps.into()],
        None,
        None,
        Duration::from_secs(10),
        None,
    )?;
    if !out.success() {
        return Err(out.combined());
    }
    let raw = out.stdout.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let v: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let arr = match v {
        Value::Array(a) => a,
        obj @ Value::Object(_) => vec![obj],
        _ => Vec::new(),
    };
    Ok(arr
        .into_iter()
        .filter_map(|item| {
            Some(WindowInfo {
                title: item["title"].as_str()?.to_string(),
                process: item["process"].as_str().unwrap_or("").to_string(),
                pid: item["pid"].as_u64().unwrap_or(0) as u32,
            })
        })
        .collect())
}

pub fn capture_screen(dst_png: &Path) -> Result<(), String> {
    if let Some(parent) = dst_png.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let script = "import sys; from PIL import ImageGrab; ImageGrab.grab().save(sys.argv[1], 'PNG')";
    let out = run_cmd(
        &python_bin(),
        &["-c".into(), script.into(), dst_png.to_string_lossy().into_owned()],
        None,
        None,
        Duration::from_secs(15),
        None,
    )?;
    if out.success() {
        Ok(())
    } else {
        Err(bflink_i18n::trs(format!("Скриншот экрана: {}", out.combined().trim())))
    }
}

pub fn computer_click(x: i32, y: i32, process: &str, policy: &ComputerPolicy) -> Result<String, String> {
    match policy.access_for(process) {
        AppAccessLevel::Denied | AppAccessLevel::ReadOnly => {
            return Err(bflink_i18n::trs(format!("Политика запрещает клики для {process}")));
        }
        AppAccessLevel::ClickOnly | AppAccessLevel::Full => {}
    }
    let ps = format!(
        "Add-Type -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool SetCursorPos(int X, int Y); [DllImport(\"user32.dll\")] public static extern void mouse_event(int f, int dx, int dy, int d, int e);' -Name Win -Namespace U; [U.Win]::SetCursorPos({x}, {y}); [U.Win]::mouse_event(2,0,0,0,0); [U.Win]::mouse_event(4,0,0,0,0);"
    );
    let out = run_cmd(
        "powershell",
        &["-NoProfile".into(), "-Command".into(), ps],
        None,
        None,
        Duration::from_secs(10),
        None,
    )?;
    if out.success() {
        Ok(bflink_i18n::trs(format!("Клик ({x}, {y}) выполнен")))
    } else {
        Err(out.combined())
    }
}

pub fn computer_type(text: &str, process: &str, policy: &ComputerPolicy) -> Result<String, String> {
    if policy.access_for(process) != AppAccessLevel::Full {
        return Err(bflink_i18n::trs(format!("Для ввода текста нужен «Полный доступ» для {process}")));
    }
    let escaped = text.replace('\'', "''");
    let ps = format!(
        "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait('{escaped}')"
    );
    let out = run_cmd(
        "powershell",
        &["-NoProfile".into(), "-Command".into(), ps],
        None,
        None,
        Duration::from_secs(10),
        None,
    )?;
    if out.success() {
        Ok(bflink_i18n::trs(format!("Введено {} символов", text.chars().count())))
    } else {
        Err(out.combined())
    }
}

// --- Remote Control (HTTP-сервер для телефона с крипто-токеном) ---

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteSnapshot {
    pub active_session_id: String,
    pub sessions: Vec<RemoteSessionSummary>,
    pub transcript: Vec<RemoteMsg>,
    pub pending_approval: Option<String>,
    pub permission_mode: String,
    pub busy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionSummary {
    pub id: String,
    pub title: String,
    pub group: String,
    pub busy: bool,
    pub unread: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteMsg {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum RemoteCommand {
    SelectSession(String),
    SendPrompt(String),
    /// `shown` — текст запроса, который видел человек: пока он нажимал, запрос мог смениться.
    Approve { yes: bool, shown: String },
    Stop,
    SetPermission(String),
}

pub struct RemoteControlServer {
    pub port: u16,
    pub bind_ip: String,
    pub token: String,
    stop: Arc<AtomicBool>,
    pub snapshot: Arc<Mutex<RemoteSnapshot>>,
    pub commands: Arc<Mutex<Vec<RemoteCommand>>>,
}

impl RemoteControlServer {
    pub fn start(port: u16, lan: bool, token: String) -> Result<Self, String> {
        let token = if token.trim().len() >= 16 {
            token
        } else {
            new_token()
        };
        let bind_ip = if lan { "0.0.0.0".to_string() } else { "127.0.0.1".to_string() };
        let listener = TcpListener::bind((bind_ip.as_str(), port))
            .or_else(|_| TcpListener::bind((bind_ip.as_str(), 0)))
            .map_err(|e| bflink_i18n::trs(format!("Не удалось запустить Remote Control: {e}")))?;
        let actual_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(RemoteSnapshot::default()));
        let commands = Arc::new(Mutex::new(Vec::new()));

        let s_stop = stop.clone();
        let s_tok = token.clone();
        let s_snap = snapshot.clone();
        let s_cmds = commands.clone();
        std::thread::spawn(move || {
            while !s_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = handle_remote_conn(stream, &s_tok, &s_snap, &s_cmds);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            port: actual_port,
            bind_ip,
            token,
            stop,
            snapshot,
            commands,
        })
    }

    pub fn url(&self, display_ip: &str) -> String {
        let host = if display_ip.is_empty() { "127.0.0.1" } else { display_ip };
        format!("http://{host}:{}/?token={}", self.port, self.token)
    }

    pub fn drain_commands(&self) -> Vec<RemoteCommand> {
        self.commands
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for RemoteControlServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_remote_conn(
    mut stream: TcpStream,
    expected_token: &str,
    snapshot: &Mutex<RemoteSnapshot>,
    commands: &Mutex<Vec<RemoteCommand>>,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let (path, query) = raw_path.split_once('?').unwrap_or((raw_path, ""));
    let mut content_len = 0usize;
    let mut header_token = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let low = line.to_ascii_lowercase();
        if let Some(v) = low.strip_prefix("content-length:") {
            content_len = v.trim().parse().unwrap_or(0).min(64 * 1024);
        } else if let Some(v) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("x-bfcode-token")) {
            header_token = v.1.trim().to_string();
        }
    }
    let query_token = query
        .split('&')
        .find_map(|p| p.strip_prefix("token="))
        .unwrap_or("");
    let provided = if !header_token.is_empty() {
        header_token.as_str()
    } else {
        query_token
    };
    if provided != expected_token {
        return write_http(&mut stream, "401 Unauthorized", "text/plain; charset=utf-8", "Unauthorized");
    }
    if method == "GET" && path == "/" {
        let html = REMOTE_HTML.replace("__TOKEN__", expected_token);
        return write_http(&mut stream, "200 OK", "text/html; charset=utf-8", &html);
    }
    if method == "GET" && path == "/api/state" {
        let body = snapshot
            .lock()
            .map(|s| serde_json::to_string(&*s).unwrap_or_else(|_| "{}".into()))
            .unwrap_or_else(|_| "{}".into());
        return write_http(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
    }
    if method == "POST" && path == "/api/cmd" {
        let mut body_bytes = vec![0u8; content_len];
        if content_len > 0 {
            let _ = reader.read_exact(&mut body_bytes);
        }
        let v: Value = serde_json::from_slice(&body_bytes).unwrap_or_default();
        let cmd = match v["type"].as_str().unwrap_or("") {
            "select" => v["id"].as_str().map(|id| RemoteCommand::SelectSession(id.into())),
            "prompt" => v["text"].as_str().map(|t| RemoteCommand::SendPrompt(t.into())),
            "approve" => Some(RemoteCommand::Approve {
                yes: v["yes"].as_bool().unwrap_or(false),
                shown: v["shown"].as_str().unwrap_or("").into(),
            }),
            "stop" => Some(RemoteCommand::Stop),
            "permission" => v["mode"].as_str().map(|m| RemoteCommand::SetPermission(m.into())),
            _ => None,
        };
        if let Some(c) = cmd {
            if let Ok(mut q) = commands.lock() {
                q.push(c);
            }
            return write_http(&mut stream, "200 OK", "application/json", "{\"ok\":true}");
        }
        return write_http(&mut stream, "400 Bad Request", "application/json", "{\"ok\":false}");
    }
    write_http(&mut stream, "404 Not Found", "text/plain", "Not found")
}

fn write_http(stream: &mut TcpStream, status: &str, ctype: &str, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())
}

const REMOTE_HTML: &str = r#"<!doctype html>
<html lang="ru"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>BFCode Remote Control</title>
<style>
*{box-sizing:border-box}body{margin:0;background:#07070d;color:#ecedf8;font-family:system-ui,-apple-system,sans-serif;display:flex;flex-direction:column;height:100vh}
header{padding:10px 12px;background:#0d0e18;border-bottom:1px solid #1e2139;display:flex;gap:8px;align-items:center}
header select,header button{background:#13152a;color:#ecedf8;border:1px solid #2c3050;border-radius:8px;padding:6px 8px}
#msgs{flex:1;overflow:auto;padding:12px;display:flex;flex-direction:column;gap:8px}
.m{padding:10px;border-radius:10px;background:#0d0e18;border:1px solid #1e2139;white-space:pre-wrap;font-size:14px}
.User{border-left:3px solid #f97316}.Assistant{border-left:3px solid #22d3ee}.Error{border-left:3px solid #f87171}
#ask{display:none;background:#1b1e36;padding:10px;border-top:1px solid #f97316}
#ask pre{max-height:140px;overflow:auto;font-size:12px;background:#090a14;padding:8px;border-radius:6px}
footer{padding:10px;background:#0d0e18;border-top:1px solid #1e2139;display:flex;gap:8px}
textarea{flex:1;background:#090a14;color:#ecedf8;border:1px solid #2c3050;border-radius:8px;padding:8px;min-height:44px}
button.primary{background:#f97316;color:#1a0b02;border:none;font-weight:600;border-radius:8px;padding:8px 14px}
button.danger{background:#f87171;color:#1a0505;border:none;border-radius:8px;padding:8px 12px}
</style></head><body>
<header>
  <strong style="color:#f97316">BFCode</strong>
  <select id="sess" style="flex:1"></select>
  <select id="perm"><option>Ask</option><option>AutoEdit</option><option>Plan</option><option>Auto</option></select>
</header>
<div id="msgs"></div>
<div id="ask"><div id="askt"></div><pre id="askd"></pre><button class="primary" onclick="cmd({type:'approve',yes:true,shown:askShown})">Применить</button> <button class="danger" onclick="cmd({type:'approve',yes:false,shown:askShown})">Отклонить</button></div>
<footer><textarea id="in" placeholder="Задача для BFCode..."></textarea><button class="primary" onclick="send()">Пуск</button><button class="danger" onclick="cmd({type:'stop'})">Стоп</button></footer>
<script>
const T="__TOKEN__";
const H={"Content-Type":"application/json","X-BFCode-Token":T};
async function cmd(o){await fetch("/api/cmd",{method:"POST",headers:H,body:JSON.stringify(o)});setTimeout(poll,150);}
function send(){const t=document.getElementById("in").value.trim();if(!t)return;document.getElementById("in").value="";cmd({type:"prompt",text:t});}
document.getElementById("sess").onchange=e=>cmd({type:"select",id:e.target.value});
document.getElementById("perm").onchange=e=>cmd({type:"permission",mode:e.target.value});
let askShown="";
async function poll(){
  try{
    const r=await fetch("/api/state",{headers:H});const s=await r.json();
    const sel=document.getElementById("sess");
    sel.innerHTML=s.sessions.map(x=>`<option value="${x.id}" ${x.id===s.active_session_id?"selected":""}>${x.busy?"● ":""}${x.title}</option>`).join("");
    document.getElementById("perm").value=s.permission_mode;
    document.getElementById("msgs").innerHTML=s.transcript.map(m=>`<div class="m ${m.kind}">${m.text.replace(/</g,"&lt;")}</div>`).join("");
    const ask=document.getElementById("ask");
    askShown=s.pending_approval||"";
    if(s.pending_approval){ask.style.display="block";document.getElementById("askd").textContent=s.pending_approval;}else{ask.style.display="none";}
  }catch(e){}
}
poll();setInterval(poll,1500);
</script></body></html>"#;

/// Вспомогательный процесс dev-сервера из `launch.json`.
pub struct RunningLaunch {
    pub target: LaunchTarget,
    child: Child,
}

impl RunningLaunch {
    pub fn start(target: LaunchTarget, cwd: &Path) -> Result<Self, String> {
        if target.command.trim().is_empty() {
            return Err(bflink_i18n::tr("В launch.json не указана команда запуска").into());
        }
        let mut cmd = Command::new(&target.command);
        cmd.args(&target.args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_no_window(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| bflink_i18n::trs(format!("Не удалось запустить {}: {e}", target.command)))?;
        Ok(Self { target, child })
    }

    pub fn stop(&mut self) {
        let _ = crate::util::kill_process_tree(&mut self.child);
    }
}

impl Drop for RunningLaunch {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Убеждается, что JSON-файл `bfcode/launch.json` шаблон существует по запросу.
pub fn write_launch_template(project_root: &Path) -> Result<PathBuf, String> {
    let p = project_root.join(".bfcode").join("launch.json");
    if p.exists() {
        return Ok(p);
    }
    let tpl = json!({
        "configurations": [
            {
                "name": "Static HTML preview",
                "command": "python",
                "args": ["-m", "http.server", "8000"],
                "port": 8000,
                "url": "http://127.0.0.1:8000"
            }
        ]
    });
    atomic_write(&p, serde_json::to_string_pretty(&tpl).unwrap_or_default().as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_page_reaches_only_this_pc_and_its_own_host() {
        let rules = |url: &str| {
            let args = browser_args(Path::new("p"), url, true);
            assert!(args.contains(&"--no-proxy-server".to_string()));
            args.iter().find_map(|a| a.strip_prefix("--host-resolver-rules=")).unwrap().to_string()
        };
        let base = "MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1";
        assert_eq!(rules("file:///C:/p/x.html"), base);
        assert_eq!(rules("http://192.168.0.7:8000/a?b"), format!("{base}, EXCLUDE 192.168.0.7"));
        assert_eq!(rules("http://[::1]:80/"), format!("{base}, EXCLUDE ::1"));
        // имя узла не добавляет своих правил
        assert_eq!(rules("http://x, EXCLUDE *, EXCLUDE a.localhost/"), base);
        assert!(!browser_args(Path::new("p"), "http://a/", false).iter().any(|a| a.contains("resolver") || a.contains("proxy")));
        assert!(capture_browser("--x=http://a/", Viewport::Desktop, false).is_err());
    }

    #[test]
    fn previewed_file_sees_only_its_folder() {
        let (work, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir(work.path().join("сайт")).unwrap();
        fs::write(work.path().join("сайт/a b.html"), "x").unwrap();
        fs::write(other.path().join("b.html"), "x").unwrap();
        let real = |p: &Path| crate::plain(&fs::canonicalize(p).unwrap());
        let full = work.path().join("сайт").join("a b.html").to_string_lossy().into_owned();
        for url in ["сайт/a b.html".to_string(), full.clone(), format!("file:///{}", full.replace('\\', "/").replace(' ', "%20"))] {
            let (root, page) = local_page(work.path(), &url).unwrap_or_else(|| panic!("{url}"));
            assert_eq!((root, page), (real(work.path()), real(Path::new(&full))), "{url}");
        }
        let far = other.path().join("b.html");
        assert_eq!(local_page(work.path(), &far.to_string_lossy()), Some((real(other.path()), real(&far))));
        for url in ["http://127.0.0.1:8000", "example.com", "", ".", "нет.html"] {
            assert_eq!(local_page(work.path(), url), None, "{url}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn external_open_does_not_run_commands_from_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("ran");
        // такого файла нет, поэтому открывать нечего; cmd выполнил бы часть после `&`
        let target = format!("{}&echo x>{}&.md", dir.path().join("нет").display(), mark.display());
        assert!(open_external(&target).is_err());
        assert!(open_external("").is_err());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!mark.exists());
    }
}
