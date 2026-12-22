//! Запуск программы из манифеста: только известный `id`, только если её правило разрешает.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use bflink_i18n::{tr, trs};

use crate::manifest::{Manifest, Policy};
use crate::probe::{Refusal, Status, probe, refusal};
use crate::win;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    /// Такого `id` нет в папке манифестов.
    Unknown,
    /// Правило программы — спросить человека, а подтверждения нет.
    NeedsConfirm,
    Refused(Refusal, Status),
    /// Windows не запустила файл.
    Failed(String),
}

impl LaunchError {
    /// Код для `--json`, общий с Multi-Harness.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::NeedsConfirm => "confirm",
            Self::Refused(Refusal::Never, _) => "never",
            Self::Refused(Refusal::Protected, _) => "protected",
            Self::Refused(Refusal::Running, _) => "running",
            Self::Refused(Refusal::Foreign, _) => "foreign",
            Self::Refused(Refusal::Missing, _) => "missing",
            Self::Failed(_) => "failed",
        }
    }
}

/// Почему программу отсюда не открыть — одной фразой для человека.
pub fn why(r: Refusal, st: &Status) -> String {
    match (r, st.port) {
        (Refusal::Never, _) => tr("отсюда не запускается").into(),
        (Refusal::Protected, _) => tr("важная служба: её запускают и останавливают вручную").into(),
        (Refusal::Running, _) => tr("уже запущена").into(),
        (Refusal::Foreign, Some(port)) => trs(format!("порт {port} занят программой {}", st.name)),
        (Refusal::Foreign, None) => tr("уже запущена другая копия этой программы").into(),
        (Refusal::Missing, _) => tr("файл программы не найден").into(),
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str(tr("нет такой программы")),
            Self::NeedsConfirm => f.write_str(tr("нужно подтверждение")),
            Self::Refused(r, st) => f.write_str(&why(*r, st)),
            Self::Failed(e) => write!(f, "{}: {e}", tr("Windows не запустила программу")),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Не передавать программе: ключи и пароли из окружения запускающего и переменные, которые
/// относятся к нему самому (чужой Python, другой профиль). Правило общее с `hub/apps.py`.
pub fn is_private_env(name: &str, value: &str) -> bool {
    let n = name.to_uppercase();
    let words = [
        "TOKEN", "SECRET", "PASSWORD", "PASSWD", "PASSPHRASE", "CREDENTIAL", "COOKIE", "API_KEY", "APIKEY",
        "PRIVATE_KEY", "ACCESS_KEY",
    ];
    let ends = ["_KEY", "_PAT", "_AUTH", "_PWD"];
    let starts = ["CLAUDE", "PYTHON", "BFLINK_", "BLACKFOX_ECOSYSTEM", "VIRTUAL_ENV"];
    // http://логин:пароль@прокси
    let login = value.split_once("://").is_some_and(|(_, rest)| {
        rest.split(['/', '?', '#']).next().and_then(|host| host.rsplit_once('@')).is_some_and(|(who, _)| who.contains(':'))
    });
    words.iter().any(|w| n.contains(w))
        || ends.iter().any(|e| n.ends_with(e))
        || starts.iter().any(|s| n.starts_with(s))
        || login
}

fn clean_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(k, v)| {
            let k = k.to_string_lossy();
            // «=C:» и подобные — служебные записи cmd
            !k.is_empty() && !k.starts_with('=') && !is_private_env(&k, &v.to_string_lossy())
        })
        .collect()
}

/// Открывает программу `id` и возвращает PID. `confirmed` — человек ответил «да».
pub fn launch(apps: &[Manifest], id: &str, confirmed: bool) -> Result<u32, LaunchError> {
    let m = apps.iter().find(|m| m.id == id).ok_or(LaunchError::Unknown)?;
    let st = probe(m);
    if let Some(r) = refusal(m, &st) {
        return Err(LaunchError::Refused(r, st));
    }
    if m.launch.policy == Policy::Confirm && !confirmed {
        return Err(LaunchError::NeedsConfirm);
    }
    win::spawn_detached(Path::new(&m.exe), &m.args, &m.work_dir(), &clean_env())
        .map_err(|e| LaunchError::Failed(e.to_string()))
}
