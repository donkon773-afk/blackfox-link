//! Сервер модели, запущенный терминалом. У `llama-server` PID-файл и лог те же, что у
//! Python-версии, поэтому запущенное в одной версии видно и останавливается в другой.
//!
//! Останавливается только процесс из PID-файла. Другие `llama-server` не трогаются.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

    /// Порт из команды запуска: `--port N`, у RustingStrata — `--addr адрес:N`.
    pub fn port(&self) -> Option<u16> {
        let after = |flag: &str| {
            let at = self.cmd.iter().position(|a| a == flag)?;
            self.cmd.get(at + 1)
        };
        after("--port")
            .map(String::as_str)
            .or_else(|| after("--addr")?.rsplit(':').next())?
            .parse()
            .ok()
    }
}

/// Что запустить и с каким окружением.
#[derive(Default)]
pub struct Spec {
    /// `cmd[0]` — программа.
    pub cmd: Vec<String>,
    /// Рабочая папка; `None` — та, где лежит программа.
    pub cwd: Option<PathBuf>,
    /// Переменные окружения. Среди них бывают ключи, поэтому в лог и PID-файл они не пишутся.
    pub env: Vec<(&'static str, String)>,
    pub env_remove: &'static [&'static str],
    /// Держать stdin процесса открытым: закрыть его — значит попросить завершиться.
    pub hold_stdin: bool,
}

/// Сколько ждать завершения после закрытия stdin, если движок не задал своё время.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Процессы, запущенные этим экземпляром программы: через них закрывается stdin и узнаётся код
/// завершения. Остальное (PID, команда) лежит в PID-файле и видно другим экземплярам.
static OWNED: Mutex<BTreeMap<u32, Child>> = Mutex::new(BTreeMap::new());

fn with_owned<T>(pid: u32, f: impl FnOnce(&mut Child) -> Option<T>) -> Option<T> {
    OWNED.lock().ok()?.get_mut(&pid).and_then(f)
}

/// Держит ли этот экземпляр программы stdin процесса открытым.
pub fn holds_stdin(pid: u32) -> bool {
    with_owned(pid, |c| c.stdin.is_some().then_some(())).is_some()
}

/// Код завершения процесса, запущенного этим экземпляром. `None` — ещё работает или не наш.
pub fn exit_code(pid: u32) -> Option<i32> {
    with_owned(pid, |c| c.try_wait().ok().flatten()?.code())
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
    /// Имя exe: по нему и времени создания проверяется, что PID всё ещё наш процесс.
    image: String,
    /// Сколько ждать, пока процесс завершится сам после закрытия stdin.
    grace: Duration,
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
            grace: STOP_GRACE,
        }
    }

    pub fn with_grace(self, grace: Duration) -> Self {
        Self { grace, ..self }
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
        // в файлах прежних версий времени создания нет: там остаётся проверка по имени
        if v["created"].as_u64().is_some_and(|t| bflink_sys::process_created(pid) != Some(t)) {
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
        self.start_spec(&Spec {
            cmd: cmd.to_vec(),
            ..Spec::default()
        })
    }

    pub fn start_spec(&self, spec: &Spec) -> io::Result<u32> {
        if self.running().is_some() {
            return Err(io::Error::other(bflink_i18n::tr("уже запущено — сначала остановите")));
        }
        let cmd = &spec.cmd;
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
            .stdin(if spec.hold_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(file.try_clone()?)
            .stderr(file)
            .envs(spec.env.iter().map(|(k, v)| (k, v)));
        for name in spec.env_remove {
            command.env_remove(name);
        }
        let cwd = spec.cwd.as_deref().or_else(|| Path::new(program).parent());
        if let Some(dir) = cwd.filter(|d| d.is_dir()) {
            command.current_dir(dir);
        }
        let mut child = command.spawn()?;
        let pid = child.id();
        let state = json!({
            "pid": pid,
            "created": bflink_sys::process_created(pid),
            "started_at": now(),
            "cmd": cmd,
        });
        if let Err(e) = fs::write(self.state_path(), state.to_string()) {
            // без PID-файла процесс некому было бы остановить
            let _ = child.kill();
            return Err(e);
        }
        if let Ok(mut owned) = OWNED.lock() {
            owned.retain(|_, c| matches!(c.try_wait(), Ok(None)));
            owned.insert(pid, child);
        }
        Ok(pid)
    }

    /// Сначала просит завершиться (закрывает stdin, если держал его открытым), потом завершает
    /// процесс вместе с потомками. `Ok(false)` — останавливать было нечего.
    pub fn stop(&self) -> io::Result<bool> {
        let stopped = match self.running() {
            Some(r) => {
                let asked = with_owned(r.pid, |c| c.stdin.take()).is_some();
                if !(asked && self.wait_exit(self.grace)) {
                    self.kill(&r)?;
                }
                true
            }
            None => false,
        };
        match fs::remove_file(self.state_path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(stopped),
        }
    }

    fn kill(&self, r: &Running) -> io::Result<bool> {
        match self.created() {
            Some(created) => bflink_sys::stop_tree(r.pid, created),
            None => bflink_sys::stop_process(r.pid, &self.image),
        }
    }

    /// Время создания процесса из PID-файла.
    fn created(&self) -> Option<u64> {
        let text = fs::read_to_string(self.state_path()).ok()?;
        serde_json::from_str::<Value>(&text).ok()?["created"].as_u64()
    }

    /// Ждёт, пока процесс завершится сам.
    pub fn wait_exit(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while self.running().is_some() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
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
    fn a_process_with_another_creation_time_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let managed = Managed::new(dir.path().into(), "ping", "PING.EXE");
        let pid = managed.start(&ping()).unwrap();
        let ours = fs::read_to_string(managed.state_path()).unwrap();
        let mut v: Value = serde_json::from_str(&ours).unwrap();
        // PID достался другому ping
        v["created"] = json!(v["created"].as_u64().unwrap() - 1);
        fs::write(managed.state_path(), v.to_string()).unwrap();
        assert!(managed.running().is_none());
        assert!(!managed.stop().unwrap());
        assert!(bflink_sys::process_running(pid, "PING.EXE"));
        // файл прежней версии: времени создания в нём нет, процесс узнаётся по имени
        v.as_object_mut().unwrap().remove("created");
        fs::write(managed.state_path(), v.to_string()).unwrap();
        assert_eq!(managed.running().map(|r| r.pid), Some(pid));
        assert!(managed.stop().unwrap());
    }

    #[test]
    fn environment_reaches_the_process_but_not_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let managed = Managed::new(dir.path().into(), "cmd", "cmd.exe");
        let shell = std::env::var("ComSpec").unwrap();
        let spec = Spec {
            cmd: vec![shell, "/c".into(), "cd & if defined BF_TEST_KEY echo есть".into()],
            cwd: Some(dir.path().into()),
            env: vec![("BF_TEST_KEY", "совсем-секрет".into())],
            ..Spec::default()
        };
        let pid = managed.start_spec(&spec).unwrap();
        assert!(managed.wait_exit(Duration::from_secs(10)));
        assert_eq!(exit_code(pid), Some(0));
        let log = managed.log_tail(10);
        let folder = dir.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(log.contains(&folder) && log.lines().count() == 3, "{log}");
        let state = fs::read_to_string(managed.state_path()).unwrap();
        assert!(!log.contains("совсем-секрет") && !state.contains("совсем-секрет"));
    }

    #[test]
    fn port_is_read_from_both_forms() {
        let r = |cmd: &[&str]| Running {
            name: "x",
            pid: 1,
            started_at: 0.0,
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
        };
        assert_eq!(r(&["a", "--port", "81"]).port(), Some(81));
        assert_eq!(r(&["a", "--addr", "127.0.0.1:82"]).port(), Some(82));
        assert_eq!(r(&["a"]).port(), None);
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
