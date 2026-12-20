//! Сервер модели, запущенный терминалом. У `llama-server` PID-файл и лог те же, что у
//! Python-версии, поэтому запущенное в одной версии видно и останавливается в другой.
//!
//! Останавливается только процесс из PID-файла. Другие `llama-server` не трогаются.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    /// Имя программы без `.exe`.
    pub name: &'static str,
    pub pid: u32,
    /// Секунды с 1970 года.
    pub started_at: f64,
    pub cmd: Vec<String>,
}

impl Running {
    pub fn uptime_secs(&self) -> u64 {
        (now() - self.started_at).max(0.0) as u64
    }

    /// Порт из команды запуска.
    pub fn port(&self) -> Option<u16> {
        let at = self.cmd.iter().position(|a| a == "--port")?;
        self.cmd.get(at + 1)?.parse().ok()
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

pub struct Managed {
    home: PathBuf,
    /// Имя PID-файла и лога.
    tag: &'static str,
    /// Имя exe: по нему проверяется, что PID всё ещё наш процесс.
    image: String,
}

impl Managed {
    pub fn llama_server(home: PathBuf) -> Self {
        Self::new(home, "llama-server", "llama-server.exe")
    }

    pub fn bfmoe(home: PathBuf) -> Self {
        Self::new(home, "bfmoe", "bfmoe.exe")
    }

    /// Процесс выбранного движка: у каждого свой PID-файл и лог.
    pub fn of_engine(engine: &str, home: PathBuf) -> Self {
        if engine == crate::bfmoe::ENGINE {
            Self::bfmoe(home)
        } else if let Some(r) = crate::runtimes::get(engine) {
            Self::new(home, r.id, r.image)
        } else {
            Self::llama_server(home)
        }
    }

    pub fn new(home: PathBuf, tag: &'static str, image: &str) -> Self {
        Self {
            home,
            tag,
            image: image.into(),
        }
    }

    pub fn name(&self) -> &'static str {
        self.tag
    }

    fn state_path(&self) -> PathBuf {
        self.home.join(format!("{}.pid.json", self.tag))
    }

    pub fn log_path(&self) -> PathBuf {
        self.home.join("logs").join(format!("{}.log", self.tag))
    }

    pub fn running(&self) -> Option<Running> {
        let text = fs::read_to_string(self.state_path()).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let pid = u32::try_from(v["pid"].as_u64()?).ok()?;
        if !bflink_sys::process_running(pid, &self.image) {
            return None;
        }
        let cmd = v["cmd"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Some(Running {
            name: self.tag,
            pid,
            started_at: v["started_at"].as_f64().unwrap_or(0.0),
            cmd,
        })
    }

    /// `cmd[0]` — программа; рабочая папка — та, где она лежит.
    pub fn start(&self, cmd: &[String]) -> io::Result<u32> {
        if self.running().is_some() {
            return Err(io::Error::other(bflink_i18n::tr("уже запущено — сначала остановите")));
        }
        let program = cmd
            .first()
            .ok_or_else(|| io::Error::other(bflink_i18n::tr("пустая команда")))?;
        let log = self.log_path();
        if let Some(dir) = log.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = File::create(&log)?;
        writeln!(file, "# {}", cmd.join(" "))?;
        let mut command = bflink_sys::command(program);
        command
            .args(&cmd[1..])
            .stdin(Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(file);
        if let Some(dir) = Path::new(program).parent().filter(|d| d.is_dir()) {
            command.current_dir(dir);
        }
        let child = command.spawn()?;
        let pid = child.id();
        let state = json!({ "pid": pid, "started_at": now(), "cmd": cmd });
        fs::write(self.state_path(), state.to_string())?;
        Ok(pid)
    }

    /// `Ok(false)` — останавливать было нечего.
    pub fn stop(&self) -> io::Result<bool> {
        let stopped = match self.running() {
            Some(r) => bflink_sys::stop_process(r.pid, &self.image)?,
            None => false,
        };
        match fs::remove_file(self.state_path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(stopped),
        }
    }

    /// Последние строки лога (не больше 64 КБ с конца).
    pub fn log_tail(&self, lines: usize) -> String {
        let Ok(mut file) = File::open(self.log_path()) else {
            return String::new();
        };
        let size = file.metadata().map_or(0, |m| m.len());
        let _ = file.seek(SeekFrom::Start(size.saturating_sub(64 * 1024)));
        let mut data = Vec::new();
        let _ = file.read_to_end(&mut data);
        let text = String::from_utf8_lossy(&data);
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}

/// Сервер модели любого из движков, запущенный терминалом.
pub fn running_any(home: &Path) -> Option<Running> {
    std::iter::once(crate::params::LLAMA)
        .chain(std::iter::once(crate::bfmoe::ENGINE))
        .chain(crate::runtimes::ALL.iter().map(|r| r.id))
        .find_map(|engine| Managed::of_engine(engine, home.into()).running())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn ping() -> Vec<String> {
        let dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![
            format!(r"{dir}\System32\PING.EXE"),
            "-n".into(),
            "30".into(),
            "127.0.0.1".into(),
        ]
    }

    #[test]
    fn start_is_visible_to_a_second_instance_and_stop_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = Managed::new(dir.path().into(), "ping", "PING.EXE");
        let pid = first.start(&ping()).unwrap();
        let second = Managed::new(dir.path().into(), "ping", "PING.EXE");
        assert_eq!(second.running().map(|r| r.pid), Some(pid));
        assert!(first.start(&ping()).is_err());
        assert!(second.stop().unwrap());
        assert!(first.running().is_none());
        assert!(!first.stop().unwrap());
        assert!(!first.log_tail(3).is_empty());
    }

    #[test]
    fn a_port_with_a_listener_is_not_free() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // и при запуске на 0.0.0.0 чужой сервер на 127.0.0.1 должен считаться помехой
        assert!(!bflink_sys::port_free("127.0.0.1", port));
        assert!(!bflink_sys::port_free("0.0.0.0", port));
        drop(listener);
        assert!(bflink_sys::port_free("127.0.0.1", port));
    }

    #[test]
    fn a_reused_pid_of_another_program_is_never_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let managed = Managed::llama_server(dir.path().into());
        // PID самого теста: процесс жив, но это не llama-server
        let state = json!({ "pid": std::process::id(), "started_at": 0, "cmd": [] });
        fs::write(managed.state_path(), state.to_string()).unwrap();
        assert!(managed.running().is_none());
        assert!(!managed.stop().unwrap());
    }
}
