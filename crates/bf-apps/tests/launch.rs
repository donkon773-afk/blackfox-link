//! Настоящий запуск: дочерняя программа — копия этого же теста под своим именем.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use bf_apps::manifest::SCHEMA;
use bf_apps::{AppState, LaunchError, Manifest, Refusal, launch, load_dir, probe};
use serde_json::json;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

/// Программа-пример: записывает рядом с собой, что ей передали, и ждёт.
#[test]
#[ignore = "дочерняя программа, запускается другими тестами"]
fn sample_program() {
    let cwd = std::env::current_dir().unwrap();
    let env: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    std::fs::write(cwd.join("started.json"), json!({"env": env}).to_string()).unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

/// Помощник: запускает программу из чужого задания (job) и выходит.
#[test]
#[ignore = "дочерняя программа, запускается другими тестами"]
fn launcher_in_job() {
    let dir = std::env::var("BF_APPS_TEST_DIR").unwrap();
    // задание назначают сразу после старта: ждём, чтобы запуск точно был уже внутри него
    while !Path::new(&dir).join("go").exists() {
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = launch(&load_dir(Path::new(&dir)).apps, "sample", false).unwrap();
    std::fs::write(Path::new(&dir).join("pid.txt"), pid.to_string()).unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

struct Sample {
    dir: tempfile::TempDir,
    pid: Option<u32>,
}

impl Sample {
    fn new(name: &str, policy: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(format!("{name}.exe"));
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let m = json!({"schema": SCHEMA, "id": "sample", "title": "Sample", "exe": exe,
            "args": ["--ignored", "--exact", "sample_program"], "launch": {"policy": policy}});
        std::fs::write(dir.path().join("sample.json"), m.to_string()).unwrap();
        Self { dir, pid: None }
    }

    fn apps(&self) -> Vec<Manifest> {
        load_dir(self.dir.path()).apps
    }

    fn wait_file(&self, name: &str) -> String {
        let started = Instant::now();
        loop {
            match std::fs::read_to_string(self.dir.path().join(name)) {
                Ok(s) if !s.is_empty() => return s,
                _ => assert!(started.elapsed() < Duration::from_secs(20), "нет файла {name}"),
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

fn alive(pid: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return false;
        }
        let running = WaitForSingleObject(h, 0) != 0;
        CloseHandle(h);
        running
    }
}

impl Drop for Sample {
    fn drop(&mut self) {
        let Some(pid) = self.pid else { return };
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                WaitForSingleObject(h, 5000);
                CloseHandle(h);
            }
        }
    }
}

#[test]
fn a_program_starts_once_in_its_folder_without_our_keys() {
    let mut s = Sample::new("bf-apps-sample-a", "confirm");
    // SAFETY: другие тесты этого файла читают окружение только своих процессов
    unsafe { std::env::set_var("DEMO_API_KEY", "ключ") };
    assert_eq!(launch(&s.apps(), "sample", false), Err(LaunchError::NeedsConfirm));
    assert_eq!(launch(&s.apps(), "other", true), Err(LaunchError::Unknown));
    let pid = launch(&s.apps(), "sample", true).unwrap();
    s.pid = Some(pid);
    // рабочая папка — папка программы
    let started: serde_json::Value = serde_json::from_str(&s.wait_file("started.json")).unwrap();
    let env: Vec<&str> = started["env"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(!env.contains(&"DEMO_API_KEY"));
    assert!(env.iter().any(|k| k.eq_ignore_ascii_case("SystemRoot")));

    let st = probe::probe(&s.apps()[0]);
    assert_eq!((st.state, st.pid), (AppState::Running, Some(pid)));
    let again = launch(&s.apps(), "sample", true);
    assert!(matches!(again, Err(LaunchError::Refused(Refusal::Running, _))), "{again:?}");
}

#[test]
fn a_program_outlives_the_job_of_its_launcher() {
    let mut s = Sample::new("bf-apps-sample-b", "user");
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut limit: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        // выход из задания не разрешён — как у программ, запускающих агентов
        limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = size_of_val(&limit) as u32;
        assert_ne!(SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limit).cast(), size), 0);
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "launcher_in_job"])
            .env("BF_APPS_TEST_DIR", s.dir.path())
            .spawn()
            .unwrap();
        use std::os::windows::io::AsRawHandle;
        assert_ne!(AssignProcessToJobObject(job, helper.as_raw_handle().cast()), 0);
        std::fs::write(s.dir.path().join("go"), "1").unwrap();
        let pid: u32 = s.wait_file("pid.txt").parse().unwrap();
        s.pid = Some(pid);
        s.wait_file("started.json");
        // закрыли задание — запускавший погиб, программа осталась
        CloseHandle(job);
        helper.wait().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(alive(pid));
    }
}
