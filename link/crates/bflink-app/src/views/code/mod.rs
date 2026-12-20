//! Вкладка BFCode — полноценная графическая оболочка (аналог Claude Code Desktop)
//! для кодинга, редактирования документов, написания текстов, работы с фото, картинками,
//! таблицами и архивами.

pub mod composer;
pub mod conversation;
pub mod extensions;
pub mod inspector;
pub mod sidebar;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bflink_code::agent::{run_agent_turn, AgentEvent, AgentOutcome, AgentTurnInput};
use bflink_code::attachments::{decode_image_preview, grab_clipboard_image, ingest_attachment};
use bflink_code::automation::{
    capture_browser, install_artifact_as_app, set_keep_awake, BrowserSnapshot, CodeSettings,
    ComputerPolicy, RemoteCommand, RemoteControlServer, RemoteMsg, RemoteSessionSummary,
    RunningLaunch, ScheduleStore, Viewport,
};
use bflink_code::extensibility::{McpRegistry, McpToolInfo};
use bflink_code::git_ops::{self, GitInfo, PrInfo};
use bflink_code::providers::{EnvPreset, EnvRegistry, SecretsStore};
use bflink_code::session::{
    EntryKind, LoopJob, PermissionMode, Session, SessionStore, SideSessionCard, WorkMode,
};
use bflink_code::util::{new_id, now_unix};
use bflink_engines::Health;
use eframe::egui::{self, Color32, Key, RichText, TextureHandle, Ui};

use crate::app::App;
use crate::theme;
use crate::widgets::{muted, primary};
use crate::worker::Msg;

/// Вопрос фонового потока: что подтвердить и куда ответить.
pub struct Ask {
    pub session_id: String,
    pub title: String,
    pub detail: String,
    pub answer: Sender<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockTab {
    Diff,
    Files,
    Terminal,
    Tasks,
    Browser,
    Git,
    Extensions,
    More,
}

#[derive(Default)]
pub struct StreamBuf {
    pub text: String,
    pub reasoning: String,
}

pub struct TerminalTab {
    pub id: usize,
    pub title: String,
    pub cmd_input: String,
    pub output: String,
    pub running: bool,
}

pub struct State {
    pub store: SessionStore,
    pub active_id: String,
    pub split_id: Option<String>,
    pub dock_tab: DockTab,
    pub show_inspector: bool,
    pub show_sidebar: bool,
    pub input: String,
    pub search_query: String,
    pub show_archived: bool,
    pub collapsed_groups: BTreeSet<String>,
    pub jump_to_entry: Option<usize>,
    pub note: String,

    // Потоковое выполнение агента по сессиям.
    pub busy_flags: HashMap<String, Arc<AtomicBool>>,
    pub streams: HashMap<String, StreamBuf>,
    pub ask: Option<Ask>,

    // Кеш миниатюр изображений.
    thumbs: HashMap<String, Option<TextureHandle>>,

    // Конфигурации и подсистемы.
    pub settings: CodeSettings,
    pub env: EnvRegistry,
    pub secrets: SecretsStore,
    pub mcp: McpRegistry,
    pub mcp_tools: BTreeMap<String, Vec<McpToolInfo>>,
    pub schedules: ScheduleStore,
    pub computer_policy: ComputerPolicy,
    pub remote_server: Option<RemoteControlServer>,
    last_tick: Instant,
    last_pr_check: Instant,
    keep_awake_active: bool,

    // Git / Diff / Files.
    pub git_info: GitInfo,
    pub git_diff_text: String,
    pub commit_msg: String,
    pub file_list: Vec<String>,
    pub file_filter: String,
    pub file_goto_line: String,
    pub file_target_line: Option<usize>,
    pub selected_file: Option<String>,
    pub file_editor: String,
    pub file_is_text: bool,

    // Терминалы.
    pub terminals: Vec<TerminalTab>,
    pub active_term_tab: usize,
    pub peer_msg_text: String,

    // Браузер.
    pub browser_url: String,
    pub browser_viewport: Viewport,
    pub browser_dark: bool,
    pub browser_subtab: usize,
    pub browser_busy: bool,
    pub browser_tex: Option<TextureHandle>,
    pub browser_dom: String,
    pub browser_console: String,
    pub browser_network: String,
    pub running_launch: Option<RunningLaunch>,

    // Формы добавления в инспекторе.
    pub new_mcp_name: String,
    pub new_mcp_cmd: String,
    pub mem_key: String,
    pub mem_val: String,
    pub new_ssh_label: String,
    pub new_ssh_host: String,
    pub new_ssh_user: String,
    pub new_sched_cron: String,
    pub new_sched_prompt: String,

    // Модальные окна.
    pub rename_modal: Option<(String, String, String)>, // (id, title, group)
    pub save_scratch_modal: Option<String>,
    pub bypass_confirm_for: Option<String>,
    pub worktree_modal: Option<(String, String)>,
    pub cloud_modal: Option<String>,
    pub chapter_modal: Option<(String, String)>,
    pub new_cloud_name: String,
    pub new_cloud_url: String,
    pub new_cloud_model: String,
    pub new_cloud_key: String,
    pub new_cloud_branch: String,
}

impl Default for State {
    fn default() -> Self {
        let mut settings = CodeSettings::load();
        let mut store = SessionStore::open_default();
        if settings.auto_archive_days > 0 {
            let _ = store.auto_archive(settings.auto_archive_days);
        }
        let active_id = if let Some(first) = store.sessions.iter().find(|s| !s.archived) {
            first.id.clone()
        } else {
            let mut s = Session::new(bflink_i18n::tr("Новая сессия"), None);
            s.output_style = settings.default_output_style;
            s.permission_mode = settings.default_permission_mode;
            s.keep_awake = settings.keep_awake_default;
            let id = s.id.clone();
            let _ = store.save_one(&s);
            store.sessions.push(s);
            id
        };
        let secrets = SecretsStore::load();
        let remote_server = if settings.remote_control_default {
            RemoteControlServer::start(
                settings.remote_control_port,
                settings.remote_control_lan,
                secrets.remote_control_token.clone(),
            )
            .ok()
        } else {
            None
        };
        let mut st = Self {
            store,
            active_id,
            split_id: None,
            dock_tab: DockTab::Diff,
            show_inspector: true,
            show_sidebar: true,
            input: String::new(),
            search_query: String::new(),
            show_archived: false,
            collapsed_groups: BTreeSet::new(),
            jump_to_entry: None,
            note: String::new(),
            busy_flags: HashMap::new(),
            streams: HashMap::new(),
            ask: None,
            thumbs: HashMap::new(),
            settings: std::mem::take(&mut settings),
            env: EnvRegistry::load(),
            secrets,
            mcp: McpRegistry::load(None),
            mcp_tools: BTreeMap::new(),
            schedules: ScheduleStore::load(),
            computer_policy: ComputerPolicy::load(),
            remote_server,
            last_tick: Instant::now(),
            last_pr_check: Instant::now(),
            keep_awake_active: false,
            git_info: GitInfo::default(),
            git_diff_text: String::new(),
            commit_msg: String::new(),
            file_list: Vec::new(),
            file_filter: String::new(),
            file_goto_line: String::new(),
            file_target_line: None,
            selected_file: None,
            file_editor: String::new(),
            file_is_text: false,
            terminals: vec![TerminalTab {
                id: 1,
                title: "PS #1".into(),
                cmd_input: String::new(),
                output: String::new(),
                running: false,
            }],
            active_term_tab: 0,
            peer_msg_text: String::new(),
            browser_url: "http://127.0.0.1:8000".into(),
            browser_viewport: Viewport::Desktop,
            browser_dark: true,
            browser_subtab: 0,
            browser_busy: false,
            browser_tex: None,
            browser_dom: String::new(),
            browser_console: String::new(),
            browser_network: String::new(),
            running_launch: None,
            new_mcp_name: String::new(),
            new_mcp_cmd: String::new(),
            mem_key: String::new(),
            mem_val: String::new(),
            new_ssh_label: String::new(),
            new_ssh_host: String::new(),
            new_ssh_user: String::new(),
            new_sched_cron: String::new(),
            new_sched_prompt: String::new(),
            rename_modal: None,
            save_scratch_modal: None,
            bypass_confirm_for: None,
            worktree_modal: None,
            cloud_modal: None,
            chapter_modal: None,
            new_cloud_name: String::new(),
            new_cloud_url: String::new(),
            new_cloud_model: String::new(),
            new_cloud_key: String::new(),
            new_cloud_branch: String::new(),
        };
        st.refresh_git();
        st
    }
}

impl State {
    pub fn is_busy(&self, id: &str) -> bool {
        self.busy_flags.contains_key(id)
    }

    pub fn any_busy(&self) -> bool {
        !self.busy_flags.is_empty()
    }

    pub fn active_working_dir(&self) -> PathBuf {
        self.store
            .get(&self.active_id)
            .map(Session::working_dir)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn new_session(&mut self, title: impl Into<String>, root_dir: Option<PathBuf>) -> String {
        let mut s = Session::new(title, root_dir);
        s.output_style = self.settings.default_output_style;
        s.permission_mode = self.settings.default_permission_mode;
        s.keep_awake = self.settings.keep_awake_default;
        let id = s.id.clone();
        let _ = self.store.save_one(&s);
        self.store.sessions.push(s);
        self.store.sort();
        self.active_id = id.clone();
        self.refresh_git();
        self.refresh_files();
        id
    }

    pub fn new_session_from_preset(&mut self, preset: &EnvPreset) {
        let root = (!preset.root_dir.trim().is_empty()).then(|| PathBuf::from(&preset.root_dir));
        let id = self.new_session(&preset.name, root);
        if let Some(s) = self.store.get_mut(&id) {
            s.preset_id = Some(preset.id.clone());
            s.work_mode = preset.work_mode.clone();
            s.provider_id = preset.provider_id.clone();
            s.model = preset.model.clone();
            s.effort = preset.effort;
            s.fast_mode = preset.fast_mode;
            s.output_style = preset.output_style;
            s.permission_mode = preset.permission_mode;
            s.temperature = preset.temperature;
        }
        let _ = self.store.save_by_id(&id);
    }

    pub fn select_session(&mut self, id: &str) {
        if self.store.get(id).is_some() {
            self.active_id = id.to_string();
            if let Some(s) = self.store.get_mut(id) {
                if s.unread {
                    s.unread = false;
                    let _ = self.store.save_by_id(id);
                }
            }
            self.refresh_git();
            self.refresh_files();
        }
    }

    pub fn delete_session(&mut self, id: &str) {
        if let Some(flag) = self.busy_flags.remove(id) {
            flag.store(true, Ordering::Relaxed);
        }
        self.store.delete(id);
        if self.split_id.as_deref() == Some(id) {
            self.split_id = None;
        }
        if self.active_id == id {
            if let Some(next) = self.store.sessions.iter().find(|s| !s.archived) {
                self.active_id = next.id.clone();
            } else {
                self.new_session(bflink_i18n::tr("Новая сессия"), None);
            }
        }
    }

    pub fn refresh_git(&mut self) {
        let dir = self.active_working_dir();
        self.git_info = git_ops::status(&dir);
        self.git_diff_text = if self.git_info.is_repo {
            git_ops::diff(&dir, false).unwrap_or_default()
        } else {
            String::new()
        };
        self.mcp = McpRegistry::load(Some(&dir));
    }

    pub fn refresh_files(&mut self) {
        let dir = self.active_working_dir();
        let mut out = Vec::new();
        walk_files(&dir, &dir, 0, &mut out);
        out.sort();
        self.file_list = out;
    }

    pub fn get_or_load_thumb(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        max_side: u32,
    ) -> Option<TextureHandle> {
        let key = format!("{}::{max_side}", path.display());
        if let Some(cached) = self.thumbs.get(&key) {
            return cached.clone();
        }
        let handle = decode_image_preview(path, max_side).ok().map(|img| {
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [img.width as usize, img.height as usize],
                &img.rgba,
            );
            ctx.load_texture(key.clone(), color, egui::TextureOptions::LINEAR)
        });
        if self.thumbs.len() > 80 {
            self.thumbs.clear();
        }
        self.thumbs.insert(key, handle.clone());
        handle
    }
}

fn walk_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 4 || out.len() >= 400 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !bflink_code::allowed(&name) || name == ".bfcode_attachments" {
            continue;
        }
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_files(root, &p, depth + 1, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
            if out.len() >= 400 {
                return;
            }
        }
    }
}

// --- Вычисление endpoint/модели ---

pub fn resolve_endpoint(app: &App, session: &Session) -> (String, bool) {
    // 1. Облачный / внешний профиль.
    if session.provider_id != "local" {
        if let Some(p) = app.code.env.providers.iter().find(|x| x.id == session.provider_id) {
            return (p.base_url.clone(), true);
        }
    }
    // 2. LAN-машина из terminal.json.
    if let WorkMode::LanMachine { machine_id, .. } = &session.work_mode {
        if let Some(m) = app.cfg.machines.iter().find(|x| &x.id == machine_id) {
            return (format!("http://{}:{}", m.host, app.cfg.pc.server_port), true);
        }
    }
    // 3. Явный endpoint сессии.
    if !session.endpoint.trim().is_empty() {
        return (session.endpoint.clone(), true);
    }
    // 4. Готовый локальный движок из фонового опроса BlackFox Link.
    let mut ready: Vec<_> = app
        .poll
        .engines
        .iter()
        .filter(|e| e.status.health == Health::Ready && bflink_code::is_loopback(&e.endpoint))
        .collect();
    ready.sort_by_key(|e| !e.distributed);
    match ready.first() {
        Some(e) => (e.endpoint.clone(), true),
        None => (format!("http://127.0.0.1:{}", app.cfg.pc.server_port), false),
    }
}

// --- Вложения ---

pub fn attach_path(app: &mut App, path: &Path) {
    let active_id = app.code.active_id.clone();
    let work_dir = match app.code.store.get_mut(&active_id) {
        Some(s) => s.ensure_scratch(),
        None => return,
    };
    match ingest_attachment(path, &work_dir) {
        Ok(att) => {
            if let Some(s) = app.code.store.get_mut(&active_id) {
                s.pending_attachments.push(att.clone());
            }
            let _ = app.code.store.save_by_id(&active_id);
            app.code.note = bflink_i18n::trs(format!("Прикреплён: {} ({})", att.name, att.summary));
        }
        Err(e) => app.code.note = e,
    }
}

pub fn paste_clipboard_image(app: &mut App) {
    let active_id = app.code.active_id.clone();
    let work_dir = match app.code.store.get_mut(&active_id) {
        Some(s) => s.ensure_scratch(),
        None => return,
    };
    let tmp = work_dir.join(format!("clipboard_{}.png", now_unix()));
    match grab_clipboard_image(&tmp) {
        Ok(true) => {
            attach_path(app, &tmp);
            let _ = fs::remove_file(&tmp);
        }
        Ok(false) => app.code.note = bflink_i18n::tr("В буфере обмена нет изображения.").into(),
        Err(e) => app.code.note = e,
    }
}

// --- Отправка / slash-команды / запуск агента ---

pub fn send_active(app: &mut App) {
    let text = std::mem::take(&mut app.code.input).trim().to_string();
    let active_id = app.code.active_id.clone();
    let has_atts = app
        .code
        .store
        .get(&active_id)
        .is_some_and(|s| !s.pending_attachments.is_empty());
    if text.is_empty() && !has_atts {
        return;
    }
    if text.starts_with('/') || text.starts_with('!') {
        if handle_command(app, &active_id, &text) {
            return;
        }
    }
    launch_turn(app, &active_id, text, false, None);
}

pub fn run_quick_prompt(app: &mut App, session_id: &str, prompt: String) {
    if prompt.starts_with('/') || prompt.starts_with('!') {
        if handle_command(app, session_id, &prompt) {
            return;
        }
    }
    launch_turn(app, session_id, prompt, false, None);
}

fn handle_command(app: &mut App, session_id: &str, raw: &str) -> bool {
    let (cmd, rest) = raw.split_once(' ').unwrap_or((raw, ""));
    let cmd_low = cmd.to_ascii_lowercase();
    match cmd_low.as_str() {
        "/help" => {
            if let Some(s) = app.code.store.get_mut(session_id) {
                s.push(
                    EntryKind::System,
                    bflink_i18n::tr("Команды BFCode: /permissions, /config, /compact, /mcp, /ship, /steward, /explain-usage, /loop <сек> <задача>, /schedule, /workflow <задача>, ultracode. \
                     Любой скилл — /имя (debug, refactor, write-tests, code-review, security-review, docx, xlsx, pdf, sql, regex, local-llm, sqf…), \
                     команды плагинов — /project-stats, /todo-report, /changelog, /what-changed, /pc-health, /llm-tune, /rpt. \
                     Полный список — вкладка «Расширения»."),
                );
            }
            let _ = app.code.store.save_by_id(session_id);
            true
        }
        "/permissions" => {
            app.code.note = bflink_i18n::tr("Выберите режим разрешений в выпадающем списке над полем ввода.").into();
            true
        }
        "/config" => {
            app.code.dock_tab = DockTab::More;
            app.code.show_inspector = true;
            true
        }
        "/mcp" => {
            app.code.dock_tab = DockTab::Extensions;
            app.code.show_inspector = true;
            true
        }
        "/schedule" => {
            app.code.dock_tab = DockTab::More;
            app.code.show_inspector = true;
            true
        }
        "/compact" | "!compact" => {
            compact_session(app, session_id);
            true
        }
        "!commit" => {
            app.code.dock_tab = DockTab::Git;
            app.code.show_inspector = true;
            true
        }
        "!pr" => {
            app.code.dock_tab = DockTab::Git;
            app.code.show_inspector = true;
            true
        }
        "!approve_plan" => {
            approve_plan(app, session_id);
            true
        }
        "/explain-usage" => {
            let (total, _) = app.code.store.usage_report();
            let du = bflink_code::automation::disk_usage();
            if let Some(s) = app.code.store.get_mut(session_id) {
                s.push(
                    EntryKind::System,
                    bflink_i18n::trs(format!(
                        "Расход токенов: {} (вход {}, выход {}, ходов {}, сжатий {}). Диск: {}.",
                        total.total(),
                        total.prompt_tokens,
                        total.completion_tokens,
                        total.turns,
                        total.compactions,
                        bflink_code::util::fmt_bytes(du.total())
                    )),
                );
            }
            let _ = app.code.store.save_by_id(session_id);
            true
        }
        "/loop" => {
            let mut it = rest.splitn(2, ' ');
            let secs = it.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(60).max(10);
            let prompt = it.next().unwrap_or("").trim().to_string();
            if prompt.is_empty() {
                app.code.note = bflink_i18n::tr("Использование: /loop <секунд> <задача>").into();
            } else {
                if let Some(s) = app.code.store.get_mut(session_id) {
                    s.loops.push(LoopJob {
                        id: new_id("loop"),
                        prompt: prompt.clone(),
                        interval_secs: secs,
                        active: true,
                        runs: 0,
                        last_run: now_unix(),
                    });
                    s.push(EntryKind::System, bflink_i18n::trs(format!("Запущен /loop каждые {secs} с: {prompt}")));
                }
                let _ = app.code.store.save_by_id(session_id);
            }
            true
        }
        "/workflow" => {
            if rest.trim().is_empty() {
                app.code.note = bflink_i18n::tr("Использование: /workflow <задача> (расходует много токенов)").into();
            } else {
                launch_turn(app, session_id, format!("ultracode: {}", rest.trim()), false, None);
            }
            true
        }
        _ => {
            // Команда плагина `/имя [уточнение]`: готовый запрос и, если указан, скилл.
            if let Some(name) = cmd_low.strip_prefix('/') {
                let work_dir = app.code.store.get(session_id).map(|s| s.working_dir());
                let plugins = bflink_code::plugins::load_plugins(work_dir.as_deref());
                if let Some((_, _, prompt, skill)) = bflink_code::plugins::commands(&plugins)
                    .into_iter()
                    .find(|(n, ..)| n.eq_ignore_ascii_case(name))
                {
                    let text = if rest.trim().is_empty() { prompt } else { bflink_i18n::trs(format!("{prompt}\nУточнение: {}", rest.trim())) };
                    launch_turn(app, session_id, text, false, (!skill.is_empty()).then_some(skill));
                    return true;
                }
            }
            // Скилл `/имя ...`
            if let Some(skill_name) = cmd_low.strip_prefix('/') {
                let prompt = if rest.trim().is_empty() {
                    bflink_i18n::trs(format!("Выполни задачу по скиллу /{skill_name}"))
                } else {
                    rest.trim().to_string()
                };
                launch_turn(app, session_id, prompt, false, Some(skill_name.to_string()));
                return true;
            }
            false
        }
    }
}

pub fn compact_session(app: &mut App, session_id: &str) {
    if let Some(s) = app.code.store.get_mut(session_id) {
        let folded = s.compact_local(4);
        if folded == 0 {
            app.code.note = bflink_i18n::tr("Сжимать пока нечего (мало сообщений).").into();
        } else {
            app.code.note = bflink_i18n::trs(format!("Контекст сжат: свёрнуто {folded} сообщений."));
        }
    }
    let _ = app.code.store.save_by_id(session_id);
}

pub fn approve_plan(app: &mut App, session_id: &str) {
    let Some(plan) = app.code.store.get_mut(session_id).and_then(|s| s.pending_plan.take()) else {
        return;
    };
    let _ = app.code.store.save_by_id(session_id);
    launch_turn(
        app,
        session_id,
        bflink_i18n::trs(format!("План утверждён. Выполни все шаги плана:\n{plan}")),
        true,
        None,
    );
}

pub fn spawn_side_session(app: &mut App, parent_id: &str, card: SideSessionCard) {
    let parent_dir = app
        .code
        .store
        .get(parent_id)
        .and_then(|s| s.root_dir.clone().map(PathBuf::from));
    let child_id = app.code.new_session(card.title.clone(), parent_dir);
    if let Some(child) = app.code.store.get_mut(&child_id) {
        child.parent_session_id = Some(parent_id.to_string());
        child.group = "Side sessions".into();
    }
    let _ = app.code.store.save_by_id(&child_id);
    if let Some(parent) = app.code.store.get_mut(parent_id) {
        for e in &mut parent.entries {
            if let Some(ref mut c) = e.side_card {
                if c.id == card.id {
                    c.status = "running".into();
                    c.spawned_session_id = Some(child_id.clone());
                }
            }
        }
    }
    let _ = app.code.store.save_by_id(parent_id);
    launch_turn(app, &child_id, card.prompt, false, None);
}

fn launch_turn(
    app: &mut App,
    session_id: &str,
    user_text: String,
    plan_approved: bool,
    active_skill: Option<String>,
) {
    if app.code.is_busy(session_id) {
        return;
    }
    let Some(mut sess_snap) = app.code.store.get(session_id).cloned() else {
        return;
    };
    let attachments = std::mem::take(&mut sess_snap.pending_attachments);
    let (base_url, _) = resolve_endpoint(app, &sess_snap);
    let allow_remote = app.code.settings.allow_remote_providers
        || sess_snap.provider_id != "local"
        || matches!(sess_snap.work_mode, WorkMode::LanMachine { .. } | WorkMode::Cloud { .. });
    let api_key = app.code.secrets.provider_keys.get(&sess_snap.provider_id).cloned();
    let ssh_profile = match &sess_snap.work_mode {
        WorkMode::Ssh { profile_id, .. } => app
            .code
            .env
            .ssh_profiles
            .iter()
            .find(|p| &p.id == profile_id)
            .cloned(),
        _ => None,
    };
    let terminal_tail = app
        .code
        .terminals
        .get(app.code.active_term_tab)
        .map(|t| t.output.clone())
        .unwrap_or_default();
    let live_sessions: Vec<(String, String)> = app
        .code
        .store
        .sessions
        .iter()
        .filter(|s| s.id != session_id && !s.archived)
        .map(|s| (s.id.clone(), s.title.clone()))
        .collect();

    // Автокомпактификация, если переписка слишком длинная.
    if let Some(s) = app.code.store.get_mut(session_id) {
        if s.context_chars() > app.code.settings.compact_threshold_chars {
            let _ = s.compact_local(4);
        }
        s.maybe_auto_title(&user_text);
        s.pending_attachments.clear();
        let idx = s.push(EntryKind::User, user_text.clone());
        s.entries[idx].attachments = attachments.clone();
        s.next_steps = None;
    }
    let _ = app.code.store.save_by_id(session_id);

    let stop = Arc::new(AtomicBool::new(false));
    app.code.busy_flags.insert(session_id.to_string(), stop.clone());
    app.code.streams.insert(session_id.to_string(), StreamBuf::default());

    let input = AgentTurnInput {
        user_text,
        attachments,
        terminal_tail,
        live_sessions,
        base_url,
        api_key,
        allow_remote,
        model: sess_snap.model.clone(),
        ssh_profile,
        settings: app.code.settings.clone(),
        allow_workflow: false,
        plan_approved,
        active_skill,
    };
    let sid = session_id.to_string();
    let sid_cb = sid.clone();
    let sid_ask = sid.clone();
    app.tx.spawn(move |tx| {
        let mut emit = |ev: AgentEvent| {
            tx.send(Msg::CodeEvent(sid_cb.clone(), ev));
        };
        let mut approve = |title: &str, detail: &str| {
            let (answer, wait) = channel();
            tx.send(Msg::CodeAsk(Ask {
                session_id: sid_ask.clone(),
                title: title.into(),
                detail: detail.into(),
                answer,
            }));
            wait.recv().unwrap_or(false)
        };
        let outcome = run_agent_turn(&sess_snap, &input, &stop, &mut emit, &mut approve);
        tx.send(Msg::CodeTurnDone(sid, outcome));
    });
}

pub fn stop_session(app: &mut App, session_id: &str) {
    if let Some(flag) = app.code.busy_flags.get(session_id) {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(ask) = &app.code.ask {
        if ask.session_id == session_id {
            if let Some(ask) = app.code.ask.take() {
                let _ = ask.answer.send(false);
            }
        }
    }
    if let Some(s) = app.code.store.get_mut(session_id) {
        s.push(EntryKind::System, bflink_i18n::tr("Останавливаю ход…"));
    }
}

pub fn refresh_browser(app: &mut App) {
    let url = app.code.browser_url.trim().to_string();
    if url.is_empty() || app.code.browser_busy {
        return;
    }
    let vp = app.code.browser_viewport;
    let dark = app.code.browser_dark;
    app.code.browser_busy = true;
    app.tx.spawn(move |tx| {
        let res = capture_browser(&url, vp, dark);
        tx.send(Msg::CodeBrowser(res));
    });
}

pub fn start_remote_control(app: &mut App) {
    if app.code.secrets.remote_control_token.len() < 16 {
        app.code.secrets.remote_control_token = bflink_code::util::new_token();
        let _ = app.code.secrets.save();
    }
    match RemoteControlServer::start(
        app.code.settings.remote_control_port,
        app.code.settings.remote_control_lan,
        app.code.secrets.remote_control_token.clone(),
    ) {
        Ok(srv) => {
            app.code.note = bflink_i18n::trs(format!("Remote Control запущен на порту {}", srv.port));
            app.code.remote_server = Some(srv);
        }
        Err(e) => app.code.note = e,
    }
}

pub fn install_artifact(app: &mut App, session_id: &str, art_id: &str) {
    let art = app
        .code
        .store
        .get(session_id)
        .and_then(|s| s.artifacts.iter().find(|a| a.id == art_id))
        .cloned();
    if let Some(art) = art {
        match install_artifact_as_app(&art) {
            Ok(shortcut) => {
                if let Some(s) = app.code.store.get_mut(session_id) {
                    if let Some(a) = s.artifacts.iter_mut().find(|a| a.id == art_id) {
                        a.installed_shortcut = Some(shortcut.clone());
                    }
                }
                let _ = app.code.store.save_by_id(session_id);
                app.code.note = bflink_i18n::trs(format!("Установлено приложение: {shortcut}"));
            }
            Err(e) => app.code.note = e,
        }
    }
}

// --- Обработка фоновых сообщений ---

pub fn on_event(app: &mut App, session_id: String, ev: AgentEvent) {
    match ev {
        AgentEvent::StreamText(chunk) => {
            app.code.streams.entry(session_id).or_default().text.push_str(&chunk);
        }
        AgentEvent::StreamReasoning(chunk) => {
            app.code.streams.entry(session_id).or_default().reasoning.push_str(&chunk);
        }
        AgentEvent::Step(line) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.push(EntryKind::Step, line);
            }
        }
        AgentEvent::Chapter(title) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.push_chapter(title);
            }
        }
        AgentEvent::Tasks(items) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.tasks = items;
            }
        }
        AgentEvent::Plan(md) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.pending_plan = Some(md);
            }
        }
        AgentEvent::Insight(ins) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.push(EntryKind::Insight, ins);
            }
        }
        AgentEvent::FileChanged(fc) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.changes.push(fc);
            }
            app.code.refresh_git();
        }
        AgentEvent::ArtifactCreated(art) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.artifacts.push(art);
            }
        }
        AgentEvent::SideSession(card) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                let idx = s.push(EntryKind::SideSession, card.title.clone());
                s.entries[idx].side_card = Some(card);
            }
        }
        AgentEvent::Handoff { title, paused_prompt } => {
            let dir = app
                .code
                .store
                .get(&session_id)
                .and_then(|s| s.root_dir.clone().map(PathBuf::from));
            let new_id = app.code.new_session(format!("Hand-off: {title}"), dir);
            if let Some(ns) = app.code.store.get_mut(&new_id) {
                ns.parent_session_id = Some(session_id.clone());
                ns.push(EntryKind::System, bflink_i18n::trs(format!("Перенесено из другой сессии: {paused_prompt}")));
            }
            let _ = app.code.store.save_by_id(&new_id);
        }
        AgentEvent::SendAgentMessage { to_id, text } => {
            let from_title = app
                .code
                .store
                .get(&session_id)
                .map(|s| s.title.clone())
                .unwrap_or_else(|| session_id.clone());
            if let Some(dst) = app.code.store.get_mut(&to_id) {
                let idx = dst.push(EntryKind::AgentMessage, text);
                dst.entries[idx].agent_from = Some(from_title);
                dst.unread = true;
            }
            let _ = app.code.store.save_by_id(&to_id);
        }
        AgentEvent::NextSteps(ns) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.next_steps = Some(ns);
            }
        }
        AgentEvent::MemoryUpdated { key, value } => {
            app.code.note = bflink_i18n::trs(format!("Память обновлена: {key} = {value}"));
        }
        AgentEvent::SettingsUpdated(new_s) => {
            app.code.settings = new_s;
            let _ = app.code.settings.save();
        }
        AgentEvent::SuggestBranch(branch) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.suggested_branch = Some(branch);
            }
        }
        AgentEvent::Usage { prompt_tokens, completion_tokens, tool_calls } => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.token_usage.prompt_tokens += prompt_tokens;
                s.token_usage.completion_tokens += completion_tokens;
                s.token_usage.tool_calls += tool_calls;
            }
        }
        AgentEvent::Compacted(n) => {
            if let Some(s) = app.code.store.get_mut(&session_id) {
                s.push(EntryKind::CompactMarker, bflink_i18n::trs(format!("Сжато {n} сообщений.")));
            }
        }
    }
}

pub fn on_turn_done(app: &mut App, session_id: String, done: Result<AgentOutcome, String>) {
    app.code.busy_flags.remove(&session_id);
    let stream = app.code.streams.remove(&session_id).unwrap_or_default();
    if let Some(ask) = &app.code.ask {
        if ask.session_id == session_id {
            if let Some(a) = app.code.ask.take() {
                let _ = a.answer.send(false);
            }
        }
    }
    let mut parent_report: Option<(String, String, String)> = None;
    let mut err_log: Option<String> = None;
    if let Some(s) = app.code.store.get_mut(&session_id) {
        s.token_usage.turns += 1;
        if !stream.reasoning.trim().is_empty() {
            s.push(EntryKind::Reasoning, stream.reasoning.trim());
        }
        match done {
            Ok(out) => {
                let offer_scratch = s.is_scratch() && s.has_scratch_files();
                let idx = s.push(EntryKind::Assistant, out.final_text.clone());
                s.entries[idx].offer_save_scratch = offer_scratch;
                if let Some(ns) = out.next_steps {
                    s.next_steps = Some(ns);
                }
                if session_id != app.code.active_id {
                    s.unread = true;
                }
                if let Some(pid) = s.parent_session_id.clone() {
                    parent_report = Some((pid, s.title.clone(), out.final_text));
                }
            }
            Err(e) => {
                err_log = Some(format!("BFCode: {e}"));
                s.push(EntryKind::Error, bflink_i18n::trs(format!("Ошибка BFCode: {e}")));
            }
        }
    }
    if let Some(msg) = err_log {
        app.log(msg);
    }
    let _ = app.code.store.save_by_id(&session_id);
    if let Some((pid, child_title, summary)) = parent_report {
        if let Some(p) = app.code.store.get_mut(&pid) {
            let idx = p.push(
                EntryKind::AgentMessage,
                bflink_code::util::clip_chars(&summary, 600).to_string(),
            );
            p.entries[idx].agent_from = Some(child_title);
            p.unread = true;
            for e in &mut p.entries {
                if let Some(ref mut c) = e.side_card {
                    if c.spawned_session_id.as_deref() == Some(session_id.as_str()) {
                        c.status = "done".into();
                        c.report = Some(bflink_code::util::clip_chars(&summary, 180).to_string());
                    }
                }
            }
        }
        let _ = app.code.store.save_by_id(&pid);
    }
    app.code.refresh_git();
}

pub fn on_ask(app: &mut App, ask: Ask) {
    if app
        .code
        .busy_flags
        .get(&ask.session_id)
        .is_some_and(|f| f.load(Ordering::Relaxed))
    {
        let _ = ask.answer.send(false);
    } else {
        app.code.ask = Some(ask);
    }
}

pub fn on_browser(app: &mut App, ctx: &egui::Context, res: Result<BrowserSnapshot, String>) {
    app.code.browser_busy = false;
    match res {
        Ok(snap) => {
            app.code.browser_dom = snap.dom_text;
            app.code.browser_console = snap.console_log;
            app.code.browser_network = snap.network_log;
            app.code.browser_tex = snap.screenshot.map(|img| {
                let ci = egui::ColorImage::from_rgba_unmultiplied(
                    [img.width as usize, img.height as usize],
                    &img.rgba,
                );
                ctx.load_texture("bfcode-browser-shot", ci, egui::TextureOptions::LINEAR)
            });
        }
        Err(e) => {
            app.code.browser_console = e.clone();
            app.code.note = e;
        }
    }
}

pub fn on_mcp_tools(app: &mut App, server: String, res: Result<Vec<McpToolInfo>, String>) {
    match res {
        Ok(tools) => {
            app.code.note = bflink_i18n::trs(format!("MCP {server}: найдено {} инструментов", tools.len()));
            app.code.mcp_tools.insert(server, tools);
        }
        Err(e) => app.code.note = e,
    }
}

pub fn on_terminal_out(app: &mut App, tab_id: usize, text: String) {
    if let Some(t) = app.code.terminals.iter_mut().find(|t| t.id == tab_id) {
        t.output.push_str(&text);
        t.running = false;
    }
}

pub fn on_pr_status(app: &mut App, session_id: String, res: Result<PrInfo, String>) {
    if let Ok(pr) = res {
        let mut wake_prompt = None;
        if let Some(s) = app.code.store.get_mut(&session_id) {
            if !pr.checks_failed.is_empty() {
                let msg = bflink_i18n::trs(format!(
                    "В PR #{} упал CI ({}). Проанализируй и исправь.",
                    pr.number,
                    pr.checks_failed.join(", ")
                ));
                s.push(EntryKind::System, format!("PR Watcher: {msg}"));
                s.unread = true;
                wake_prompt = Some(msg);
            } else if pr.mergeable == "CONFLICTING" {
                let msg = bflink_i18n::trs(format!(
                    "В PR #{} обнаружен конфликт слияния. Помоги разрешить конфликт.",
                    pr.number
                ));
                s.push(EntryKind::System, format!("PR Watcher: {msg}"));
                s.unread = true;
                wake_prompt = Some(msg);
            }
        }
        if let Some(p) = wake_prompt {
            let _ = app.code.store.save_by_id(&session_id);
            if !app.code.is_busy(&session_id) {
                launch_turn(app, &session_id, p, false, None);
            }
        }
    }
}

// Совместимость со старыми сообщениями.
pub fn on_line(app: &mut App, line: String) {
    let id = app.code.active_id.clone();
    on_event(app, id, AgentEvent::Step(line));
}
pub fn on_done(app: &mut App, done: Result<String, String>) {
    let id = app.code.active_id.clone();
    on_turn_done(
        app,
        id,
        done.map(|t| AgentOutcome {
            final_text: t,
            files_changed: Vec::new(),
            cancelled: false,
            needs_plan_approval: false,
            next_steps: None,
        }),
    );
}

// --- Периодический тик (Keep awake, Remote Control, /loop, /schedule, PR watcher) ---

pub fn tick(app: &mut App, _ctx: &egui::Context) {
    // Keep awake.
    let should_awake = app.code.busy_flags.keys().any(|id| {
        app.code.store.get(id).is_some_and(|s| s.keep_awake)
    });
    if should_awake != app.code.keep_awake_active {
        app.code.keep_awake_active = should_awake;
        set_keep_awake(should_awake);
    }

    if app.code.last_tick.elapsed() < Duration::from_secs(1) {
        return;
    }
    app.code.last_tick = Instant::now();

    // 1. Remote Control: синхронизация снимка и обработка команд с телефона.
    if let Some(srv) = &app.code.remote_server {
        let cmds = srv.drain_commands();
        let active_id = app.code.active_id.clone();
        if let Ok(mut snap) = srv.snapshot.lock() {
            snap.active_session_id = active_id.clone();
            snap.busy = app.code.is_busy(&active_id);
            snap.sessions = app
                .code
                .store
                .sessions
                .iter()
                .filter(|s| !s.archived)
                .map(|s| RemoteSessionSummary {
                    id: s.id.clone(),
                    title: s.title.clone(),
                    group: s.group.clone(),
                    busy: app.code.is_busy(&s.id),
                    unread: s.unread,
                })
                .collect();
            if let Some(s) = app.code.store.get(&active_id) {
                snap.permission_mode = format!("{:?}", s.permission_mode);
                snap.transcript = s
                    .entries
                    .iter()
                    .rev()
                    .take(40)
                    .rev()
                    .map(|e| RemoteMsg {
                        kind: format!("{:?}", e.kind),
                        text: e.text.clone(),
                    })
                    .collect();
            }
            snap.pending_approval = app.code.ask.as_ref().map(|a| format!("{}\n{}", a.title, a.detail));
        }
        for cmd in cmds {
            match cmd {
                RemoteCommand::SelectSession(id) => app.code.select_session(&id),
                RemoteCommand::SendPrompt(txt) => {
                    let id = app.code.active_id.clone();
                    run_quick_prompt(app, &id, txt);
                }
                RemoteCommand::Approve(yes) => {
                    if let Some(a) = app.code.ask.take() {
                        let _ = a.answer.send(yes);
                    }
                }
                RemoteCommand::Stop => {
                    let id = app.code.active_id.clone();
                    stop_session(app, &id);
                }
                RemoteCommand::SetPermission(m) => {
                    let mode = match m.as_str() {
                        "AutoEdit" => PermissionMode::AutoEdit,
                        "Plan" => PermissionMode::Plan,
                        "Auto" => PermissionMode::Auto,
                        _ => PermissionMode::Ask,
                    };
                    if let Some(s) = app.code.store.get_mut(&active_id) {
                        s.permission_mode = mode;
                    }
                }
            }
        }
    }

    // 2. /loop внутри сессий.
    let now = now_unix();
    let mut due_loops = Vec::new();
    for s in &mut app.code.store.sessions {
        for lp in &mut s.loops {
            if lp.active && now.saturating_sub(lp.last_run) >= lp.interval_secs {
                lp.last_run = now;
                lp.runs += 1;
                due_loops.push((s.id.clone(), lp.prompt.clone()));
            }
        }
    }
    for (sid, prompt) in due_loops {
        if !app.code.is_busy(&sid) {
            launch_turn(app, &sid, prompt, false, None);
        }
    }

    // 3. /schedule (локальные cron / one-shot задачи).
    for job in app.code.schedules.take_due(now) {
        let root = (!job.root_dir.is_empty()).then(|| PathBuf::from(&job.root_dir));
        let sid = app.code.new_session(format!("[schedule] {}", job.name), root);
        launch_turn(app, &sid, job.prompt, false, None);
    }

    // 4. PR Watcher (раз в 60 секунд).
    if app.code.last_pr_check.elapsed() >= Duration::from_secs(60) {
        app.code.last_pr_check = Instant::now();
        let watched: Vec<(String, PathBuf, Option<u64>)> = app
            .code
            .store
            .sessions
            .iter()
            .filter(|s| s.pr_watch && s.pr_number.is_some())
            .map(|s| (s.id.clone(), s.working_dir(), s.pr_number))
            .collect();
        for (sid, dir, num) in watched {
            app.tx.spawn(move |tx| {
                let res = git_ops::pr_status(&dir, num);
                tx.send(Msg::CodePrStatus(sid, res));
            });
        }
    }
}

// --- Основная отрисовка вкладки BFCode ---

pub fn show(app: &mut App, ui: &mut Ui) {
    // Встроенные плагины ставятся/обновляются один раз за запуск, в фоне.
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            if matches!(bflink_code::plugins::install_builtin_pack(false), Ok(n) if n > 0) {
                extensions::invalidate(&ctx);
                ctx.request_repaint();
            }
        });
    });
    // Компактная верхняя панель управления макетом.
    ui.horizontal(|ui| {
        ui.label(RichText::new("BFCode").strong().size(19.0).color(theme::TEXT));
        let busy = app.code.any_busy();
        crate::widgets::live_pill(
            ui,
            if busy { theme::SIGNAL } else { theme::OK },
            if busy { bflink_i18n::tr("работает") } else { bflink_i18n::tr("готов") },
            busy,
        );
        ui.toggle_value(&mut app.code.show_sidebar, bflink_i18n::tr("Сессии"));
        ui.toggle_value(&mut app.code.show_inspector, bflink_i18n::tr("Панели"));
        if ui.small_button(bflink_i18n::tr("+ Без папки")).clicked() {
            app.code.new_session(bflink_i18n::tr("Новая сессия"), None);
        }
        if ui.small_button(bflink_i18n::tr("+ Проект…")).clicked() {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| bflink_i18n::tr("Проект").into());
                app.code.new_session(name, Some(dir));
            }
        }
        if app.code.split_id.is_some() {
            if ui.small_button(bflink_i18n::tr("Закрыть Split")).clicked() {
                app.code.split_id = None;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button(bflink_i18n::tr("Настройки")).clicked() {
                app.code.dock_tab = DockTab::More;
                app.code.show_inspector = true;
            }
        });
    });
    ui.add_space(4.0);

    // 1. Левая боковая панель сессий (Sidebar).
    if app.code.show_sidebar {
        egui::Panel::left("bfcode-sidebar")
            .resizable(true)
            .default_size(185.0)
            .size_range(150.0..=340.0)
            .frame(egui::Frame::new().fill(theme::BG1).inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| sidebar::show(app, ui));
    }

    // 2. Правая док-панель (Diff, Файлы, Терминал, Задачи, Браузер, Git/PR, Расшир., Ещё).
    if app.code.show_inspector {
        egui::Panel::right("bfcode-inspector")
            .resizable(true)
            .default_size(310.0)
            .size_range(240.0..=620.0)
            .frame(egui::Frame::new().fill(theme::BG1).inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| inspector::show(app, ui));
    }

    // 3. Нижний композер.
    egui::Panel::bottom("bfcode-composer")
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(8, 6)))
        .show(ui, |ui| composer::show(app, ui));

    // 4. Центральная лента переписки (или Split view).
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(8, 4)))
        .show(ui, |ui| conversation::show(app, ui));

    // Модальные окна.
    draw_modals(app, ui.ctx());
}

/// Модальное окно подтверждения правки/команды. Рисуется на любой вкладке bflink.
pub fn approval(app: &mut App, ctx: &egui::Context) {
    let Some(ask) = &app.code.ask else { return };
    let mut decision = None;
    let modal = egui::Modal::new(egui::Id::unique("bfcode-approve")).show(ctx, |ui| {
        let size = ctx.content_rect().size();
        ui.set_width((size.x - 120.0).clamp(420.0, 1000.0));
        ui.heading(&ask.title);
        ui.add_space(6.0);
        let lines: Vec<&str> = ask.detail.lines().collect();
        let row = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::Frame::new()
            .fill(theme::BG_INPUT)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .max_height((size.y - 220.0).max(200.0))
                    .auto_shrink([false, true])
                    .show_rows(ui, row, lines.len(), |ui, rows| {
                        for line in &lines[rows] {
                            let color = diff_color(line);
                            ui.label(
                                RichText::new(line.trim_end_matches('\r'))
                                    .monospace()
                                    .color(color),
                            );
                        }
                    });
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if primary(ui, true, ask.title.trim_end_matches('?')).clicked() {
                decision = Some(true);
            }
            if ui.button(bflink_i18n::tr("Отклонить")).clicked() {
                decision = Some(false);
            }
            muted(ui, bflink_i18n::tr("Esc — отклонить"));
        });
    });
    if modal.should_close() || ctx.input(|i| i.key_pressed(Key::Escape)) {
        decision.get_or_insert(false);
    }
    if let Some(yes) = decision {
        if let Some(ask) = app.code.ask.take() {
            let _ = ask.answer.send(yes);
        }
    }
}

fn diff_color(line: &str) -> Color32 {
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
        theme::SIGNAL
    } else if line.starts_with('+') {
        theme::OK
    } else if line.starts_with('-') {
        theme::ERR
    } else {
        theme::TEXT2
    }
}

fn draw_modals(app: &mut App, ctx: &egui::Context) {
    // 1. Подтверждение опасного режима Bypass.
    if let Some(sid) = app.code.bypass_confirm_for.clone() {
        let mut close = false;
        egui::Window::new(bflink_i18n::tr("Включить режим Bypass?"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(RichText::new(bflink_i18n::tr("Внимание: в режиме Bypass агент выполняет правки, команды, удаление и действия без вопросов.")).color(theme::ERR));
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(bflink_i18n::tr("Включить Bypass")).color(theme::ERR)).clicked() {
                        if let Some(s) = app.code.store.get_mut(&sid) {
                            s.permission_mode = PermissionMode::Bypass;
                        }
                        let _ = app.code.store.save_by_id(&sid);
                        close = true;
                    }
                    if ui.button(bflink_i18n::tr("Отмена")).clicked() {
                        close = true;
                    }
                });
            });
        if close {
            app.code.bypass_confirm_for = None;
        }
    }

    // 2. Переименование сессии и группы.
    if let Some((id, mut title, mut group)) = app.code.rename_modal.take() {
        let mut keep = true;
        egui::Window::new(bflink_i18n::tr("Переименовать сессию"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Имя:"));
                    ui.text_edit_singleline(&mut title);
                });
                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Группа:"));
                    ui.text_edit_singleline(&mut group);
                });
                ui.horizontal(|ui| {
                    if primary(ui, !title.trim().is_empty(), bflink_i18n::tr("Сохранить")).clicked() {
                        if let Some(s) = app.code.store.get_mut(&id) {
                            s.title = title.trim().to_string();
                            s.group = if group.trim().is_empty() { bflink_i18n::tr("Общие").into() } else { group.trim().to_string() };
                        }
                        let _ = app.code.store.save_by_id(&id);
                        keep = false;
                    }
                    if ui.button(bflink_i18n::tr("Отмена")).clicked() {
                        keep = false;
                    }
                });
            });
        if keep {
            app.code.rename_modal = Some((id, title, group));
        }
    }

    // 3. Сохранить временную (scratch) сессию в постоянную папку.
    if let Some(sid) = app.code.save_scratch_modal.take() {
        if let Some(dest) = rfd::FileDialog::new()
            .set_title(bflink_i18n::tr("Выберите постоянную папку для сохранения файлов сессии"))
            .pick_folder()
        {
            if let Some(s) = app.code.store.get_mut(&sid) {
                match s.save_scratch_to(&dest) {
                    Ok(n) => app.code.note = bflink_i18n::trs(format!("Сохранено {n} файлов в {}", dest.display())),
                    Err(e) => app.code.note = e,
                }
            }
            let _ = app.code.store.save_by_id(&sid);
            app.code.refresh_git();
            app.code.refresh_files();
        }
    }

    // 4. Создать Worktree.
    if let Some((sid, mut branch)) = app.code.worktree_modal.take() {
        let mut keep = true;
        egui::Window::new(bflink_i18n::tr("Новый git worktree"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(bflink_i18n::tr("Имя новой ветки для изолированного worktree:"));
                ui.text_edit_singleline(&mut branch);
                ui.horizontal(|ui| {
                    if primary(ui, !branch.trim().is_empty(), bflink_i18n::tr("Создать")).clicked() {
                        if let Some(dir) = app.code.store.get(&sid).map(Session::working_dir) {
                            match git_ops::worktree_create(&dir, &branch) {
                                Ok(wt) => {
                                    if let Some(s) = app.code.store.get_mut(&sid) {
                                        s.work_mode = WorkMode::Worktree {
                                            branch: wt.branch.clone(),
                                            path: wt.path,
                                        };
                                        s.branch = wt.branch;
                                    }
                                    let _ = app.code.store.save_by_id(&sid);
                                    app.code.note = bflink_i18n::tr("Worktree создан и подключён.").into();
                                    app.code.refresh_git();
                                }
                                Err(e) => app.code.note = e,
                            }
                        }
                        keep = false;
                    }
                    if ui.button(bflink_i18n::tr("Отмена")).clicked() {
                        keep = false;
                    }
                });
            });
        if keep {
            app.code.worktree_modal = Some((sid, branch));
        }
    }

    // 5. Добавить главу в оглавление.
    if let Some((sid, mut title)) = app.code.chapter_modal.take() {
        let mut keep = true;
        egui::Window::new(bflink_i18n::tr("Добавить главу в оглавление"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.text_edit_singleline(&mut title);
                ui.horizontal(|ui| {
                    if primary(ui, !title.trim().is_empty(), bflink_i18n::tr("Добавить")).clicked() {
                        if let Some(s) = app.code.store.get_mut(&sid) {
                            s.push_chapter(title.trim());
                        }
                        let _ = app.code.store.save_by_id(&sid);
                        keep = false;
                    }
                    if ui.button(bflink_i18n::tr("Отмена")).clicked() {
                        keep = false;
                    }
                });
            });
        if keep {
            app.code.chapter_modal = Some((sid, title));
        }
    }

    // 6. Move to cloud / настройка облачного профиля OpenAI-API.
    if let Some(sid) = app.code.cloud_modal.clone() {
        let mut close = false;
        egui::Window::new(bflink_i18n::tr("Облако / Move to cloud (OpenAI-API)"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                muted(ui, bflink_i18n::tr("Ключ сохраняется отдельно в bfcode/secrets.json (не в terminal.json)."));
                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Профиль:"));
                    ui.text_edit_singleline(&mut app.code.new_cloud_name);
                });
                ui.horizontal(|ui| {
                    ui.label("Base URL:");
                    ui.text_edit_singleline(&mut app.code.new_cloud_url);
                });
                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Модель:"));
                    ui.text_edit_singleline(&mut app.code.new_cloud_model);
                });
                ui.horizontal(|ui| {
                    ui.label("API Key:");
                    ui.add(egui::TextEdit::singleline(&mut app.code.new_cloud_key).password(true));
                });
                ui.horizontal(|ui| {
                    ui.label(bflink_i18n::tr("Ветка:"));
                    ui.text_edit_singleline(&mut app.code.new_cloud_branch);
                });
                ui.horizontal(|ui| {
                    let ok = !app.code.new_cloud_url.trim().is_empty();
                    if primary(ui, ok, bflink_i18n::tr("Подключить и перенести")).clicked() {
                        let name = if app.code.new_cloud_name.trim().is_empty() {
                            "Cloud API".into()
                        } else {
                            app.code.new_cloud_name.trim().to_string()
                        };
                        let url = app.code.new_cloud_url.trim().to_string();
                        let model = app.code.new_cloud_model.trim().to_string();
                        let key = app.code.new_cloud_key.trim().to_string();
                        let branch = app.code.new_cloud_branch.trim().to_string();
                        let pid = app.code.env.add_provider(name.clone(), url, model.clone(), true);
                        if !key.is_empty() {
                            app.code.secrets.provider_keys.insert(pid.clone(), key);
                            let _ = app.code.secrets.save();
                        }
                        app.code.settings.allow_remote_providers = true;
                        let _ = app.code.settings.save();
                        if let Some(s) = app.code.store.get_mut(&sid) {
                            s.provider_id = pid.clone();
                            s.model = model;
                            s.work_mode = WorkMode::Cloud {
                                profile_id: pid,
                                label: name,
                                branch,
                            };
                            s.push(EntryKind::System, bflink_i18n::tr("Сессия перенесена в облачный/внешний профиль."));
                        }
                        let _ = app.code.store.save_by_id(&sid);
                        app.code.new_cloud_key.clear();
                        close = true;
                    }
                    if ui.button(bflink_i18n::tr("Отмена")).clicked() {
                        close = true;
                    }
                });
            });
        if close {
            app.code.cloud_modal = None;
        }
    }
}
