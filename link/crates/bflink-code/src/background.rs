//! Фоновые команды агента: серверы разработки, сборка с отслеживанием изменений и другое, что
//! не заканчивается само.
//!
//! Команда живёт дольше хода, но не дольше программы. На Windows процессы собраны в объект
//! задания (Job Object), который закрывает их вместе с программой, даже если она упала;
//! [`shutdown`] делает то же при обычном выходе.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::util::{configure_no_window, decode_text_bytes, kill_process_tree};

/// Сколько команд одновременно держит одна сессия.
const MAX_JOBS: usize = 6;
/// Сколько последнего вывода хранится.
const KEEP: usize = 128 * 1024;

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    /// Сколько байт в начале `bytes` уже отдано модели.
    read: usize,
    skipped: bool,
}

struct Job {
    id: String,
    session: String,
    command: String,
    child: Child,
    started: Instant,
    output: Arc<Mutex<Output>>,
    exit: Option<i32>,
    #[cfg(windows)]
    _group: Option<group::Group>,
}

impl Job {
    fn poll(&mut self) -> Option<i32> {
        if self.exit.is_none() {
            self.exit = self.child.try_wait().ok().flatten().map(|s| s.code().unwrap_or(-1));
        }
        self.exit
    }

    fn state(&mut self) -> String {
        match self.poll() {
            Some(code) => format!("finished, exit={code}"),
            None => format!("running, {} s", self.started.elapsed().as_secs()),
        }
    }

    fn kill(&mut self) {
        if self.poll().is_none() {
            kill_process_tree(&mut self.child);
        }
    }
}

/// Сведения о фоновой команде для интерфейса.
#[derive(Debug, Clone)]
pub struct JobInfo {
    pub id: String,
    pub command: String,
    pub running: bool,
    pub seconds: u64,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());

fn jobs() -> MutexGuard<'static, Vec<Job>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Запускает команду PowerShell в фоне и возвращает её номер.
pub fn start(session: &str, command: &str, dir: &Path) -> Result<String, String> {
    let mut all = jobs();
    if all.iter_mut().filter(|j| j.session == session).filter_map(|j| j.poll().is_none().then_some(())).count() >= MAX_JOBS {
        return Err(bflink_i18n::tr("Слишком много фоновых команд: сначала остановите лишние (shell_stop)").into());
    }
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", command])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| bflink_i18n::trs(format!("Не удалось запустить powershell: {e}")))?;
    #[cfg(windows)]
    let group = group::Group::of(&child);
    let output = Arc::new(Mutex::new(Output::default()));
    for pipe in [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let out = output.clone();
        std::thread::spawn(move || pump(pipe, &out));
    }
    let number = all.iter().filter(|j| j.session == session).filter_map(|j| j.id[1..].parse::<u32>().ok()).max().unwrap_or(0) + 1;
    let id = format!("b{number}");
    all.push(Job {
        id: id.clone(),
        session: session.into(),
        command: command.into(),
        child,
        started: Instant::now(),
        output,
        exit: None,
        #[cfg(windows)]
        _group: group,
    });
    Ok(id)
}

fn pump(mut pipe: Box<dyn Read + Send>, out: &Mutex<Output>) {
    let mut buf = [0u8; 8192];
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        o.bytes.extend_from_slice(&buf[..n]);
        // выбрасываем сразу половину: сдвигать буфер на каждой строке дорого
        if o.bytes.len() > KEEP {
            let cut = o.bytes.len() - KEEP / 2;
            o.bytes.drain(..cut);
            o.skipped |= cut > o.read;
            o.read = o.read.saturating_sub(cut);
        }
    }
}

fn unknown(all: &[Job], session: &str, id: &str) -> String {
    let own: Vec<&str> = all.iter().filter(|j| j.session == session).map(|j| j.id.as_str()).collect();
    format!("{} {id} [{}]", bflink_i18n::tr("Нет фоновой команды с номером"), own.join(", "))
}

/// Новый вывод команды с прошлого чтения и её состояние. Чужие сессии недоступны.
pub fn output(session: &str, id: &str) -> Result<String, String> {
    let mut all = jobs();
    let Some(pos) = all.iter().position(|j| j.session == session && j.id == id.trim()) else {
        return Err(unknown(&all, session, id));
    };
    let job = &mut all[pos];
    let state = job.state();
    let mut o = job.output.lock().unwrap_or_else(|e| e.into_inner());
    let text = decode_text_bytes(&o.bytes[o.read..]);
    let skipped = if std::mem::take(&mut o.skipped) { "[… earlier output skipped …]\n" } else { "" };
    o.read = o.bytes.len();
    let text = text.trim_end();
    Ok(format!("{id}: {state}\n{skipped}{}", if text.is_empty() { "(no new output)" } else { text }))
}

/// Останавливает команду вместе с её процессами; возвращает последний вывод.
pub fn stop(session: &str, id: &str) -> Result<String, String> {
    {
        let mut all = jobs();
        let Some(pos) = all.iter().position(|j| j.session == session && j.id == id.trim()) else {
            return Err(unknown(&all, session, id));
        };
        all[pos].kill();
        all[pos].poll();
    }
    let last = output(session, id)?;
    jobs().retain(|j| !(j.session == session && j.id == id.trim()));
    Ok(last)
}

pub fn list(session: &str) -> Vec<JobInfo> {
    jobs()
        .iter_mut()
        .filter(|j| j.session == session)
        .map(|j| JobInfo { id: j.id.clone(), command: j.command.clone(), running: j.poll().is_none(), seconds: j.started.elapsed().as_secs() })
        .collect()
}

/// Останавливает команды удалённой сессии.
pub fn stop_session(session: &str) {
    let mut all = jobs();
    all.iter_mut().filter(|j| j.session == session).for_each(Job::kill);
    all.retain(|j| j.session != session);
}

/// Останавливает все фоновые команды; вызывается при выходе из программы.
pub fn shutdown() {
    let mut all = jobs();
    all.iter_mut().for_each(Job::kill);
    all.clear();
}

#[cfg(windows)]
mod group {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// Процессы команды: система завершает их, когда закрывается последний дескриптор задания,
    /// в том числе при аварийном завершении программы.
    pub struct Group(HANDLE);

    // SAFETY: дескриптор задания не привязан к потоку, которым создан.
    unsafe impl Send for Group {}

    impl Group {
        pub fn of(child: &Child) -> Option<Self> {
            // SAFETY: все указатели нулевые или ведут на живую структуру нужного размера,
            // дескриптор процесса принадлежит `child`.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                let group = Self(job);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
                    && AssignProcessToJobObject(job, child.as_raw_handle()) != 0;
                ok.then_some(group)
            }
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // SAFETY: дескриптор открыт в `of` и закрывается один раз.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::time::Duration;

    use super::*;

    fn wait(session: &str, id: &str, what: &str) -> String {
        let mut seen = String::new();
        for _ in 0..200 {
            seen.push_str(&output(session, id).unwrap());
            if seen.contains(what) {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("нет «{what}» в {seen}");
    }

    #[test]
    fn output_is_read_in_parts_and_stop_ends_the_tree() {
        let dir = std::env::temp_dir();
        let id = start("bg-a", "'first'; $c = Start-Process ping -ArgumentList '-n 600 127.0.0.1' -PassThru -WindowStyle Hidden; \"pid=$($c.Id)\"; Wait-Process $c.Id", &dir).unwrap();
        assert_eq!(id, "b1");
        let seen = wait("bg-a", &id, "pid=");
        assert!(seen.contains("first"));
        assert!(output("bg-a", &id).unwrap().contains("(no new output)"));
        assert!(output("bg-b", &id).is_err(), "чужая сессия не видит команду");
        assert!(list("bg-a")[0].running);
        let pid = seen.split("pid=").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
        assert!(stop("bg-a", &id).unwrap().contains("finished"));
        assert!(list("bg-a").is_empty());
        std::thread::sleep(Duration::from_millis(300));
        let left = Command::new("tasklist").args(["/fi", &format!("PID eq {pid}"), "/nh"]).output().unwrap();
        assert!(!String::from_utf8_lossy(&left.stdout).contains(&pid), "потомок остался");
    }

    #[test]
    fn finished_command_keeps_its_output() {
        let id = start("bg-c", "'done text'; exit 3", &std::env::temp_dir()).unwrap();
        let seen = wait("bg-c", &id, "exit=3");
        assert!(seen.contains("done text") || output("bg-c", &id).unwrap().contains("done text"));
        stop_session("bg-c");
        assert!(output("bg-c", &id).is_err());
    }
}
