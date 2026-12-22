//! Сессии BFCode, хранилище на диске, оглавление (chapters), экспорт, поиск и сжатие контекста.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::util::{atomic_write, bfcode_home, clip_chars, copy_dir_recursive, format_ts, new_id, now_unix};

/// Режим выполнения задачи (где работает агент).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkMode {
    /// Прямо в выбранной папке (или во временной scratch-папке).
    #[default]
    Local,
    /// Отдельный git worktree на своей ветке.
    Worktree {
        branch: String,
        path: String,
    },
    /// Удалённая машина из `terminal.json` BlackFox Link.
    LanMachine {
        machine_id: String,
        machine_name: String,
    },
    /// Удалённая машина по SSH-профилю.
    Ssh {
        profile_id: String,
        label: String,
    },
    /// Облачный / внешний OpenAI-совместимый профиль (включается явно).
    Cloud {
        profile_id: String,
        label: String,
        branch: String,
    },
}

impl WorkMode {
    pub fn label(&self) -> String {
        match self {
            WorkMode::Local => bflink_i18n::tr("Локально").into(),
            WorkMode::Worktree { branch, .. } => format!("Worktree ({branch})"),
            WorkMode::LanMachine { machine_name, .. } => format!("LAN: {machine_name}"),
            WorkMode::Ssh { label, .. } => format!("SSH: {label}"),
            WorkMode::Cloud { label, branch, .. } => {
                if branch.is_empty() {
                    bflink_i18n::trs(format!("Облако: {label}"))
                } else {
                    bflink_i18n::trs(format!("Облако: {label} ({branch})"))
                }
            }
        }
    }
}

/// Глубина рассуждений агента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Max];

    pub fn label(self) -> &'static str {
        match self {
            Effort::Low => bflink_i18n::tr("Низкий"),
            Effort::Medium => bflink_i18n::tr("Средний"),
            Effort::High => bflink_i18n::tr("Высокий"),
            Effort::Max => bflink_i18n::tr("Макс"),
        }
    }

    pub fn max_steps(self) -> usize {
        match self {
            Effort::Low => 8,
            Effort::Medium => 20,
            Effort::High => 35,
            Effort::Max => 50,
        }
    }

    pub fn max_tokens(self) -> u32 {
        match self {
            Effort::Low => 1024,
            Effort::Medium => 2560,
            Effort::High => 4096,
            Effort::Max => 8192,
        }
    }
}

/// Стиль вывода ответа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputStyle {
    Concise,
    Standard,
    #[default]
    Explanatory,
    Formal,
    Creative,
}

impl OutputStyle {
    pub const ALL: [OutputStyle; 5] = [
        OutputStyle::Concise,
        OutputStyle::Standard,
        OutputStyle::Explanatory,
        OutputStyle::Formal,
        OutputStyle::Creative,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OutputStyle::Concise => bflink_i18n::tr("Краткий"),
            OutputStyle::Standard => bflink_i18n::tr("Обычный"),
            OutputStyle::Explanatory => bflink_i18n::tr("Explanatory (с Insight)"),
            OutputStyle::Formal => bflink_i18n::tr("Деловой"),
            OutputStyle::Creative => bflink_i18n::tr("Литературный"),
        }
    }

    pub fn instruction(self) -> &'static str {
        match self {
            OutputStyle::Concise => "Answer concisely with minimal prose.",
            OutputStyle::Standard => "Answer clearly and practically in the user's language.",
            OutputStyle::Explanatory => {
                "Explain key decisions clearly. When helpful, include a brief block starting with 'Insight:' explaining the architecture or trade-off."
            }
            OutputStyle::Formal => {
                "Write in a formal, structured, publication-ready business/technical tone."
            }
            OutputStyle::Creative => {
                "Write with expressive, engaging, natural language suited for articles, essays, or storytelling."
            }
        }
    }
}

/// 5 режимов разрешений (система доверия агенту).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Спрашивать на каждое действие изменения или запуска.
    #[default]
    Ask,
    /// Автоматически принимать правки файлов/документов, спрашивать на команды/git/delete/computer use.
    AutoEdit,
    /// Только чтение, исследование и план; после утверждения плана — работа.
    Plan,
    /// Автоматически принимать правки и безопасные тесты; спрашивать на push/delete/external/computer use.
    Auto,
    /// Без вопросов (опасный режим, включается только с явным предупреждением).
    Bypass,
}

impl PermissionMode {
    pub const ALL: [PermissionMode; 5] = [
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
        PermissionMode::Plan,
        PermissionMode::Auto,
        PermissionMode::Bypass,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PermissionMode::Ask => bflink_i18n::tr("Спрашивать"),
            PermissionMode::AutoEdit => bflink_i18n::tr("Авто-правки"),
            PermissionMode::Plan => bflink_i18n::tr("План"),
            PermissionMode::Auto => bflink_i18n::tr("Авто"),
            PermissionMode::Bypass => bflink_i18n::tr("Bypass (без вопросов)"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            PermissionMode::Ask => bflink_i18n::tr("Спрашивает подтверждение перед каждой правкой и командой."),
            PermissionMode::AutoEdit => bflink_i18n::tr("Автоматически применяет правки файлов и документов; команды, git и компьютер — с вопросом."),
            PermissionMode::Plan => bflink_i18n::tr("Только читает и строит план. Правки начнутся после нажатия «Утвердить план»."),
            PermissionMode::Auto => bflink_i18n::tr("Принимает правки и локальные тесты автоматически; опасные действия (push, delete, SSH, computer use) — с вопросом."),
            PermissionMode::Bypass => bflink_i18n::tr("ОПАСНО: выполняет любые действия без подтверждения пользователя."),
        }
    }
}

/// Статус шага в закреплённом списке задач.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    InProgress,
    Done,
    Failed,
}

impl TaskStatus {
    pub fn marker(self) -> &'static str {
        match self {
            TaskStatus::Pending => "[ ]",
            TaskStatus::InProgress => "[>]",
            TaskStatus::Done => "[+]",
            TaskStatus::Failed => "[x]",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskItem {
    pub title: String,
    #[serde(default)]
    pub status: TaskStatus,
}

/// Глава/разделитель этапа в транскрипте.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub id: String,
    pub title: String,
    pub entry_index: usize,
    pub created_at: u64,
}

/// Кнопка быстрого ответа в Next-step box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextStepAction {
    pub label: String,
    /// Текст промпта или спец-команда (`!commit`, `!pr`, `!tests`, `!do_here`, `!approve_plan`, `!ship`).
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextStepBox {
    pub summary: String,
    #[serde(default)]
    pub actions: Vec<NextStepAction>,
}

/// Карточка побочной сессии (`New task` / `Hand-off`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideSessionCard {
    pub id: String,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub spawned_session_id: Option<String>,
    #[serde(default)]
    pub status: String, // "suggested" | "running" | "done" | "inline"
    #[serde(default)]
    pub report: Option<String>,
}

/// Вложенный файл, привязанный к сессии/сообщению.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub id: String,
    pub name: String,
    /// Путь на диске (внутри папки сессии или исходный путь).
    pub path: String,
    pub kind: String, // "text" | "image" | "document" | "spreadsheet" | "archive" | "binary"
    pub size_bytes: u64,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

/// Опубликованный артефакт (HTML-отчёт, дашборд, игра, документ, таблица, архив).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub id: String,
    pub title: String,
    pub path: String,
    pub kind: String, // "html" | "markdown" | "svg" | "document" | "spreadsheet" | "archive" | "other"
    #[serde(default = "default_true")]
    pub private: bool,
    pub created_at: u64,
    #[serde(default)]
    pub installed_shortcut: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Учёт изменений файлов в рамках сессии.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub action: String, // "create" | "edit" | "delete" | "doc_write" | "sheet_write"
    pub diff: String,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub turns: u64,
    pub tool_calls: u64,
    pub compactions: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.prompt_tokens + self.completion_tokens
    }
}

/// Тип записи в транскрипте сессии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    User,
    Assistant,
    Reasoning,
    Step,
    Chapter,
    Error,
    System,
    SideSession,
    AgentMessage,
    CompactMarker,
    Insight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub id: String,
    pub kind: EntryKind,
    pub text: String,
    pub timestamp: u64,
    #[serde(default)]
    pub attachments: Vec<AttachmentRef>,
    #[serde(default)]
    pub side_card: Option<SideSessionCard>,
    #[serde(default)]
    pub agent_from: Option<String>,
    #[serde(default)]
    pub offer_save_scratch: bool,
}

/// Активный `/loop` внутри сессии.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopJob {
    pub id: String,
    pub prompt: String,
    pub interval_secs: u64,
    pub active: bool,
    pub runs: u64,
    pub last_run: u64,
}

/// Предел резюме свёрнутой переписки.
const SUMMARY_CHARS: usize = 6000;

/// Полная сессия BFCode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub group: String,
    pub pinned: bool,
    pub unread: bool,
    pub done: bool,
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
    /// Постоянная папка проекта; `None` — временная scratch-папка.
    pub root_dir: Option<String>,
    /// Временная папка для сессий без проекта (удаляется вместе с сессией).
    pub scratch_dir: Option<String>,
    pub work_mode: WorkMode,
    pub preset_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub agent_profile: Option<String>,
    pub provider_id: String, // "local" | id внешнего/облачного профиля
    pub endpoint: String,
    pub model: String,
    pub effort: Effort,
    pub fast_mode: bool,
    pub output_style: OutputStyle,
    pub permission_mode: PermissionMode,
    pub temperature: f32,
    pub max_tokens: u32,
    pub branch: String,
    pub suggested_branch: Option<String>,
    pub pr_number: Option<u64>,
    pub auto_merge: bool,
    pub pr_watch: bool,
    pub compacted_summary: String,
    /// Сколько первых записей `entries` уже свёрнуто в `compacted_summary`: модель видит
    /// только следующие за ними.
    pub compacted_upto: usize,
    pub chapters: Vec<Chapter>,
    pub tasks: Vec<TaskItem>,
    pub pending_plan: Option<String>,
    pub entries: Vec<TranscriptEntry>,
    pub pending_attachments: Vec<AttachmentRef>,
    pub changes: Vec<FileChange>,
    pub artifacts: Vec<ArtifactRef>,
    pub next_steps: Option<NextStepBox>,
    pub token_usage: TokenUsage,
    pub mcp_enabled: BTreeMap<String, bool>,
    pub remote_control: bool,
    pub keep_awake: bool,
    pub loops: Vec<LoopJob>,
}

impl Default for Session {
    fn default() -> Self {
        let now = now_unix();
        Self {
            id: new_id("s"),
            title: bflink_i18n::tr("Новая сессия").into(),
            group: bflink_i18n::tr("Общие").into(),
            pinned: false,
            unread: false,
            done: false,
            archived: false,
            created_at: now,
            updated_at: now,
            root_dir: None,
            scratch_dir: None,
            work_mode: WorkMode::Local,
            preset_id: None,
            parent_session_id: None,
            agent_profile: None,
            provider_id: "local".into(),
            endpoint: String::new(),
            model: String::new(),
            effort: Effort::Medium,
            fast_mode: false,
            output_style: OutputStyle::Explanatory,
            permission_mode: PermissionMode::Ask,
            temperature: 0.2,
            max_tokens: 2560,
            branch: String::new(),
            suggested_branch: None,
            pr_number: None,
            auto_merge: false,
            pr_watch: false,
            compacted_summary: String::new(),
            compacted_upto: 0,
            chapters: Vec::new(),
            tasks: Vec::new(),
            pending_plan: None,
            entries: Vec::new(),
            pending_attachments: Vec::new(),
            changes: Vec::new(),
            artifacts: Vec::new(),
            next_steps: None,
            token_usage: TokenUsage::default(),
            mcp_enabled: BTreeMap::new(),
            remote_control: false,
            keep_awake: false,
            loops: Vec::new(),
        }
    }
}

impl Session {
    pub fn new(title: impl Into<String>, root_dir: Option<PathBuf>) -> Self {
        let mut s = Self::default();
        s.title = title.into();
        s.root_dir = root_dir.map(|p| p.to_string_lossy().into_owned());
        if s.root_dir.is_none() {
            let scratch = scratch_path(&s.id);
            let _ = fs::create_dir_all(&scratch);
            s.scratch_dir = Some(scratch.to_string_lossy().into_owned());
        }
        s
    }

    pub fn is_scratch(&self) -> bool {
        self.root_dir.is_none()
    }

    /// Фактическая рабочая папка: worktree → root_dir → scratch_dir.
    pub fn working_dir(&self) -> PathBuf {
        if let WorkMode::Worktree { path, .. } = &self.work_mode {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
        if let Some(root) = &self.root_dir {
            if !root.trim().is_empty() {
                return PathBuf::from(root);
            }
        }
        if let Some(scratch) = &self.scratch_dir {
            if !scratch.trim().is_empty() {
                let p = PathBuf::from(scratch);
                let _ = fs::create_dir_all(&p);
                return p;
            }
        }
        let p = scratch_path(&self.id);
        let _ = fs::create_dir_all(&p);
        p
    }

    /// Гарантирует существование временной папки для scratch-сессии.
    pub fn ensure_scratch(&mut self) -> PathBuf {
        if self.scratch_dir.is_none() {
            let p = scratch_path(&self.id);
            let _ = fs::create_dir_all(&p);
            self.scratch_dir = Some(p.to_string_lossy().into_owned());
        }
        self.working_dir()
    }

    /// Добавляет запись в транскрипт и обновляет `updated_at`.
    pub fn push(&mut self, kind: EntryKind, text: impl Into<String>) -> usize {
        self.updated_at = now_unix();
        let idx = self.entries.len();
        self.entries.push(TranscriptEntry {
            id: new_id("m"),
            kind,
            text: text.into(),
            timestamp: self.updated_at,
            attachments: Vec::new(),
            side_card: None,
            agent_from: None,
            offer_save_scratch: false,
        });
        idx
    }

    pub fn push_chapter(&mut self, title: impl Into<String>) {
        let title = title.into();
        let idx = self.push(EntryKind::Chapter, title.clone());
        self.chapters.push(Chapter {
            id: new_id("ch"),
            title,
            entry_index: idx,
            created_at: self.updated_at,
        });
    }

    /// Проверяет, есть ли файлы в scratch-папке, которые стоит предложить сохранить.
    pub fn has_scratch_files(&self) -> bool {
        if !self.is_scratch() {
            return false;
        }
        let Some(dir) = &self.scratch_dir else {
            return false;
        };
        fs::read_dir(dir)
            .ok()
            .is_some_and(|mut rd| rd.next().is_some())
    }

    /// Переносит/копирует файлы временной сессии в постоянную папку и привязывает проект.
    pub fn save_scratch_to(&mut self, dest: &Path) -> Result<usize, String> {
        let Some(scratch) = self.scratch_dir.clone() else {
            return Err(bflink_i18n::tr("У этой сессии нет временной папки").into());
        };
        let src = PathBuf::from(&scratch);
        let count = if src.is_dir() {
            copy_dir_recursive(&src, dest).map_err(|e| bflink_i18n::trs(format!("Не удалось сохранить файлы: {e}")))?
        } else {
            fs::create_dir_all(dest).map_err(|e| bflink_i18n::trs(format!("Не удалось создать папку: {e}")))?;
            0
        };
        self.root_dir = Some(dest.to_string_lossy().into_owned());
        self.updated_at = now_unix();
        // Обновляем пути артефактов, если они лежали в scratch.
        for art in &mut self.artifacts {
            if let Ok(rel) = Path::new(&art.path).strip_prefix(&src) {
                art.path = dest.join(rel).to_string_lossy().into_owned();
            }
        }
        Ok(count)
    }

    /// Примерное число символов контекста для переписки.
    pub fn context_chars(&self) -> usize {
        self.compacted_summary.chars().count()
            + self
                .live_entries()
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::User | EntryKind::Assistant | EntryKind::AgentMessage))
                .map(|e| e.text.chars().count())
                .sum::<usize>()
    }

    /// Записи, которые ещё не свёрнуты в резюме.
    pub fn live_entries(&self) -> &[TranscriptEntry] {
        &self.entries[self.compacted_upto.min(self.entries.len())..]
    }

    /// Автоматическое или ручное сжатие старой части переписки без потери истории в UI.
    /// Каждая запись сворачивается один раз; `keep_last` последних сообщений остаются.
    pub fn compact_local(&mut self, keep_last: usize) -> usize {
        let done = self.compacted_upto.min(self.entries.len());
        let relevant: Vec<(usize, &TranscriptEntry)> = self
            .entries
            .iter()
            .enumerate()
            .skip(done)
            .filter(|(_, e)| {
                matches!(
                    e.kind,
                    EntryKind::User | EntryKind::Assistant | EntryKind::AgentMessage | EntryKind::Error
                )
            })
            .collect();
        if relevant.len() <= keep_last {
            return 0;
        }
        let fold_count = relevant.len() - keep_last;
        let upto = relevant[fold_count - 1].0 + 1;
        let mut lines = Vec::new();
        for (_, e) in &relevant[..fold_count] {
            let role = match e.kind {
                EntryKind::User => bflink_i18n::tr("Пользователь"),
                EntryKind::Assistant => bflink_i18n::tr("Агент"),
                EntryKind::AgentMessage => bflink_i18n::tr("Сессия"),
                EntryKind::Error => bflink_i18n::tr("Ошибка"),
                _ => bflink_i18n::tr("Шаг"),
            };
            let snippet = clip_chars(e.text.replace('\n', " ").trim(), 180).to_string();
            lines.push(format!("- {role}: {snippet}"));
        }
        // состояние на сейчас: такие же строки прошлого резюме устарели
        let mut state = Vec::new();
        if !self.changes.is_empty() {
            let mut files: Vec<&str> = Vec::new();
            for c in &self.changes {
                if !files.contains(&c.path.as_str()) {
                    files.push(&c.path);
                }
            }
            state.push(format!("- {}: {}", bflink_i18n::tr("Изменённые файлы"), files.join(", ")));
        }
        if !self.tasks.is_empty() {
            let tasks: Vec<String> = self
                .tasks
                .iter()
                .map(|t| format!("{} {}", t.status.marker(), t.title))
                .collect();
            state.push(format!("- {}: {}", bflink_i18n::tr("Задачи"), tasks.join("; ")));
        }
        let head = |line: &str| line.split_once(':').map(|(h, _)| h.to_string());
        let heads: Vec<_> = state.iter().map(|l| head(l)).collect();
        let mut all: Vec<String> =
            self.compacted_summary.lines().filter(|l| !heads.contains(&head(l))).map(str::to_string).collect();
        all.extend(lines);
        // не помещается — уходят самые старые строки, а первая (с неё началась работа) остаётся
        let state = clip_chars(&state.join("\n"), SUMMARY_CHARS / 3).to_string();
        let mut size = all.iter().map(|l| l.chars().count() + 1).sum::<usize>() + state.chars().count();
        while size > SUMMARY_CHARS && all.len() > 1 {
            size -= all.remove(1).chars().count() + 1;
        }
        if !state.is_empty() {
            all.push(state);
        }
        let summary = all.join("\n");
        self.compacted_upto = upto;
        self.compacted_summary = summary;
        self.token_usage.compactions += 1;
        self.push(
            EntryKind::CompactMarker,
            bflink_i18n::trs(format!("Контекст сжат: свёрнуто {fold_count} ранних сообщений в резюме.")),
        );
        fold_count
    }

    /// Автозаголовок из первого сообщения пользователя.
    pub fn maybe_auto_title(&mut self, user_text: &str) {
        if self.title != bflink_i18n::tr("Новая сессия") && !self.title.trim().is_empty() {
            return;
        }
        let cleaned = user_text
            .lines()
            .next()
            .unwrap_or(user_text)
            .trim()
            .trim_start_matches('/')
            .trim();
        if !cleaned.is_empty() {
            let clipped = clip_chars(cleaned, 48).to_string();
            self.title = if cleaned.chars().count() > 48 {
                format!("{clipped}…")
            } else {
                clipped
            };
        }
    }
}

/// Папка временных файлов конкретной сессии.
pub fn scratch_path(session_id: &str) -> PathBuf {
    let safe: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    bfcode_home().join("scratch").join(if safe.is_empty() { "tmp" } else { &safe })
}

/// Папка хранения JSON-файлов сессий.
pub fn sessions_dir() -> PathBuf {
    bfcode_home().join("sessions")
}

/// Результат поиска по транскриптам всех сессий.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub session_id: String,
    pub session_title: String,
    pub entry_index: Option<usize>,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
    Html,
    Text,
}

impl ExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "md",
            ExportFormat::Json => "json",
            ExportFormat::Html => "html",
            ExportFormat::Text => "txt",
        }
    }
}

/// Экспортирует транскрипт сессии в выбранный формат.
pub fn export_transcript(session: &Session, fmt: ExportFormat) -> String {
    match fmt {
        ExportFormat::Json => serde_json::to_string_pretty(session).unwrap_or_else(|_| "{}".into()),
        ExportFormat::Markdown => {
            let mut out = bflink_i18n::trs(format!(
                "# {}\n\n- Группа: {}\n- Режим: {}\n- Создана: {}\n- Обновлена: {}\n- Папка: {}\n- Модель: {} ({})\n- Права: {}\n\n",
                session.title,
                session.group,
                session.work_mode.label(),
                format_ts(session.created_at),
                format_ts(session.updated_at),
                session.root_dir.as_deref().unwrap_or(bflink_i18n::tr("(временная папка)")),
                session.model,
                session.endpoint,
                session.permission_mode.label(),
            ));
            if !session.compacted_summary.is_empty() {
                out.push_str(&bflink_i18n::trs(format!("## Резюме контекста\n\n{}\n\n", session.compacted_summary)));
            }
            if !session.tasks.is_empty() {
                out.push_str(bflink_i18n::tr("## Задачи\n\n"));
                for t in &session.tasks {
                    out.push_str(&format!("- {} {}\n", t.status.marker(), t.title));
                }
                out.push('\n');
            }
            out.push_str(bflink_i18n::tr("## Транскрипт\n\n"));
            for e in &session.entries {
                let ts = format_ts(e.timestamp);
                match e.kind {
                    EntryKind::Chapter => out.push_str(&format!("\n### — {} —\n\n", e.text)),
                    EntryKind::User => out.push_str(&bflink_i18n::trs(format!("**Вы** ({ts}):\n\n{}\n\n", e.text))),
                    EntryKind::Assistant => {
                        out.push_str(&format!("**BFCode** ({ts}):\n\n{}\n\n", e.text))
                    }
                    EntryKind::Insight => out.push_str(&format!("> **Insight:** {}\n\n", e.text)),
                    EntryKind::Reasoning => out.push_str(&bflink_i18n::trs(format!("*Рассуждения:* {}\n\n", e.text))),
                    EntryKind::Step => out.push_str(&format!("- `{}`\n", e.text.replace('\n', " "))),
                    EntryKind::Error => out.push_str(&bflink_i18n::trs(format!("**Ошибка:** {}\n\n", e.text))),
                    EntryKind::System | EntryKind::CompactMarker => {
                        out.push_str(&format!("_{}_\n\n", e.text))
                    }
                    EntryKind::SideSession => {
                        out.push_str(&format!("**[Side session]** {}\n\n", e.text))
                    }
                    EntryKind::AgentMessage => {
                        let from = e.agent_from.as_deref().unwrap_or(bflink_i18n::tr("агент"));
                        out.push_str(&bflink_i18n::trs(format!("**[Сообщение от {from}]** {}\n\n", e.text)))
                    }
                }
            }
            out
        }
        ExportFormat::Text => {
            let mut out = format!("=== {} ===\n", session.title);
            for e in &session.entries {
                let tag = match e.kind {
                    EntryKind::User => bflink_i18n::tr("ВЫ"),
                    EntryKind::Assistant => "BFCODE",
                    EntryKind::Chapter => bflink_i18n::tr("ГЛАВА"),
                    EntryKind::Insight => "INSIGHT",
                    EntryKind::Reasoning => bflink_i18n::tr("МЫСЛИ"),
                    EntryKind::Step => bflink_i18n::tr("ШАГ"),
                    EntryKind::Error => bflink_i18n::tr("ОШИБКА"),
                    EntryKind::System => bflink_i18n::tr("СИСТЕМА"),
                    EntryKind::SideSession => "SIDE",
                    EntryKind::AgentMessage => bflink_i18n::tr("АГЕНТ"),
                    EntryKind::CompactMarker => bflink_i18n::tr("СЖАТИЕ"),
                };
                out.push_str(&format!("[{} {tag}] {}\n", format_ts(e.timestamp), e.text));
            }
            out
        }
        ExportFormat::Html => {
            let esc = |s: &str| {
                s.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            };
            let mut body = String::new();
            for e in &session.entries {
                let cls = format!("{:?}", e.kind).to_lowercase();
                body.push_str(&format!(
                    "<div class=\"entry {cls}\"><span class=\"meta\">{} · {cls}</span><pre>{}</pre></div>\n",
                    format_ts(e.timestamp),
                    esc(&e.text)
                ));
            }
            format!(
                "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>{}</title>\
                 <style>body{{background:#07070d;color:#ecedf8;font-family:Segoe UI,sans-serif;max-width:900px;margin:2rem auto;padding:0 1rem}}\
                 .entry{{background:#0d0e18;border:1px solid #1e2139;border-radius:10px;padding:12px;margin:10px 0}}\
                 .user{{border-left:3px solid #f97316}}.assistant{{border-left:3px solid #22d3ee}}\
                 .chapter{{background:#13152a;font-weight:bold}}.insight{{border-left:3px solid #fbbf24}}\
                 .error{{border-left:3px solid #f87171}}.meta{{color:#6b7093;font-size:12px}}\
                 pre{{white-space:pre-wrap;font-family:inherit;margin:6px 0 0}}</style></head>\
                 <body><h1>{}</h1>{body}</body></html>",
                esc(&session.title),
                esc(&session.title)
            )
        }
    }
}

/// Персистентное хранилище сессий BFCode.
pub struct SessionStore {
    dir: PathBuf,
    pub sessions: Vec<Session>,
}

impl SessionStore {
    pub fn open_default() -> Self {
        Self::open(sessions_dir())
    }

    pub fn open(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let mut sessions = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(s) = serde_json::from_str::<Session>(&raw) {
                        sessions.push(s);
                    }
                }
            }
        }
        Self::sort_list(&mut sessions);
        Self { dir, sessions }
    }

    fn sort_list(sessions: &mut [Session]) {
        sessions.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
    }

    pub fn sort(&mut self) {
        Self::sort_list(&mut self.sessions);
    }

    fn file_for(&self, id: &str) -> PathBuf {
        let safe: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.dir.join(format!("{safe}.json"))
    }

    pub fn save_one(&self, session: &Session) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(session).map_err(|e| e.to_string())?;
        atomic_write(&self.file_for(&session.id), &data).map_err(|e| e.to_string())
    }

    pub fn save_by_id(&self, id: &str) -> Result<(), String> {
        if let Some(s) = self.get(id) {
            self.save_one(s)
        } else {
            Ok(())
        }
    }

    pub fn get(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    pub fn create(&mut self, title: impl Into<String>, root_dir: Option<PathBuf>) -> String {
        let s = Session::new(title, root_dir);
        let id = s.id.clone();
        let _ = self.save_one(&s);
        self.sessions.push(s);
        self.sort();
        id
    }

    /// Удаляет сессию и (если она была без папки) её временную scratch-папку.
    pub fn delete(&mut self, id: &str) -> Option<Session> {
        let pos = self.sessions.iter().position(|s| s.id == id)?;
        let removed = self.sessions.remove(pos);
        let _ = fs::remove_file(self.file_for(id));
        crate::checkpoints::delete_session(id);
        crate::permissions::forget_session(id);
        crate::background::stop_session(id);
        if removed.is_scratch() {
            if let Some(scratch) = &removed.scratch_dir {
                let p = PathBuf::from(scratch);
                // Безопасность: удаляем только внутри `bfcode/scratch`.
                let base = bfcode_home().join("scratch");
                if p.starts_with(&base) {
                    let _ = fs::remove_dir_all(&p);
                }
            }
        }
        Some(removed)
    }

    /// Уникальный список групп для sidebar.
    pub fn groups(&self) -> Vec<String> {
        let mut out = vec![bflink_i18n::tr("Общие").to_string()];
        for s in &self.sessions {
            let g = s.group.trim();
            if !g.is_empty() && !out.iter().any(|x| x == g) {
                out.push(g.to_string());
            }
        }
        out
    }

    /// Полнотекстовый поиск по заголовкам, главам, задачам, вложениям и сообщениям всех сессий.
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for s in &self.sessions {
            if s.title.to_lowercase().contains(&q) || s.group.to_lowercase().contains(&q) {
                hits.push(SearchHit {
                    session_id: s.id.clone(),
                    session_title: s.title.clone(),
                    entry_index: None,
                    snippet: format!("[{}] {}", s.group, s.title),
                });
            }
            for (idx, e) in s.entries.iter().enumerate() {
                if e.text.to_lowercase().contains(&q) {
                    hits.push(SearchHit {
                        session_id: s.id.clone(),
                        session_title: s.title.clone(),
                        entry_index: Some(idx),
                        snippet: clip_chars(e.text.replace('\n', " ").trim(), 120).to_string(),
                    });
                    if hits.len() >= 100 {
                        return hits;
                    }
                }
            }
        }
        hits
    }

    /// Авто-архивация старых неактивных и незакреплённых сессий.
    pub fn auto_archive(&mut self, days: u64) -> usize {
        if days == 0 {
            return 0;
        }
        let cutoff = now_unix().saturating_sub(days * 86_400);
        let mut count = 0;
        for s in &mut self.sessions {
            if !s.archived && !s.pinned && s.updated_at < cutoff {
                s.archived = true;
                count += 1;
            }
        }
        if count > 0 {
            for s in &self.sessions {
                let _ = self.save_one(s);
            }
        }
        count
    }

    /// Суммарная статистика расхода токенов по всем сессиям и моделям.
    pub fn usage_report(&self) -> (TokenUsage, BTreeMap<String, TokenUsage>) {
        let mut total = TokenUsage::default();
        let mut by_model: BTreeMap<String, TokenUsage> = BTreeMap::new();
        for s in &self.sessions {
            total.prompt_tokens += s.token_usage.prompt_tokens;
            total.completion_tokens += s.token_usage.completion_tokens;
            total.turns += s.token_usage.turns;
            total.tool_calls += s.token_usage.tool_calls;
            total.compactions += s.token_usage.compactions;
            let key = if s.model.trim().is_empty() {
                bflink_i18n::tr("(локальная по умолчанию)").into()
            } else {
                s.model.clone()
            };
            let m = by_model.entry(key).or_default();
            m.prompt_tokens += s.token_usage.prompt_tokens;
            m.completion_tokens += s.token_usage.completion_tokens;
            m.turns += s.token_usage.turns;
            m.tool_calls += s.token_usage.tool_calls;
            m.compactions += s.token_usage.compactions;
        }
        (total, by_model)
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    #[test]
    fn messages_are_folded_once() {
        let mut s = Session { title: "t".into(), ..Default::default() };
        for i in 0..10 {
            s.push(EntryKind::User, format!("вопрос-{i};"));
        }
        assert_eq!(s.compact_local(4), 6);
        assert_eq!(s.compact_local(4), 0, "сворачивать больше нечего");
        let live = |s: &Session| s.live_entries().iter().filter(|e| e.kind == EntryKind::User).count();
        assert_eq!(live(&s), 4);
        for i in 10..13 {
            s.push(EntryKind::User, format!("вопрос-{i};"));
        }
        assert_eq!(s.compact_local(4), 3);
        for i in 0..9 {
            assert_eq!(s.compacted_summary.matches(&format!("вопрос-{i};")).count(), 1, "вопрос {i}");
        }
        assert!(!s.compacted_summary.contains("вопрос-9;"));
        assert_eq!((live(&s), s.entries.iter().filter(|e| e.kind == EntryKind::User).count()), (4, 13));
    }

    #[test]
    fn summary_stays_short_and_keeps_the_first_request() {
        let mut s = Session { title: "t".into(), ..Default::default() };
        s.push(EntryKind::User, "самая первая просьба");
        for round in 0..30 {
            for i in 0..8 {
                s.push(EntryKind::User, format!("{round}-{i} {}", "ж".repeat(400)));
            }
            s.compact_local(2);
        }
        assert!(s.compacted_summary.chars().count() <= SUMMARY_CHARS + 200);
        assert!(s.compacted_summary.contains("самая первая просьба"));
        assert!(s.compacted_summary.contains("29-5 "), "свежее на месте");
        assert!(s.context_chars() < SUMMARY_CHARS + 2000);
    }
}
