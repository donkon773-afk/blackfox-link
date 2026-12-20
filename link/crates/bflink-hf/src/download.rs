use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::client::{check_repo, encode, safe_component, HfClient, HfError, HfFile};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// `<папка>/<автор>/<репозиторий>/<файл>` — раскладка LM Studio, её видит и список моделей.
pub fn target_path(models_dir: &Path, repo: &str, file: &str) -> Result<PathBuf, HfError> {
    check_repo(repo)?;
    let mut out = models_dir.to_path_buf();
    for part in repo.split('/').chain(file.split('/')) {
        if !safe_component(part) {
            return Err(HfError::BadName(file.to_string()));
        }
        out.push(part);
    }
    Ok(out)
}

fn hash_file(path: &Path, hasher: &mut Sha256) -> std::io::Result<u64> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl HfClient {
    /// Скачивает файл, продолжая `<имя>.part`. Готовый файл появляется под своим именем
    /// только после совпадения размера и sha256. Уже готовый файл повторно не качается.
    pub fn download(
        &self,
        repo: &str,
        file: &HfFile,
        models_dir: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(Progress),
    ) -> Result<PathBuf, HfError> {
        let target = target_path(models_dir, repo, &file.path)?;
        if target.metadata().is_ok_and(|m| m.len() == file.size) {
            progress(Progress {
                done: file.size,
                total: file.size,
            });
            return Ok(target);
        }
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut part = target.clone().into_os_string();
        part.push(".part");
        let part = PathBuf::from(part);

        let mut hasher = Sha256::new();
        let mut done = match part.metadata() {
            Ok(m) if m.len() <= file.size => hash_file(&part, &mut hasher)?,
            _ => 0,
        };
        if done < file.size || file.size == 0 {
            let url = format!(
                "{}/{repo}/resolve/main/{}",
                self.base,
                encode(&file.path, true)
            );
            let mut resp = self.get(&url, done)?;
            let resumed = done > 0 && resp.status().as_u16() == 206;
            if !resumed {
                done = 0;
                hasher = Sha256::new();
            }
            let mut out = OpenOptions::new()
                .create(true)
                .write(true)
                .append(resumed)
                .truncate(!resumed)
                .open(&part)?;
            let mut body = resp.body_mut().as_reader();
            let mut buf = vec![0u8; 1 << 18];
            progress(Progress {
                done,
                total: file.size,
            });
            loop {
                if cancel.load(Ordering::Relaxed) {
                    out.flush()?;
                    return Err(HfError::Cancelled);
                }
                let n = body
                    .read(&mut buf)
                    .map_err(|e| HfError::Offline(e.to_string()))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                done += n as u64;
                if done > file.size {
                    break;
                }
                progress(Progress {
                    done,
                    total: file.size,
                });
            }
            out.sync_all()?;
        }
        if done < file.size {
            return Err(HfError::Incomplete {
                got: done,
                expected: file.size,
            });
        }
        let sum_ok = file
            .sha256
            .as_ref()
            .is_none_or(|want| hex(&hasher.finalize()).eq_ignore_ascii_case(want));
        if done > file.size || !sum_ok {
            std::fs::remove_file(&part)?;
            return Err(HfError::Checksum);
        }
        std::fs::rename(&part, &target)?;
        Ok(target)
    }
}
