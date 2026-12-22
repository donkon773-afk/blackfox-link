//! Состояние программы: по списку процессов и по тому, кто слушает её порт.
//!
//! `classify` — чистая функция от наблюдений: на ней сверяются Rust и Python
//! (`tests/fixtures/app-v1.json`). Соединений с портами нет, кроме проверки `http`.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

use serde::Serialize;

use crate::manifest::{HealthKind, Manifest, Policy, file_name, local_url};
use crate::win;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AppState {
    Running,
    Stopped,
    /// Порт держит посторонняя программа или запущена другая копия этой.
    Foreign,
    /// Файла программы нет.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub state: AppState,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    /// Чей это процесс: важно, когда порт занят чужой программой.
    pub name: String,
    /// Ответ по `health.url`; `None` — не проверяли.
    pub health: Option<bool>,
}

impl Status {
    fn of(state: AppState) -> Self {
        Self { state, pid: None, port: None, name: String::new(), health: None }
    }
}

#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// `None` — путь закрыт: процесс запущен с правами администратора.
    pub path: Option<String>,
    pub session: u32,
}

/// Что видно сейчас на этом ПК.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Сеанс Windows, в котором работаем мы.
    pub session: u32,
    pub processes: Vec<Proc>,
    /// `(порт, PID)`; один порт могут слушать двое на разных адресах.
    pub listeners: Vec<(u16, u32)>,
}

impl Snapshot {
    /// Один снимок на все программы: пути нужны только у процессов с их именами.
    pub fn take(apps: &[Manifest]) -> Self {
        let mut processes = win::processes();
        for p in &mut processes {
            let mut same_name = apps.iter().filter(|m| m.process.eq_ignore_ascii_case(&p.name)).peekable();
            if same_name.peek().is_none() {
                continue;
            }
            p.path = win::process_path(p.pid);
            p.session = win::session_of(p.pid);
            // одну папку можно назвать по-разному (subst, ссылка): приводим к записи манифеста
            if let Some(path) = &p.path {
                let real = std::fs::canonicalize(path).ok();
                if let Some(m) = same_name.find(|m| real.is_some() && std::fs::canonicalize(&m.exe).ok() == real) {
                    p.path = Some(m.exe.clone());
                }
            }
        }
        Self { session: win::session_of(std::process::id()), processes, listeners: win::listeners() }
    }

    fn process(&self, pid: u32) -> Option<&Proc> {
        self.processes.iter().find(|p| p.pid == pid)
    }

    /// Порт программы, который слушает она сама или запущенный ею процесс.
    fn port_of(&self, m: &Manifest, pid: u32) -> Option<u16> {
        let ours = |owner: u32| {
            let mut at = owner;
            // PID переиспользуются, и цепочка родителей может замкнуться: дальше восьми не идём
            for _ in 0..8 {
                if at == pid {
                    return true;
                }
                match self.process(at) {
                    Some(p) => at = p.ppid,
                    None => return false,
                }
            }
            false
        };
        m.ports.iter().copied().find(|port| self.listeners.iter().any(|(p, owner)| p == port && ours(*owner)))
    }
}

pub(crate) fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s = s.replace('/', "\\");
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_lowercase()
    };
    norm(a) == norm(b)
}

/// Состояние программы по снимку.
pub fn classify(m: &Manifest, seen: &Snapshot, exe_exists: bool) -> Status {
    let named = |p: &&Proc| p.name.eq_ignore_ascii_case(&m.process);
    let ours = |p: &Proc| match &p.path {
        Some(path) => m.exe.is_empty() || same_path(path, &m.exe),
        None => true,
    };
    let found = |state, p: &Proc, port| Status { state, pid: Some(p.pid), port, name: p.name.clone(), health: None };
    // Имя процесса указывает на программу, только если это её собственный файл: под именем
    // pythonw.exe работают десятки разных сценариев, их различает порт.
    let by_name = matches!(m.health.kind, HealthKind::Process | HealthKind::OnepcDpapi)
        || (!m.exe.is_empty() && m.args.is_empty() && file_name(&m.exe).eq_ignore_ascii_case(&m.process));
    let mut foreign = None;
    if by_name {
        let mut mine: Vec<&Proc> =
            seen.processes.iter().filter(named).filter(|p| p.session == seen.session).collect();
        mine.sort_by_key(|p| p.pid);
        if let Some(p) = mine.iter().find(|p| !ours(p)) {
            foreign = Some(found(AppState::Foreign, p, None));
        }
        mine.retain(|p| ours(p));
        // главный — тот, кого запустил не такой же процесс
        let main = mine.iter().find(|p| !mine.iter().any(|q| q.pid == p.ppid)).or(mine.first());
        if let Some(p) = main {
            return found(AppState::Running, p, seen.port_of(m, p.pid));
        }
    }
    if m.health.kind != HealthKind::Process {
        for port in &m.ports {
            for (_, owner) in seen.listeners.iter().filter(|(p, _)| p == port) {
                let Some(p) = seen.process(*owner) else { continue };
                if named(&p) && ours(p) {
                    return found(AppState::Running, p, Some(*port));
                }
                foreign.get_or_insert_with(|| found(AppState::Foreign, p, Some(*port)));
            }
        }
    }
    foreign.unwrap_or_else(|| {
        Status::of(if m.exe.is_empty() || exe_exists { AppState::Stopped } else { AppState::Missing })
    })
}

/// Состояние по готовому снимку, с ответом по HTTP, если манифест его просит.
pub fn status(m: &Manifest, seen: &Snapshot) -> Status {
    let mut st = classify(m, seen, std::path::Path::new(&m.exe).is_file());
    if st.state == AppState::Running && m.health.kind == HealthKind::Http {
        st.health = Some(http_ok(&m.health.url));
    }
    st
}

/// Состояние одной программы прямо сейчас.
pub fn probe(m: &Manifest) -> Status {
    status(m, &Snapshot::take(std::slice::from_ref(m)))
}

/// Отвечает ли адрес этого ПК кодом 2xx. Своими руками: ради одной строки ответа
/// HTTP-клиент не нужен, а манифест не должен уметь ходить в сеть.
fn http_ok(url: &str) -> bool {
    const LIMIT: Duration = Duration::from_millis(700);
    let ask = || -> Option<bool> {
        let (host, port, path) = local_url(url)?;
        let addr = SocketAddr::new(host.parse::<IpAddr>().ok()?, port);
        let mut s = TcpStream::connect_timeout(&addr, LIMIT).ok()?;
        s.set_read_timeout(Some(LIMIT)).ok()?;
        s.set_write_timeout(Some(LIMIT)).ok()?;
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").ok()?;
        let mut head = [0u8; 12];
        s.read_exact(&mut head).ok()?;
        Some(head.starts_with(b"HTTP/1.") && head[8] == b' ' && head[9] == b'2')
    };
    ask().unwrap_or(false)
}

/// Почему программу отсюда не открыть.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Refusal {
    Never,
    Protected,
    Running,
    Foreign,
    Missing,
}

/// `None` — открыть можно (возможно, после вопроса).
pub fn refusal(m: &Manifest, st: &Status) -> Option<Refusal> {
    if m.launch.policy == Policy::Never || !m.open.exe {
        return Some(Refusal::Never);
    }
    if m.protected {
        return Some(Refusal::Protected);
    }
    match st.state {
        AppState::Stopped => None,
        AppState::Running => Some(Refusal::Running),
        AppState::Foreign => Some(Refusal::Foreign),
        AppState::Missing => Some(Refusal::Missing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn http_health_reads_the_status_line() {
        for (reply, want) in [
            ("HTTP/1.1 200 OK\r\n\r\n", true),
            ("HTTP/1.0 204 No Content\r\n\r\n", true),
            ("HTTP/1.1 503 Busy\r\n\r\n", false),
            ("junk", false),
        ] {
            let srv = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = srv.local_addr().unwrap().port();
            let t = std::thread::spawn(move || {
                let (mut s, _) = srv.accept().unwrap();
                let _ = s.read(&mut [0u8; 512]);
                s.write_all(reply.as_bytes()).unwrap();
            });
            assert_eq!(http_ok(&format!("http://127.0.0.1:{port}/health")), want, "{reply}");
            t.join().unwrap();
        }
        assert!(!http_ok("http://example.com/"));
    }

    #[test]
    fn snapshot_finds_this_process_and_its_port() {
        let srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = srv.local_addr().unwrap().port();
        let exe = std::env::current_exe().unwrap();
        let m = Manifest::parse(
            &serde_json::json!({"schema": crate::manifest::SCHEMA, "id": "me", "title": "Me",
                "exe": exe.to_string_lossy(), "ports": [port], "health": {"kind": "tcp"}})
            .to_string(),
        )
        .unwrap();
        let st = probe(&m);
        assert_eq!((st.state, st.pid, st.port), (AppState::Running, Some(std::process::id()), Some(port)));
        assert_eq!(refusal(&m, &st), Some(Refusal::Running));
    }
}
