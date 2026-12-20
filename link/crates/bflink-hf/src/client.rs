use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[derive(Debug, thiserror::Error)]
pub enum HfError {
    #[error("нет связи с Hugging Face: {0}")]
    Offline(String),
    #[error("доступ запрещён: нужен токен или согласие с условиями модели на сайте")]
    Denied,
    #[error("не найдено на Hugging Face")]
    NotFound,
    #[error("Hugging Face ответил HTTP {0}")]
    Http(u16),
    #[error("непонятный ответ: {0}")]
    BadResponse(String),
    #[error("недопустимое имя репозитория или файла: {0}")]
    BadName(String),
    #[error("ошибка диска: {0}")]
    Io(#[from] std::io::Error),
    #[error("загрузка отменена, частичный файл сохранён")]
    Cancelled,
    #[error("контрольная сумма не совпала — частичный файл удалён")]
    Checksum,
    #[error("получено {got} байт из {expected}")]
    Incomplete { got: u64, expected: u64 },
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HfModel {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
    pub gated: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HfFile {
    pub path: String,
    pub size: u64,
    /// sha256 из LFS; у мелких файлов его нет.
    pub sha256: Option<String>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    oid: String,
    size: u64,
}

pub struct HfClient {
    pub(crate) base: String,
    pub(crate) token: Option<String>,
    pub(crate) http: ureq::Agent,
}

impl HfClient {
    pub fn new(token: Option<String>) -> Self {
        Self::with_base("https://huggingface.co", token)
    }

    pub fn with_base(base: &str, token: Option<String>) -> Self {
        // TLS и корневые сертификаты берутся у Windows
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let http = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent("BlackFoxLink")
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').to_string(),
            token,
            http,
        }
    }

    pub(crate) fn get(
        &self,
        url: &str,
        range_from: u64,
    ) -> Result<ureq::http::Response<ureq::Body>, HfError> {
        let mut req = self.http.get(url);
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        if range_from > 0 {
            req = req.header("Range", format!("bytes={range_from}-"));
        }
        let resp = req.call().map_err(|e| HfError::Offline(e.to_string()))?;
        match resp.status().as_u16() {
            200 | 206 => Ok(resp),
            401 | 403 => Err(HfError::Denied),
            404 => Err(HfError::NotFound),
            other => Err(HfError::Http(other)),
        }
    }

    fn json<T: DeserializeOwned>(&self, url: &str) -> Result<T, HfError> {
        let mut resp = self.get(url, 0)?;
        let text = resp
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| HfError::BadResponse(e.to_string()))?;
        serde_json::from_str(&text).map_err(|e| HfError::BadResponse(e.to_string()))
    }

    /// Модели с GGUF-файлами, самые скачиваемые первыми.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<HfModel>, HfError> {
        self.json(&format!(
            "{}/api/models?search={}&filter=gguf&sort=downloads&direction=-1&limit={limit}",
            self.base,
            encode(query, false)
        ))
    }

    /// GGUF-файлы репозитория.
    pub fn files(&self, repo: &str) -> Result<Vec<HfFile>, HfError> {
        check_repo(repo)?;
        let entries: Vec<Entry> = self.json(&format!(
            "{}/api/models/{repo}/tree/main?recursive=true",
            self.base
        ))?;
        Ok(entries
            .into_iter()
            .filter(|e| e.kind == "file" && e.path.to_ascii_lowercase().ends_with(".gguf"))
            .map(|e| HfFile {
                size: e.lfs.as_ref().map_or(e.size, |l| l.size),
                sha256: e.lfs.map(|l| l.oid),
                path: e.path,
            })
            .collect())
    }
}

/// Процентное кодирование; `keep_slash` — для пути файла.
pub(crate) fn encode(s: &str, keep_slash: bool) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b'/' if keep_slash => "/".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Часть имени репозитория или пути, безопасная как имя папки/файла Windows.
pub(crate) fn safe_component(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    !part.is_empty()
        && !part.ends_with('.')
        && !part.ends_with(' ')
        && !reserved
        && !part
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
}

pub(crate) fn check_repo(repo: &str) -> Result<(), HfError> {
    let parts: Vec<&str> = repo.split('/').collect();
    let ok = parts.len() == 2
        && parts.iter().all(|p| {
            safe_component(p)
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        });
    ok.then_some(())
        .ok_or_else(|| HfError::BadName(repo.to_string()))
}

/// Все части многофайловой модели (`…-00001-of-00003.gguf`), к которой относится `path`.
pub fn split_parts<'a>(files: &'a [HfFile], path: &str) -> Vec<&'a HfFile> {
    fn prefix(p: &str) -> Option<(&str, &str)> {
        let stem = p.strip_suffix(".gguf")?;
        let (head, total) = stem.rsplit_once("-of-")?;
        let (head, part) = head.rsplit_once('-')?;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        (digits(total) && digits(part)).then_some((head, total))
    }
    match prefix(path) {
        Some(key) => {
            let mut parts: Vec<&HfFile> = files
                .iter()
                .filter(|f| prefix(&f.path) == Some(key))
                .collect();
            parts.sort_by(|a, b| a.path.cmp(&b.path));
            parts
        }
        None => files.iter().filter(|f| f.path == path).collect(),
    }
}
