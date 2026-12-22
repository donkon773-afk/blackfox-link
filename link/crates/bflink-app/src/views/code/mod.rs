//! Вкладка BFCode — полноценная графическая оболочка (аналог Claude Code Desktop)
//! для кодинга, редактирования документов, написания текстов, работы с фото, картинками,
//! таблицами и архивами.

#[cfg(test)]
mod bench;
#[cfg(test)]
mod testbed;
pub mod composer;
pub mod conversation;
pub mod demo;
pub mod entries;
pub mod extensions;
pub mod feed;
pub mod highlight;
pub mod inspector;
pub mod jobs;
pub mod live;
pub mod markdown;
pub mod parts;
pub mod restore;
pub mod sidebar;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bflink_code::agent::{run_agent_turn_with, AgentEvent, AgentOutcome, AgentTurnInput};
use bflink_code::attachments::{decode_image_preview, grab_clipboard_image, ingest_attachment};
use bflink_code::automation::{
    capture_preview, install_artifact_as_app, set_keep_awake, BrowserSnapshot, CodeSettings,
    ComputerPolicy, RemoteCommand, RemoteControlServer, RemoteMsg, RemoteSessionSummary,
    RunningLaunch, ScheduleStore, Viewport,
};
use bflink_code::extensibility::{McpRegistry, McpToolInfo};
use bflink_code::git_ops::{self, GitInfo, PrInfo};
use bflink_code::permissions::{ApprovalRequest, Decision};
use bflink_code::providers::{EnvPreset, EnvRegistry, SecretsStore};
use bflink_code::session::{
    AttachmentRef, EntryKind, LoopJob, PermissionMode, Session, SessionStore, SideSessionCard, WorkMode,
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
    pub request: ApprovalRequest,
    pub answer: Sender<Decision>,
}

/// Идущий ход. Сессии посреди хода могут дать worktree или другой проект, а агент до конца
/// правит файлы там, где начал, поэтому папка запоминается вместе с флагом остановки.
pub struct Busy {
    pub stop: Arc<AtomicBool>,
    dir: PathBuf,
}

impl Busy {
    pub fn new(dir: PathBuf) -> Self {
        Self { stop: Arc::default(), dir }
    }
}

/// Запросы всех сессий по очереди. Показан всегда первый: новый запрос не подменяет тот,
/// на который человек сейчас отвечает.
#[derive(Default)]
pub struct Asks {
    list: Vec<Ask>,
    /// Причина отказа, которую сейчас вводят.
    reason: String,
    /// С какого времени показан первый запрос; `None` — ещё не показан.
    since: Option<f64>,
}

impl Asks {
    /// Отвечает на показанный запрос. Следующим показывается запрос сессии `active`.
    fn answer(&mut self, decision: Decision, active: &str) {
        if !self.list.is_empty() {
            let _ = self.list.remove(0).answer.send(decision);
            self.next(active);
        }
    }

    /// Отклоняет все запросы сессии: ход остановлен или закончился.
    fn drop_session(&mut self, session_id: &str, active: &str) {
        let shown = self.list.first().is_some_and(|a| a.session_id == session_id);
        self.list.retain(|a| {
            let keep = a.session_id != session_id;
            if !keep {
                let _ = a.answer.send(Decision::Deny(String::new()));
            }
            keep
        });
        if shown {
            self.next(active);
        }
    }

    fn next(&mut self, active: &str) {
        self.reason.clear();
        self.since = None;
        if let Some(i) = self.list.iter().position(|a| a.session_id == active) {
            let ask = self.list.remove(i);
            self.list.insert(0, ask);
        }
    }

    /// Текст показанного запроса для пульта на телефоне.
    fn shown_text(&self) -> Option<String> {
        self.list.first().map(|a| format!("{}\n{}", a.request.title, a.request.detail))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

pub struct TerminalTab {
    pub id: usize,
    pub title: String,
    pub cmd_input: String,
    pub output: String,
    pub running: bool,
}

/// Боковая панель вкладки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Sessions,
    Tools,
}

/// От чего зависит папка сессии: сама сессия, корень, временная папка и режим работы.
type DirKey = (String, Option<String>, Option<String>, WorkMode);

pub struct State {
    pub store: SessionStore,
    pub active_id: String,
    pub split_id: Option<String>,
    pub dock_tab: DockTab,
    pub show_inspector: bool,
    pub show_sidebar: bool,
    /// Что из них открыли последним: в узком окне место достаётся этой панели.
    recent_panel: Side,
    pub input: String,
    pub search_query: String,
    pub show_archived: bool,
    pub collapsed_groups: BTreeSet<String>,
    pub jump_to_entry: Option<usize>,
    pub note: String,

    // Потоковое выполнение агента по сессиям.
    pub busy_flags: HashMap<String, Busy>,
    pub live: HashMap<String, live::Live>,
    /// Заполнение контекста модели по сессиям: занято и предел, символы.
    context: HashMap<String, (usize, usize)>,
    pub asks: Asks,

    // Лента и поле ввода.
    pub look: entries::Look,
    pub threads: HashMap<String, conversation::Thread>,
    pub composer: composer::Memory,

    // Работа вне потока интерфейса.
    pub jobs: jobs::Jobs<App>,
    git_wanted: bool,
    files_wanted: bool,
    /// Папка, для которой получены `git_info`, разница и список файлов.
    seen_dir: PathBuf,
    dir_cache: RefCell<Option<(DirKey, PathBuf)>>,
    /// Есть ли что сохранять из временной папки активной сессии.
    pub scratch_files: bool,

    // Конфигурации и подсистемы.
    pub settings: CodeSettings,
    pub env: EnvRegistry,
    pub secrets: SecretsStore,
    pub mcp: McpRegistry,
    pub mcp_tools: BTreeMap<String, Vec<McpToolInfo>>,
    pub mcp_state: BTreeMap<String, extensions::McpState>,
    /// Сервер Arma 3 не нашёлся сам: предложить указать папку.
    pub arma_missing: bool,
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
    pub selected_file: Option<String>,
    pub preview: inspector::Preview,
    pub restore: restore::Memory,
    /// Вкладка и папка, для которых панель уже запросила свои данные.
    dock_loaded: Option<(DockTab, PathBuf)>,
    /// Разница с последним коммитом, разложенная по файлам.
    pub git_files: Vec<inspector::FileDiff>,
    pub launch_targets: Vec<bflink_code::automation::LaunchTarget>,
    pub worktrees: Vec<git_ops::WorktreeInfo>,
    pub disk: Option<bflink_code::automation::DiskUsage>,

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
            recent_panel: Side::Sessions,
            input: String::new(),
            search_query: String::new(),
            show_archived: false,
            collapsed_groups: BTreeSet::new(),
            jump_to_entry: None,
            note: String::new(),
            busy_flags: HashMap::new(),
            live: HashMap::new(),
            context: HashMap::new(),
            asks: Asks::default(),
            look: entries::Look::default(),
            threads: HashMap::new(),
            composer: composer::Memory::default(),
            jobs: jobs::Jobs::default(),
            git_wanted: true,
            files_wanted: true,
            seen_dir: PathBuf::new(),
            dir_cache: RefCell::new(None),
            scratch_files: false,
            settings: std::mem::take(&mut settings),
            env: EnvRegistry::load(),
            secrets,
            mcp: McpRegistry::load(None),
            mcp_tools: BTreeMap::new(),
            mcp_state: BTreeMap::new(),
            arma_missing: false,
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
            selected_file: None,
            preview: inspector::Preview::default(),
            restore: restore::Memory::default(),
            dock_loaded: None,
            git_files: Vec::new(),
            launch_targets: Vec::new(),
            worktrees: Vec::new(),
            disk: None,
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

    /// Папка активной сессии. Её спрашивают каждый кадр, а для временной папки поиск
    /// обращается к диску, поэтому ответ хранится, пока сессия та же.
    pub fn active_working_dir(&self) -> PathBuf {
        let Some(s) = self.store.get(&self.active_id) else {
            return PathBuf::from(".");
        };
        let key = (s.id.clone(), s.root_dir.clone(), s.scratch_dir.clone(), s.work_mode.clone());
        let mut cache = self.dir_cache.borrow_mut();
        match &*cache {
            Some((k, dir)) if *k == key => dir.clone(),
            _ => {
                let dir = s.working_dir();
                *cache = Some((key, dir.clone()));
                dir
            }
        }
    }

    /// Сколько контекста занято и какой у него предел. До первого хода — оценка по переписке.
    pub fn context_of(&mut self, id: &str) -> (usize, usize) {
        if let Some(known) = self.context.get(id) {
            return *known;
        }
        let limit = self.settings.compact_threshold_chars.clamp(1, 28_000);
        let used = self.store.get(id).map_or(0, Session::context_chars);
        self.context.insert(id.to_string(), (used, limit));
        (used, limit)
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
        if let Some(turn) = self.busy_flags.remove(id) {
            turn.stop.store(true, Ordering::Relaxed);
        }
        if let Some(s) = self.store.get(id) {
            for e in &s.entries {
                self.look.cards.remove(&e.id);
                self.look.raw.remove(&e.id);
            }
        }
        self.live.remove(id);
        self.threads.remove(id);
        self.context.remove(id);
        self.store.delete(id);
        if self.split_id.as_deref() == Some(id) {
            self.split_id = None;
        }
        if self.active_id == id {
            let next = self.store.sessions.iter().find(|s| !s.archived).map(|s| s.id.clone());
            match next {
                Some(next) => self.select_session(&next),
                None => {
                    self.new_session(bflink_i18n::tr("Новая сессия"), None);
                }
            }
        }
        // поток агента ждёт ответа на свой запрос: без отказа он ждал бы вечно
        self.asks.drop_session(id, &self.active_id);
    }

    /// Файлы этой папки сейчас меняет агент какой-нибудь сессии: в ней самой, во вложенной
    /// или во внешней.
    pub fn folder_busy(&self, dir: &Path) -> bool {
        // одну папку открывают под разными именами: другой регистр, ссылка, короткое имя
        let real = |dir: &Path| {
            let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            PathBuf::from(dir.to_string_lossy().to_lowercase())
        };
        let dir = real(dir);
        self.busy_flags.values().any(|turn| {
            let other = real(&turn.dir);
            other.starts_with(&dir) || dir.starts_with(&other)
        })
    }

    /// Просит перечитать состояние git. Сам опрос идёт в фоне: см. `pump`.
    pub fn refresh_git(&mut self) {
        self.git_wanted = true;
        self.restore.wanted = true;
        let dir = self.active_working_dir();
        self.mcp = McpRegistry::load(Some(&dir));
    }

    pub fn refresh_files(&mut self) {
        self.files_wanted = true;
    }

    /// Инструмент начался: строка шага в ленте становится карточкой.
    fn tool_started(&mut self, session_id: &str, id: u32, action: String, arg: String) {
        let live = self.live.entry(session_id.to_string()).or_default();
        let drafted = live.draft().call.is_some();
        let note = live.clear_step();
        let Some(s) = self.store.get_mut(session_id) else { return };
        let entry = step_entry(s, &self.look.cards, id, &action, &arg);
        if drafted {
            // черновик вызова уже стоял на этом месте
            self.look.calm.insert(entries::entry_key(&entry));
        }
        live.open.push((id, entry.clone()));
        self.look.cards.insert(
            entry,
            live::ToolCard {
                action,
                arg,
                state: live::CardState::Running,
                preview: String::new(),
                note,
                since: Instant::now(),
            },
        );
    }

    fn tool_ended(&mut self, session_id: &str, id: u32, ok: bool, millis: u64, preview: String) {
        let open = self.live.get(session_id).and_then(|l| l.open.iter().rev().find(|(n, _)| *n == id));
        if let Some(card) = open.and_then(|(_, entry)| self.look.cards.get_mut(entry)) {
            card.state = live::CardState::Done { ok, millis };
            card.preview = preview;
        }
    }

    /// Ход закончился: возвращает рассуждения, сырой поток и был ли ответ уже на экране.
    fn close_live(&mut self, session_id: &str) -> (String, String, bool) {
        let mut live = self.live.remove(session_id).unwrap_or_default();
        for (_, entry) in &live.open {
            if let Some(card) = self.look.cards.get_mut(entry).filter(|c| c.running()) {
                card.state = live::CardState::Stopped;
            }
        }
        let shown = !live.draft().answer().trim().is_empty();
        let raw = std::mem::take(&mut live.raw);
        (live.all_thoughts(), raw, shown)
    }
}

/// Запускает накопленные просьбы в фоне и применяет готовые ответы.
fn pump(app: &mut App, ctx: &egui::Context) {
    for apply in app.code.jobs.finished() {
        apply(app);
    }
    restore::pump(app, ctx);
    let dir = app.code.active_working_dir();
    if dir != app.code.seen_dir {
        inspector::close_file(app);
        // прежние сведения относятся к другой папке: лучше пусто, чем чужая разница
        app.code.seen_dir = dir.clone();
        app.code.git_info = GitInfo::default();
        app.code.git_diff_text.clear();
        app.code.git_files.clear();
        app.code.worktrees.clear();
        app.code.file_list.clear();
        app.code.scratch_files = false;
        // у проекта могут быть свои серверы MCP
        app.code.mcp = McpRegistry::load(Some(&dir));
        (app.code.git_wanted, app.code.files_wanted) = (true, true);
        for slot in ["git", "files", "preview", "worktrees"] {
            app.code.jobs.forget(slot);
        }
    } else if app.code.jobs.busy("git") {
        // правки идут сериями: пока опрос не вернулся, новый только встал бы в очередь
        return pump_files(app, ctx, dir);
    }
    if std::mem::take(&mut app.code.git_wanted) {
        inspector::recheck(app);
        let scratch = app.code.store.get(&app.code.active_id).and_then(|s| {
            s.is_scratch().then(|| s.scratch_dir.clone()).flatten()
        });
        let at = dir.clone();
        app.code.jobs.latest(ctx, "git", move || {
            let info = git_ops::status(&at);
            let diff = if info.is_repo { git_ops::diff(&at, false).unwrap_or_default() } else { String::new() };
            let files = scratch.is_some_and(|d| fs::read_dir(d).is_ok_and(|mut rd| rd.next().is_some()));
            let parts = inspector::split_diff(&diff);
            Box::new(move |app: &mut App| {
                app.code.git_info = info;
                app.code.git_diff_text = diff;
                app.code.git_files = parts;
                app.code.scratch_files = files;
            })
        });
    }
    pump_files(app, ctx, dir);
}

fn pump_files(app: &mut App, ctx: &egui::Context, dir: PathBuf) {
    if app.code.files_wanted && !app.code.jobs.busy("files") {
        app.code.files_wanted = false;
        app.code.jobs.latest(ctx, "files", move || {
            let mut out = Vec::new();
            walk_files(&dir, &dir, 0, &mut out);
            out.sort();
            Box::new(move |app: &mut App| app.code.file_list = out)
        });
    }
    for (path, side) in app.code.look.thumbs.take_wanted() {
        let gpu = ctx.clone();
        app.code.jobs.always(ctx, "thumb", move || {
            let tex = decode_image_preview(&path, side).ok().map(|img| {
                let size = [img.width as usize, img.height as usize];
                let pixels = egui::ColorImage::from_rgba_unmultiplied(size, &img.rgba);
                gpu.load_texture(path.to_string_lossy(), pixels, egui::TextureOptions::LINEAR)
            });
            Box::new(move |app: &mut App| app.code.look.thumbs.put(path, side, tex))
        });
    }
}

/// Столько файлов хватает для поиска по имени; дальше список только тормозит.
const MAX_FILES: usize = 4_000;

fn walk_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 8 || out.len() >= MAX_FILES {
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
            if out.len() >= MAX_FILES {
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
    // 4. Модель, запущенная из Link, — даже если она ещё загружается: задача не должна уйти другой.
    if let Some(e) = app.poll.main().filter(|_| app.poll.server.is_some()) {
        return (e.endpoint.clone(), e.status.health == Health::Ready);
    }
    // 5. Готовый локальный движок из фонового опроса: сначала на настроенном порту.
    let mut ready: Vec<_> = app
        .poll
        .engines
        .iter()
        .filter(|e| e.status.health == Health::Ready && bflink_code::is_loopback(&e.endpoint))
        .collect();
    ready.sort_by_key(|e| !e.main);
    match ready.first() {
        Some(e) => (e.endpoint.clone(), true),
        None => (format!("http://127.0.0.1:{}", app.cfg.pc.server_port), false),
    }
}

/// Кто отвечает по адресу: «Strata · модель». Пусто — сервер не из опроса Link.
pub fn endpoint_label(app: &App, base: &str) -> String {
    let row = app.poll.engines.iter().find(|e| e.endpoint == base);
    row.map(|e| e.label()).unwrap_or_default()
}

/// Адрес модели на другой машине, записанный в самой сессии (`bfcode run --endpoint …`).
/// Облако и машина LAN важнее него: см. `resolve_endpoint`.
pub fn own_remote(s: &Session) -> Option<&str> {
    let used = s.provider_id == "local" && !matches!(s.work_mode, WorkMode::LanMachine { .. });
    Some(s.endpoint.trim()).filter(|e| used && !e.is_empty() && !bflink_code::is_loopback(e))
}

// --- Вложения ---

/// Копирует файл в папку сессии. Большой архив или документ читается долго — в фоне.
pub fn attach_path(app: &mut App, path: &Path) {
    let path = path.to_path_buf();
    attach(app, move |dir| ingest_attachment(&path, dir));
}

pub fn paste_clipboard_image(app: &mut App) {
    attach(app, |dir| {
        let tmp = dir.join(format!("clipboard_{}.png", now_unix()));
        if !grab_clipboard_image(&tmp)? {
            return Err(bflink_i18n::tr("В буфере обмена нет изображения.").into());
        }
        let res = ingest_attachment(&tmp, dir);
        let _ = fs::remove_file(&tmp);
        res
    });
}

fn attach(app: &mut App, work: impl FnOnce(&Path) -> Result<AttachmentRef, String> + Send + 'static) {
    let id = app.code.active_id.clone();
    let Some(dir) = app.code.store.get_mut(&id).map(Session::ensure_scratch) else { return };
    let ctx = app.tx.ctx.clone();
    app.code.jobs.always(&ctx, "attach", move || {
        let res = work(&dir);
        Box::new(move |app: &mut App| match res {
            Ok(att) => {
                app.code.note = bflink_i18n::trs(format!("Прикреплён: {} ({})", att.name, att.summary));
                if let Some(s) = app.code.store.get_mut(&id) {
                    s.pending_attachments.push(att);
                }
                let _ = app.code.store.save_by_id(&id);
            }
            Err(e) => app.code.note = e,
        })
    });
}

// --- Отправка / slash-команды / запуск агента ---

/// Файлы ещё возвращаются к прежнему виду: новый ход читал бы их вперемешку.
pub fn restoring(app: &App) -> bool {
    let busy = app.code.jobs.busy("restore");
    if busy {
        let text = bflink_i18n::tr("Файлы ещё возвращаются. Повторите через секунду.");
        crate::widgets::toast(&app.tx.ctx, crate::widgets::ToastKind::Warn, text);
    }
    busy
}

pub fn send_active(app: &mut App) {
    if restoring(app) {
        return;
    }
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
    if restoring(app) {
        return;
    }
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
                     /rewind — вернуть файлы к состоянию до последнего хода, /rewind list — список ходов. \
                     Любой скилл — /имя (debug, refactor, write-tests, code-review, security-review, docx, xlsx, pdf, sql, regex, local-llm…), \
                     команды плагинов — /project-stats, /todo-report, /changelog, /what-changed, /pc-health, /llm-tune, /lint, /deps, /log-report. \
                     Arma 3 — /arma <задача>, /arma-check, /arma-rpt, /arma-mod, /arma-mission, /arma-class. \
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
            app.code.open_dock(DockTab::More);
            true
        }
        "/mcp" => {
            app.code.open_dock(DockTab::Extensions);
            true
        }
        "/schedule" => {
            app.code.open_dock(DockTab::More);
            true
        }
        "/compact" | "!compact" => {
            compact_session(app, session_id);
            true
        }
        "!rewind" | "/rewind" => {
            let busy = |dir: PathBuf| app.code.folder_busy(&dir);
            if app.code.is_busy(session_id) || restore::rewind_root(session_id, rest).is_some_and(busy) {
                app.code.note = bflink_i18n::tr("Сначала остановите ход: файлы сейчас меняет агент.").into();
                return true;
            }
            let text = bflink_code::checkpoints::command(session_id, rest);
            if let Some(s) = app.code.store.get_mut(session_id) {
                s.push(EntryKind::System, text);
            }
            let _ = app.code.store.save_by_id(session_id);
            app.code.refresh_git();
            true
        }
        "!commit" => {
            app.code.open_dock(DockTab::Git);
            true
        }
        "!pr" => {
            app.code.open_dock(DockTab::Git);
            true
        }
        "!approve_plan" => {
            approve_plan(app, session_id);
            true
        }
        "/explain-usage" => {
            let (total, _) = app.code.store.usage_report();
            let (id, ctx) = (session_id.to_string(), app.tx.ctx.clone());
            app.code.jobs.always(&ctx, "usage", move || {
                let disk = bflink_code::util::fmt_bytes(bflink_code::automation::disk_usage().total());
                Box::new(move |app: &mut App| {
                    if let Some(s) = app.code.store.get_mut(&id) {
                        s.push(
                            EntryKind::System,
                            bflink_i18n::trs(format!(
                                "Расход токенов: {} (вход {}, выход {}, ходов {}, сжатий {}). Диск: {disk}.",
                                total.total(),
                                total.prompt_tokens,
                                total.completion_tokens,
                                total.turns,
                                total.compactions,
                            )),
                        );
                    }
                    let _ = app.code.store.save_by_id(&id);
                })
            });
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
                    if let Some(agent) = bflink_code::plugins::command_agent(&plugins, name) {
                        if let Some(s) = app.code.store.get_mut(session_id) {
                            s.agent_profile = Some(agent);
                        }
                    }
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
    app.code.context.remove(session_id);
    let _ = app.code.store.save_by_id(session_id);
}

pub fn approve_plan(app: &mut App, session_id: &str) {
    if restoring(app) {
        return;
    }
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
    if restoring(app) {
        return;
    }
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
    if app.code.is_busy(session_id) || restoring(app) {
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

    let turn = Busy::new(sess_snap.working_dir());
    let stop = turn.stop.clone();
    app.code.busy_flags.insert(session_id.to_string(), turn);
    app.code.live.insert(session_id.to_string(), live::Live::default());
    // свой вопрос пользователь хочет видеть, где бы ни стояла лента
    if let Some(t) = app.code.threads.get_mut(session_id) {
        t.feed.to_end();
    }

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
            // слова приходят чаще, чем обновляется экран: на каждое кадр не нужен
            if matches!(ev, AgentEvent::StreamText(_) | AgentEvent::StreamReasoning(_)) {
                if tx.tx.send(Msg::CodeEvent(sid_cb.clone(), ev)).is_ok() {
                    tx.ctx.request_repaint_after(Duration::from_millis(33));
                }
                return;
            }
            tx.send(Msg::CodeEvent(sid_cb.clone(), ev));
        };
        let mut ask = |request: &ApprovalRequest| {
            let (answer, wait) = channel();
            tx.send(Msg::CodeAsk(Ask { session_id: sid_ask.clone(), request: request.clone(), answer }));
            wait.recv().unwrap_or(Decision::Deny(String::new()))
        };
        let outcome = run_agent_turn_with(&sess_snap, &input, &stop, &mut emit, &mut ask);
        tx.send(Msg::CodeTurnDone(sid, outcome));
    });
}

pub fn stop_session(app: &mut App, session_id: &str) {
    if let Some(turn) = app.code.busy_flags.get(session_id) {
        turn.stop.store(true, Ordering::Relaxed);
    }
    app.code.asks.drop_session(session_id, &app.code.active_id);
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
    let work_dir = app.code.active_working_dir();
    app.code.browser_busy = true;
    app.tx.spawn(move |tx| {
        let res = capture_preview(Path::new(&work_dir), &url, vp, dark);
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
            app.code.live.entry(session_id).or_default().push_text(&chunk);
        }
        AgentEvent::StreamReasoning(chunk) => {
            app.code.live.entry(session_id).or_default().push_reasoning(&chunk);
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
            // список правок нужен и после перезапуска, даже если ход оборвётся
            let _ = app.code.store.save_by_id(&session_id);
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
            // расход без вызова инструмента приходит, когда модель дописала шаг
            if let Some(live) = app.code.live.get_mut(&session_id).filter(|_| tool_calls == 0) {
                live.end_step();
            }
        }
        AgentEvent::ToolStart { id, action, summary } => app.code.tool_started(&session_id, id, action, summary),
        AgentEvent::ToolEnd { id, ok, millis, preview } => app.code.tool_ended(&session_id, id, ok, millis, preview),
        AgentEvent::Context { used, limit } => {
            app.code.context.insert(session_id, (used, limit.max(1)));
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
    let (thoughts, raw, shown) = app.code.close_live(&session_id);
    app.code.asks.drop_session(&session_id, &app.code.active_id);
    let mut parent_report: Option<(String, String, String)> = None;
    let mut err_log: Option<String> = None;
    if let Some(s) = app.code.store.get_mut(&session_id) {
        s.token_usage.turns += 1;
        if !thoughts.is_empty() {
            s.push(EntryKind::Reasoning, thoughts);
        }
        match done {
            Ok(out) => {
                let offer_scratch = s.is_scratch() && s.has_scratch_files();
                let idx = s.push(EntryKind::Assistant, out.final_text.clone());
                s.entries[idx].offer_save_scratch = offer_scratch;
                let entry = s.entries[idx].id.clone();
                if shown {
                    app.code.look.calm.insert(entries::entry_key(&entry));
                }
                app.code.look.keep_raw(entry, raw);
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
    let stopped = app
        .code
        .busy_flags
        .get(&ask.session_id)
        .is_some_and(|turn| turn.stop.load(Ordering::Relaxed));
    // запрос мог прийти уже после удаления сессии
    if stopped || app.code.store.get(&ask.session_id).is_none() {
        let _ = ask.answer.send(Decision::Deny(String::new()));
    } else {
        app.code.asks.list.push(ask);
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
            app.code.mcp_state.insert(server.clone(), extensions::McpState::Ready);
            app.code.mcp_tools.insert(server, tools);
        }
        Err(e) => {
            app.code.mcp_state.insert(server, extensions::McpState::Failed(e));
        }
    }
}

pub fn on_terminal_out(app: &mut App, tab_id: usize, text: String) {
    if let Some(t) = app.code.terminals.iter_mut().find(|t| t.id == tab_id) {
        inspector::terminal_output(t, &text);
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

pub fn tick(app: &mut App, ctx: &egui::Context) {
    pump(app, ctx);
    // Keep awake.
    let should_awake = app.code.busy_flags.keys().any(|id| {
        app.code.store.get(id).is_some_and(|s| s.keep_awake)
    });
    if should_awake != app.code.keep_awake_active {
        app.code.keep_awake_active = should_awake;
        set_keep_awake(should_awake);
    }

    // возврат файлов длится мгновения: команды с телефона, /loop и расписание подождут его
    if app.code.last_tick.elapsed() < Duration::from_secs(1) || app.code.jobs.busy("restore") {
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
            snap.pending_approval = app.code.asks.shown_text();
        }
        for cmd in cmds {
            on_remote(app, cmd);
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

/// Команда с телефона. За секунду их приходит несколько, и первая могла сменить сессию,
/// поэтому открытая сессия спрашивается у каждой команды заново.
fn on_remote(app: &mut App, cmd: RemoteCommand) {
    let id = app.code.active_id.clone();
    match cmd {
        RemoteCommand::SelectSession(id) => app.code.select_session(&id),
        RemoteCommand::SendPrompt(txt) => run_quick_prompt(app, &id, txt),
        RemoteCommand::Approve { yes, shown } => {
            if app.code.asks.shown_text().is_some_and(|t| t == shown) {
                let decision = if yes { Decision::Once } else { Decision::Deny(String::new()) };
                app.code.asks.answer(decision, &id);
            }
        }
        RemoteCommand::Stop => stop_session(app, &id),
        RemoteCommand::SetPermission(m) => {
            let mode = match m.as_str() {
                "AutoEdit" => PermissionMode::AutoEdit,
                "Plan" => PermissionMode::Plan,
                "Auto" => PermissionMode::Auto,
                _ => PermissionMode::Ask,
            };
            if let Some(s) = app.code.store.get_mut(&id) {
                s.permission_mode = mode;
            }
            let _ = app.code.store.save_by_id(&id);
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
    let mut open = fit_panels(app, ui);
    toolbar(app, ui, open);
    ui.add_space(6.0);

    // Панели выезжают от своего края; потянув за границу до упора, панель можно закрыть.
    let before = open;
    let side_frame = || {
        egui::Frame::new()
            .fill(theme::BG1)
            .stroke(egui::Stroke::new(1.0, theme::LINE))
            .corner_radius(egui::CornerRadius::same(theme::RADIUS))
            .inner_margin(egui::Margin::same(10))
    };
    egui::Panel::left(SIDEBAR)
        .resizable(true)
        .show_separator_line(false)
        .default_size(SIDEBAR_WIDTH)
        .size_range(170.0..=340.0)
        .frame(side_frame())
        .show_collapsible(ui, &mut open[0], |ui| sidebar::show(app, ui));
    egui::Panel::right(INSPECTOR)
        .resizable(true)
        .show_separator_line(false)
        .default_size(INSPECTOR_WIDTH)
        .size_range(270.0..=680.0)
        .frame(side_frame())
        .show_collapsible(ui, &mut open[1], |ui| inspector::show(app, ui));
    if open[0] != before[0] {
        app.code.set_panel(Side::Sessions, open[0]);
    }
    if open[1] != before[1] {
        app.code.set_panel(Side::Tools, open[1]);
    }

    egui::Panel::bottom("bfcode-composer")
        .show_separator_line(false)
        .frame(egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 12, top: 4, bottom: 0 }))
        .show(ui, |ui| composer::show(app, ui));

    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 4 }))
        .show(ui, |ui| conversation::show(app, ui));

    // Модальные окна.
    draw_modals(app, ui.ctx());
}

/// Сколько секунд новый запрос не принимает согласия: рука могла нажимать ещё на прошлый
/// запрос или печатать сообщение.
const APPROVAL_GUARD: f64 = 0.6;

fn create_worktree(app: &mut App, session_id: String, dir: PathBuf, branch: String) {
    let ctx = app.tx.ctx.clone();
    app.code.jobs.always(&ctx, "worktree", move || {
        let res = git_ops::worktree_create(&dir, &branch);
        Box::new(move |app: &mut App| match res {
            Ok(wt) => {
                if let Some(s) = app.code.store.get_mut(&session_id) {
                    s.work_mode = WorkMode::Worktree { branch: wt.branch.clone(), path: wt.path };
                    s.branch = wt.branch;
                }
                let _ = app.code.store.save_by_id(&session_id);
                app.code.note = bflink_i18n::tr("Worktree создан и подключён.").into();
                app.code.refresh_git();
            }
            Err(e) => app.code.note = e,
        })
    });
}

const SIDEBAR: &str = "bfcode-sidebar";
const INSPECTOR: &str = "bfcode-inspector";
const SIDEBAR_WIDTH: f32 = 210.0;
const INSPECTOR_WIDTH: f32 = 330.0;
/// У́же этого переписка становится столбцом из двух-трёх слов.
const CENTER_MIN: f32 = 430.0;

impl State {
    /// Открывает или закрывает панель и помнит, какую открыли последней.
    fn set_panel(&mut self, side: Side, on: bool) {
        match side {
            Side::Sessions => self.show_sidebar = on,
            Side::Tools => self.show_inspector = on,
        }
        self.recent_panel = match (on, side) {
            (true, s) => s,
            (false, Side::Sessions) => Side::Tools,
            (false, Side::Tools) => Side::Sessions,
        };
    }

    /// Показывает правую панель с нужной вкладкой.
    pub fn open_dock(&mut self, tab: DockTab) {
        self.dock_tab = tab;
        self.set_panel(Side::Tools, true);
    }
}

/// Строка ленты для начатого инструмента. Агент пишет её прямо перед началом; если строки
/// нет, она добавляется здесь.
fn step_entry(
    s: &mut Session,
    cards: &HashMap<String, live::ToolCard>,
    id: u32,
    action: &str,
    arg: &str,
) -> String {
    let known = s.entries.iter().rev().take(6).find(|e| {
        e.kind == EntryKind::Step
            && !cards.contains_key(&e.id)
            && live::parse_step(&e.text).is_some_and(|step| step.action == action)
    });
    if let Some(e) = known {
        return e.id.clone();
    }
    let at = s.push(EntryKind::Step, format!("{id} · {action} {}", arg.lines().next().unwrap_or("")));
    s.entries[at].id.clone()
}

fn fit_panels(app: &App, ui: &Ui) -> [bool; 2] {
    let width = |id: &str, default: f32| {
        egui::PanelState::load(ui.ctx(), ui.scope_id().with(id)).map_or(default, |s| s.size().x)
    };
    let sizes = [width(SIDEBAR, SIDEBAR_WIDTH), width(INSPECTOR, INSPECTOR_WIDTH)];
    fit([app.code.show_sidebar, app.code.show_inspector], sizes, app.code.recent_panel, ui.available_width())
}

/// Какие панели помещаются. В узком окне остаётся одна — открытая последней.
fn fit(wish: [bool; 2], sizes: [f32; 2], recent: Side, width: f32) -> [bool; 2] {
    if wish != [true, true] || width - sizes[0] - sizes[1] >= CENTER_MIN {
        return wish;
    }
    [recent == Side::Sessions, recent == Side::Tools]
}

fn toolbar(app: &mut App, ui: &mut Ui, open: [bool; 2]) {
    use parts::Glyph;
    ui.horizontal(|ui| {
        ui.set_height(28.0);
        ui.spacing_mut().item_spacing.x = 6.0;
        if parts::icon_button(ui, Glyph::Left, bflink_i18n::tr("Список сессий"), open[0]).clicked() {
            app.code.set_panel(Side::Sessions, !open[0]);
        }
        ui.label(parts::strong(ui, "BFCode", 17.0));
        let busy = app.code.any_busy();
        let ready = app.code.store.get(&app.code.active_id).is_none_or(|s| resolve_endpoint(app, s).1);
        let (color, text) = match (busy, ready) {
            (true, _) => (theme::SIGNAL, bflink_i18n::tr("работает")),
            (_, true) => (theme::OK, bflink_i18n::tr("готов")),
            _ => (theme::WARN, bflink_i18n::tr("нет модели")),
        };
        crate::widgets::live_pill(ui, color, text, busy);
        ui.add_space(6.0);
        if parts::quiet(ui, Some(Glyph::Plus), bflink_i18n::tr("Новая сессия"), bflink_i18n::tr("Новая сессия без папки (временная папка)")).clicked() {
            app.code.new_session(bflink_i18n::tr("Новая сессия"), None);
        }
        if parts::quiet(ui, Some(Glyph::Folder), bflink_i18n::tr("Проект…"), bflink_i18n::tr("Новая сессия в папке проекта")).clicked() {
            open_project(app);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if parts::icon_button(ui, Glyph::Right, bflink_i18n::tr("Файлы, терминал, git и другие панели"), open[1]).clicked() {
                app.code.set_panel(Side::Tools, !open[1]);
            }
            if parts::icon_button(ui, Glyph::Sliders, bflink_i18n::tr("Настройки BFCode"), false).clicked() {
                app.code.open_dock(DockTab::More);
            }
        });
    });
}

/// Новая сессия в папке, которую выберет пользователь.
pub fn open_project(app: &mut App) {
    let Some(dir) = rfd::FileDialog::new()
        .set_title(bflink_i18n::tr("Папка проекта для новой сессии"))
        .pick_folder()
    else {
        return;
    };
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| bflink_i18n::tr("Проект").into());
    app.code.new_session(name, Some(dir));
}

/// Модальное окно подтверждения правки/команды. Рисуется на любой вкладке bflink.
pub fn approval(app: &mut App, ctx: &egui::Context) {
    let Some(ask) = app.code.asks.list.first() else { return };
    let session = app.code.store.get(&ask.session_id).map_or("", |s| s.title.as_str());
    if let Some(d) = approval_window(&mut app.code.asks, session, ctx) {
        app.code.asks.answer(d, &app.code.active_id);
    }
}

/// Рисует первый запрос очереди; возвращает решение, когда оно принято.
fn approval_window(asks: &mut Asks, session: &str, ctx: &egui::Context) -> Option<Decision> {
    let Asks { list, reason, since } = asks;
    let ask = list.first()?;
    let request = &ask.request;
    let now = ctx.input(|i| i.time);
    let shown = *since.get_or_insert(now);
    let ready = now - shown >= APPROVAL_GUARD;
    if !ready {
        ctx.request_repaint_after(Duration::from_secs_f64(APPROVAL_GUARD - (now - shown) + 0.01));
    }
    let mut decision = None;
    let mut typing = false;
    let modal = egui::Modal::new(egui::Id::unique("bfcode-approve")).show(ctx, |ui| {
        let size = ctx.content_rect().size();
        ui.set_width((size.x - 120.0).clamp(420.0, 1000.0));
        ui.heading(&request.title);
        ui.horizontal_wrapped(|ui| {
            muted(ui, session);
            if !request.agent.is_empty() {
                muted(ui, &format!("· {} {}", bflink_i18n::tr("Субагент"), request.agent));
            }
            if list.len() > 1 {
                muted(ui, &format!("· {} {}", bflink_i18n::tr("Ещё в очереди:"), list.len() - 1));
            }
        });
        ui.add_space(6.0);
        let lines: Vec<&str> = request.detail.lines().collect();
        let row = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::Frame::new()
            .fill(theme::BG_INPUT)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .max_height((size.y - 290.0).max(160.0))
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
        ui.horizontal_wrapped(|ui| {
            if primary(ui, ready, bflink_i18n::tr("Разрешить один раз")).clicked() {
                decision = Some(Decision::Once);
            }
            if let Some(rule) = &request.offer.rule {
                let hint = format!("{} {}", bflink_i18n::tr("Больше не спрашивать до закрытия программы:"), rule.label());
                if ui.add_enabled(ready, egui::Button::new(bflink_i18n::tr("На эту сессию"))).on_hover_text(hint).clicked() {
                    decision = Some(Decision::Session);
                }
            }
            if request.offer.always {
                let hint = bflink_i18n::tr("Правило сохранится в permissions.json профиля.");
                if ui.add_enabled(ready, egui::Button::new(bflink_i18n::tr("Всегда"))).on_hover_text(hint).clicked() {
                    decision = Some(Decision::Always);
                }
            }
            if let Some(rule) = &request.offer.rule {
                muted(ui, &rule.label());
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button(bflink_i18n::tr("Отклонить")).clicked() {
                decision = Some(Decision::Deny(reason.clone()));
            }
            let field = ui.add(
                egui::TextEdit::singleline(reason)
                    .hint_text(bflink_i18n::tr("Причина отказа для агента (необязательно)"))
                    .desired_width((ui.available_width() - 260.0).max(140.0)),
            );
            typing = field.has_focus() || field.lost_focus();
            if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                decision = Some(Decision::Deny(reason.clone()));
            }
            muted(ui, bflink_i18n::tr("Enter — разрешить один раз, Esc — отклонить"));
        });
    });
    if modal.should_close() || ctx.input(|i| i.key_pressed(Key::Escape)) {
        decision.get_or_insert(Decision::Deny(reason.clone()));
    }
    if !typing {
        let (enter, text) = ctx.input(|i| (enter_pressed(&i.events), i.events.iter().any(|e| matches!(e, egui::Event::Text(_)))));
        if text {
            // человек ещё печатает сообщение: его Enter — не согласие
            *since = Some(now);
        } else if enter && ready {
            decision.get_or_insert(Decision::Once);
        }
    }
    decision
}

/// Нажат именно Enter: без модификаторов и не повтор удерживаемой клавиши.
fn enter_pressed(events: &[egui::Event]) -> bool {
    events.iter().any(|e| {
        matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none())
    })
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
                            create_worktree(app, sid.clone(), dir, branch.clone());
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

#[cfg(test)]
mod approval_tests {
    use std::sync::mpsc::Receiver;

    use bflink_code::permissions::{Offer, Rule};
    use egui::Event;

    use super::*;

    fn ask(asks: &mut Asks, session: &str) -> Receiver<Decision> {
        let (answer, wait) = channel();
        let rule = Rule { scope: "cargo test".into(), prefix: true, ..Default::default() };
        let request = ApprovalRequest {
            title: format!("{session}?"),
            offer: Offer { rule: Some(rule), always: true },
            ..Default::default()
        };
        asks.list.push(Ask { session_id: session.into(), request, answer });
        wait
    }

    /// Повтор egui определяет сам: клавиша нажата, хотя её ещё не отпускали.
    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    /// Один кадр в момент `time` с событиями `events`.
    fn frame(ctx: &egui::Context, asks: &mut Asks, time: f64, events: Vec<Event>) -> Option<Decision> {
        let input = egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut out = None;
        ctx.run_ui(input, |ui| out = approval_window(asks, "сессия", ui.ctx())).textures_delta.clear();
        out
    }

    #[test]
    fn enter_approves_only_a_request_that_was_seen() {
        let (ctx, mut asks) = (egui::Context::default(), Asks::default());
        let _wait = ask(&mut asks, "a");
        assert_eq!(frame(&ctx, &mut asks, 0.0, vec![]), None);
        // Enter отправлял сообщение, а окно появилось под рукой
        assert_eq!(frame(&ctx, &mut asks, 0.1, vec![key(Key::Enter, true)]), None);
        assert_eq!(frame(&ctx, &mut asks, 1.0, vec![key(Key::Enter, true)]), None, "удержание — не ответ");
        let enter = || vec![key(Key::Enter, false), key(Key::Enter, true)];
        // человек печатает: отсчёт начинается заново
        assert_eq!(frame(&ctx, &mut asks, 1.1, vec![Event::Text("ы".into())]), None);
        assert_eq!(frame(&ctx, &mut asks, 1.3, enter()), None);
        assert_eq!(frame(&ctx, &mut asks, 2.0, enter()), Some(Decision::Once));
        assert_eq!(frame(&ctx, &mut asks, 2.1, vec![key(Key::Escape, true)]), Some(Decision::Deny(String::new())));
    }

    #[test]
    fn requests_of_all_sessions_wait_their_turn() {
        let mut asks = Asks::default();
        let (a, b, c, a2) = (ask(&mut asks, "a"), ask(&mut asks, "b"), ask(&mut asks, "c"), ask(&mut asks, "a"));
        // открыта сессия c, но показанный запрос не подменяется
        assert!(asks.shown_text().unwrap().starts_with("a?"));
        asks.answer(Decision::Session, "c");
        assert_eq!(a.recv(), Ok(Decision::Session));
        assert!(asks.shown_text().unwrap().starts_with("c?"), "следующим идёт запрос открытой сессии");
        asks.drop_session("c", "c");
        assert_eq!(c.recv(), Ok(Decision::Deny(String::new())));
        assert_eq!(asks.list.len(), 2);
        asks.answer(Decision::Once, "c");
        assert_eq!(b.recv(), Ok(Decision::Once));
        assert!(a2.try_recv().is_err(), "ещё ждёт");
    }

    #[test]
    fn deleting_a_session_answers_its_requests() {
        let mut app = App::idle();
        let id = app.code.new_session("удалить", Some(testbed::folder("delete")));
        testbed::busy(&mut app, &id);
        let wait = ask(&mut app.code.asks, &id);
        app.code.delete_session(&id);
        assert_eq!(wait.try_recv(), Ok(Decision::Deny(String::new())), "поток агента ждал бы вечно");
        assert!(app.code.asks.shown_text().is_none());
        // запрос, отправленный до удаления, но разобранный после него
        let mut late = Asks::default();
        let wait = ask(&mut late, &id);
        on_ask(&mut app, late.list.remove(0));
        assert_eq!(wait.try_recv(), Ok(Decision::Deny(String::new())));
        assert!(app.code.asks.list.is_empty());
    }

    #[test]
    fn phone_commands_reach_the_session_chosen_just_before() {
        let mut app = App::idle();
        let (a, b) = (app.code.new_session("a", None), app.code.new_session("b", None));
        for id in [&a, &b] {
            app.code.store.get_mut(id).unwrap().permission_mode = PermissionMode::Ask;
        }
        // b открыта; телефон выбрал a и сразу поменял режим
        on_remote(&mut app, RemoteCommand::SelectSession(a.clone()));
        on_remote(&mut app, RemoteCommand::SetPermission("Plan".into()));
        let mode = |app: &App, id: &str| app.code.store.get(id).unwrap().permission_mode;
        assert_eq!((mode(&app, &a), mode(&app, &b)), (PermissionMode::Plan, PermissionMode::Ask));
        let saved = App::idle();
        assert_eq!(mode(&saved, &a), PermissionMode::Plan, "выбор с телефона переживает перезапуск");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_window_keeps_the_panel_opened_last() {
        let sizes = [SIDEBAR_WIDTH, INSPECTOR_WIDTH];
        let fit = |wish, recent, width| super::fit(wish, sizes, recent, width);
        assert_eq!(fit([true, true], Side::Tools, 1_400.0), [true, true]);
        assert_eq!(fit([true, true], Side::Tools, 800.0), [false, true]);
        assert_eq!(fit([true, true], Side::Sessions, 800.0), [true, false]);
        // закрытую пользователем панель широкое окно само не открывает
        assert_eq!(fit([false, true], Side::Sessions, 1_400.0), [false, true]);
    }

    #[test]
    fn every_tool_gets_its_own_line_of_the_feed() {
        let mut s = Session::new("t", Some(PathBuf::from("x")));
        let mut cards = HashMap::new();
        s.push(EntryKind::Step, "1 · read a.rs");
        s.push(EntryKind::Step, "2 · read b.rs");
        let last = s.entries[1].id.clone();
        let second = step_entry(&mut s, &cards, 2, "read", "b.rs");
        assert_eq!(second, last, "карточка садится на строку, написанную только что");
        cards.insert(second, live::ToolCard {
            action: "read".into(),
            arg: String::new(),
            state: live::CardState::Running,
            preview: String::new(),
            note: String::new(),
            since: Instant::now(),
        });
        // строка занята другой карточкой, а чужое действие её не получает
        assert_eq!(step_entry(&mut s, &cards, 3, "read", "a.rs"), s.entries[0].id);
        let shell = step_entry(&mut s, &cards, 4, "shell", "cargo test\nвторая строка");
        assert_eq!(s.entries.len(), 3);
        assert_eq!((s.entries[2].id.clone(), s.entries[2].text.as_str()), (shell, "4 · shell cargo test"));
    }

    #[test]
    fn a_folder_is_busy_while_any_session_works_in_it() {
        let mut app = App::idle();
        let (dir, other) = (testbed::folder("shared"), testbed::folder("other"));
        fs::create_dir_all(dir.join("sub")).unwrap();
        let same = PathBuf::from(dir.to_string_lossy().to_uppercase());
        let around = [
            app.code.new_session("та же папка", Some(same)),
            app.code.new_session("вложенная", Some(dir.join("sub"))),
            app.code.new_session("внешняя", dir.parent().map(Path::to_path_buf)),
        ];
        let apart = [app.code.new_session("другая", Some(other)), app.code.new_session("без папки", None)];
        assert!(!app.code.folder_busy(&dir));
        for (ids, expected) in [(&around[..], true), (&apart[..], false)] {
            for id in ids {
                testbed::busy(&mut app, id);
                assert_eq!(app.code.folder_busy(&dir), expected, "{}", app.code.store.get(id).unwrap().title);
                app.code.busy_flags.clear();
            }
        }
    }

    #[test]
    fn a_running_turn_holds_the_folder_it_started_in() {
        let mut app = App::idle();
        let (project, tree) = (testbed::folder("project"), testbed::folder("tree"));
        let id = app.code.new_session("a", Some(project.clone()));
        testbed::busy(&mut app, &id);
        // worktree создали, пока агент работает
        app.code.store.get_mut(&id).unwrap().work_mode =
            WorkMode::Worktree { branch: "b".into(), path: tree.to_string_lossy().into_owned() };
        assert!(app.code.folder_busy(&project), "агент до конца хода правит прежнюю папку");
        assert!(!app.code.folder_busy(&tree));
    }

    #[test]
    fn rewind_looks_at_the_folder_it_will_change() {
        use bflink_code::checkpoints::{self, Recorder};
        let mut app = App::idle();
        let (project, tree) = (testbed::folder("rewind-old"), testbed::folder("rewind-new"));
        let id = app.code.new_session("a", Some(project.clone()));
        for dir in [&project, &tree] {
            let file = [("a.txt".to_string(), dir.join("a.txt"))];
            let mut turn = Recorder::new(&id, dir, "правка");
            turn.before(&file).unwrap();
            fs::write(&file[0].1, "агент").unwrap();
            turn.after(&file);
            std::thread::sleep(Duration::from_millis(3));
        }
        app.code.store.get_mut(&id).unwrap().root_dir = Some(tree.to_string_lossy().into_owned());
        let other = app.code.new_session("другая", Some(project.clone()));
        testbed::busy(&mut app, &other);
        // старый ход менял папку, где сейчас работает другой агент; сама сессия уже не там
        handle_command(&mut app, &id, "/rewind 2");
        assert!(project.join("a.txt").exists() && !app.code.note.is_empty());
        app.code.note.clear();
        handle_command(&mut app, &id, "/rewind list");
        handle_command(&mut app, &id, "/rewind");
        assert!(!tree.join("a.txt").exists() && app.code.note.is_empty(), "{}", app.code.note);
        app.code.busy_flags.clear();
        handle_command(&mut app, &id, "/rewind");
        assert!(!project.join("a.txt").exists());
        checkpoints::delete_session(&id);
    }

    #[test]
    fn a_turn_does_not_start_while_files_are_being_restored() {
        let mut app = App::idle();
        let id = app.code.new_session("a", Some(testbed::folder("restoring")));
        let (go, wait) = channel::<()>();
        let ctx = app.tx.ctx.clone();
        app.code.jobs.always(&ctx, "restore", move || {
            let _ = wait.recv();
            Box::new(|_: &mut App| {})
        });
        app.code.input = "продолжай".into();
        send_active(&mut app);
        run_quick_prompt(&mut app, &id, "проверь".into());
        assert!(app.code.busy_flags.is_empty() && app.code.store.get(&id).unwrap().entries.is_empty());
        assert_eq!(app.code.input, "продолжай", "набранное остаётся в поле");
        assert_eq!(crate::widgets::toast_texts(&ctx).len(), 1);
        go.send(()).unwrap();
        testbed::settle(&mut app);
        assert!(!restoring(&app));
    }

    #[test]
    fn a_change_is_saved_at_once() {
        let mut app = App::idle();
        let id = app.code.new_session("a", Some(testbed::folder("changes")));
        let change = bflink_code::session::FileChange {
            path: "a.rs".into(),
            action: "edit".into(),
            diff: String::new(),
            timestamp: 1,
        };
        on_event(&mut app, id.clone(), AgentEvent::FileChanged(change));
        // ход ещё идёт, а Link закрыли
        assert_eq!(App::idle().code.store.get(&id).unwrap().changes.len(), 1);
    }

    #[test]
    fn another_project_brings_its_own_mcp_servers() {
        let mut app = App::idle();
        let (with, without) = (testbed::folder("mcp"), testbed::folder("no-mcp"));
        fs::create_dir_all(with.join(".bfcode")).unwrap();
        let raw = r#"{ "servers": [{ "name": "проектный", "command": "x", "args": [], "enabled": true }] }"#;
        fs::write(with.join(".bfcode/mcp.json"), raw).unwrap();
        assert_eq!(McpRegistry::load(Some(&with)).servers.len(), 1, "описание сервера не разобрано");
        let known = |app: &App| app.code.mcp.servers.iter().any(|s| s.name == "проектный");
        let id = app.code.new_session("a", Some(without.clone()));
        testbed::settle(&mut app);
        // папку меняют и внутри открытой сессии: меню вложений, worktree
        for (dir, expected) in [(with, true), (without, false)] {
            app.code.store.get_mut(&id).unwrap().root_dir = Some(dir.to_string_lossy().into_owned());
            testbed::settle(&mut app);
            assert_eq!(known(&app), expected, "{}", dir.display());
        }
    }
}
