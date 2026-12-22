//! Те же проверки, что у Python-версии (`tests/test_bfcode.py`), плюс то, что важно в Rust.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use bflink_code::{is_loopback, mentions, run, Error, Hooks, Message, Project};
use serde_json::{json, Value};

struct Fixture {
    _dir: tempfile::TempDir,
    project: Project,
    file: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("demo.py");
    fs::write(&file, b"x = 1\r\ny = 2\r\n").unwrap();
    let project = Project::new(dir.path()).unwrap();
    Fixture {
        _dir: dir,
        project,
        file,
    }
}

fn read() -> Value {
    json!({"action": "read", "path": "demo.py"})
}

fn edit() -> Value {
    json!({"action": "edit", "path": "demo.py", "old": "x = 1", "new": "x = 3"})
}

fn never(_: &str, _: &str) -> bool {
    panic!("подтверждение не ожидалось")
}

/// Прогон с готовыми ответами модели. Возвращает итог и строки для пользователя.
fn drive(
    project: &mut Project,
    task: &str,
    replies: Vec<String>,
    approve: &mut dyn FnMut(&str, &str) -> bool,
    stopped: &dyn Fn() -> bool,
) -> (Result<String, String>, Vec<String>) {
    let mut replies = replies.into_iter();
    let mut reply = |_: &[Message]| Ok(replies.next().expect("ответы модели кончились"));
    let mut events = Vec::new();
    let mut emit = |e: String| events.push(e);
    let result = run(
        project,
        task,
        Hooks {
            reply: &mut reply,
            emit: &mut emit,
            approve,
            stopped,
        },
        false,
    );
    (result, events)
}

fn actions(list: &[Value]) -> Vec<String> {
    list.iter().map(Value::to_string).collect()
}

#[test]
fn multi_step() {
    let mut f = fixture();
    let previews = RefCell::new(Vec::new());
    let mut approve = |_: &str, d: &str| {
        previews.borrow_mut().push(d.to_string());
        true
    };
    let replies = actions(&[read(), edit(), json!({"action": "done", "message": "ok"})]);
    let (result, _) = drive(&mut f.project, "fix", replies, &mut approve, &|| false);
    assert_eq!(result.unwrap(), "ok\nЗаписаны файлы: demo.py Тесты не запускались.");
    assert!(previews.borrow()[0].contains("+x = 3"));
    assert_eq!(fs::read(&f.file).unwrap(), b"x = 3\r\ny = 2\r\n");
}

#[test]
fn refusal() {
    let mut f = fixture();
    let (result, _) = drive(
        &mut f.project,
        "fix @demo.py",
        actions(&[edit()]),
        &mut |_, _| false,
        &|| false,
    );
    assert!(result.unwrap().contains("отклонена"));
    assert!(fs::read_to_string(&f.file).unwrap().contains("x = 1"));
}

#[test]
fn no_blind_edit() {
    let mut f = fixture();
    let err = f.project.execute(&edit(), &mut never, false).unwrap_err();
    assert_eq!(err, Error::Bad("Сначала перечитайте файл".into()));
}

#[test]
fn conflict() {
    let mut f = fixture();
    f.project.execute(&read(), &mut never, false).unwrap();
    let file = f.file.clone();
    let mut overwrite = |_: &str, _: &str| {
        fs::write(&file, "external").unwrap();
        true
    };
    assert!(f.project.execute(&edit(), &mut overwrite, false).is_err());
    assert_eq!(fs::read_to_string(&f.file).unwrap(), "external");
}

/// Второе, короткое имя файла (`ENV~1`) открывает его в обход списка закрытых имён.
#[test]
#[cfg(windows)]
fn short_names_do_not_open_closed_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".env"), "KEY=1").unwrap();
    fs::write(dir.path().join("report~1.txt"), "отчёт").unwrap();
    let p = Project::new(dir.path()).unwrap();
    assert!(p.path("report~1.txt").is_ok(), "обычное имя с тильдой");
    assert!(p.path("new~1.txt").is_ok(), "файла ещё нет");
    if !dir.path().join("ENV~1").exists() {
        eprintln!("пропущено: на этом диске нет коротких имён");
        return;
    }
    assert!(p.path("ENV~1").is_err() && p.path("env~1").is_err());
}

#[test]
fn paths() {
    let f = fixture();
    let absolute = f.file.to_string_lossy().into_owned();
    for name in [
        "../other",
        ".env.local",
        ".git/config",
        "a.key",
        "demo.py:hidden",
        absolute.as_str(),
        "sub/../../outside",
        "nul",
        "con.txt",
        "COM1",
        "/etc/passwd",
        r"\\server\share\x",
        "trailing.",
    ] {
        assert!(f.project.path(name).is_err(), "{name} должен быть запрещён");
    }
    assert!(f.project.path("sub/ok.txt").is_ok());
    assert!(f.project.path("./demo.py").is_ok());
}

#[cfg(windows)]
#[test]
fn junction_is_refused() {
    let f = fixture();
    let outside = tempfile::tempdir().unwrap();
    let link = f.project.root().join("link");
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(outside.path())
        .output()
        .is_ok_and(|o| o.status.success());
    if ok {
        assert_eq!(
            f.project.path("link/x.txt").unwrap_err(),
            Error::Bad("Ссылки запрещены".into())
        );
    }
}

#[test]
fn readonly() {
    let mut f = fixture();
    for request in [
        edit(),
        json!({"action": "create"}),
        json!({"action": "test", "runner": "pytest"}),
    ] {
        let err = f.project.execute(&request, &mut never, true).unwrap_err();
        assert_eq!(err, Error::Bad("Только чтение".into()));
    }
}

#[test]
fn search_and_create() {
    let mut f = fixture();
    let create = json!({"action": "create", "path": "sub/one.txt", "content": "hello"});
    f.project.execute(&create, &mut |_, _| true, false).unwrap();
    fs::write(f.project.root().join(".env"), "hello").unwrap();
    let search = json!({"action": "search", "query": "hello"});
    assert_eq!(
        f.project.execute(&search, &mut never, false).unwrap(),
        "sub/one.txt:1: hello"
    );
    // второй раз тот же файл не создаётся
    let again = f.project.execute(&create, &mut never, false).unwrap_err();
    assert_eq!(again, Error::Bad("Файл уже существует".into()));
}

#[test]
fn list_hides_secrets() {
    let mut f = fixture();
    fs::create_dir(f.project.root().join("src")).unwrap();
    fs::create_dir(f.project.root().join(".git")).unwrap();
    fs::write(f.project.root().join("id_rsa"), "secret").unwrap();
    let list = f
        .project
        .execute(&json!({"action": "list"}), &mut never, true)
        .unwrap();
    assert_eq!(list, "demo.py\nsrc/");
}

#[test]
fn cancel() {
    let mut f = fixture();
    let (result, _) = drive(&mut f.project, "fix", vec![], &mut never, &|| true);
    assert_eq!(result.unwrap(), "Остановлено");
}

#[test]
fn runner() {
    let python = std::env::var("BFCODE_PYTHON").unwrap_or_else(|_| "python".into());
    if std::process::Command::new(&python).arg("--version").output().is_err() {
        eprintln!("python не найден — проверка запуска тестов пропущена");
        return;
    }
    let mut f = fixture();
    let tests = f.project.root().join("tests");
    fs::create_dir(&tests).unwrap();
    fs::write(
        tests.join("test_demo.py"),
        "import unittest\nclass Demo(unittest.TestCase):\n    def test_x(self): self.assertTrue(True)\n",
    )
    .unwrap();
    let run = json!({"action": "test", "runner": "unittest"});
    let result = f.project.execute(&run, &mut |_, _| true, false).unwrap();
    assert!(result.contains("exit=0"), "{result}");
    assert!(result.contains("Ran 1 test"), "{result}");
}

#[test]
fn retry() {
    let mut f = fixture();
    let replies = vec![
        "bad json".to_string(),
        "<think>x</think>```json\n{\"action\":\"done\",\"message\":\"OK\"}\n```".to_string(),
    ];
    let (result, events) = drive(&mut f.project, "read @demo.py", replies, &mut never, &|| false);
    assert!(result.unwrap().starts_with("OK\n"));
    assert!(events.iter().any(|e| e.contains("Error:")));
    assert_eq!(events[0], "Прочитан demo.py");
}

#[test]
fn done_without_message() {
    let mut f = fixture();
    let replies = actions(&[read(), edit(), json!({"action": "done"})]);
    let (result, _) = drive(&mut f.project, "fix", replies, &mut |_, _| true, &|| false);
    assert!(result.unwrap().contains("Записаны файлы: demo.py"));
}

#[test]
fn answer_without_looking_is_flagged() {
    let mut f = fixture();
    let replies = actions(&[json!({"action": "done", "message": "42"})]);
    let (result, events) = drive(&mut f.project, "что в x?", replies, &mut never, &|| false);
    assert_eq!(result.unwrap(), "42\nBFCode не записывал файлы. Тесты не запускались.");
    assert!(events.iter().any(|e| e.contains("без просмотра")));
}

#[test]
fn answer_in_other_field_is_kept() {
    let mut f = fixture();
    let replies = actions(&[json!({"action": "done", "value": 42})]);
    let (result, _) = drive(&mut f.project, "@demo.py", replies, &mut never, &|| false);
    assert_eq!(result.unwrap(), "42\nBFCode не записывал файлы. Тесты не запускались.");
}

#[test]
fn step_limit() {
    let mut f = fixture();
    let replies = vec![read().to_string(); 20];
    let (result, _) = drive(&mut f.project, "loop", replies, &mut never, &|| false);
    assert!(result.unwrap_err().contains("Лимит 20 шагов"));
}

#[test]
fn mention_parsing() {
    assert_eq!(
        mentions("см. @a.py, @b/c.rs; и @a.py снова, но не mail@x.ru"),
        ["a.py", "b/c.rs"]
    );
    assert_eq!(mentions("Что в @demo.py? И в @x.rs)."), ["demo.py", "x.rs"]);
}

#[test]
fn only_local_models() {
    for ok in ["http://127.0.0.1:8080", "http://localhost:1234/", "http://[::1]:8080"] {
        assert!(is_loopback(ok), "{ok}");
    }
    for no in [
        "http://192.168.0.5:8080",
        "https://api.openai.com",
        "http://127.0.0.1.evil.com:80",
        "http://localhost@evil.com",
        // находка Codex: userinfo — для HTTP-клиента хост здесь evil.com
        "http://127.0.0.1:8080@evil.com",
        "http://[::1]evil.com:80",
        "http://127.0.0.1:80x",
        "http://127.0.0.1:8080/v1?x=@evil.com",
    ] {
        assert!(!is_loopback(no), "{no}");
    }
    // в запрос идёт адрес, собранный заново
    assert_eq!(
        bflink_code::loopback_base("http://LocalHost:1234/").as_deref(),
        Some("http://127.0.0.1:1234")
    );
}

#[test]
fn create_does_not_clobber_and_reads_are_capped() {
    let mut f = fixture();
    let big = "x".repeat(bflink_code::LIMIT as usize + 1);
    fs::write(f.project.root().join("big.txt"), &big).unwrap();
    let read_big = json!({"action": "read", "path": "big.txt"});
    assert!(f.project.execute(&read_big, &mut never, true).is_err());
    // файл появился, пока пользователь смотрел diff, — не затираем его
    let root = f.project.root().to_path_buf();
    let mut sneaky = |_: &str, _: &str| {
        fs::write(root.join("new.txt"), "чужое").unwrap();
        true
    };
    let create = json!({"action": "create", "path": "new.txt", "content": "моё"});
    let err = f.project.execute(&create, &mut sneaky, false).unwrap_err();
    assert_eq!(err, Error::Bad("Файл уже существует".into()));
    assert_eq!(fs::read_to_string(root.join("new.txt")).unwrap(), "чужое");
    // и временных файлов не осталось
    assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
}

#[test]
fn long_task_is_refused() {
    let mut f = fixture();
    let task = "а".repeat(12_001);
    let (result, _) = drive(&mut f.project, &task, vec![], &mut never, &|| false);
    assert!(result.unwrap_err().contains("Слишком много контекста"));
}

#[test]
fn stop_interrupts_tests() {
    let python = std::env::var("BFCODE_PYTHON").unwrap_or_else(|_| "python".into());
    if std::process::Command::new(&python).arg("--version").output().is_err() {
        return;
    }
    let f = fixture();
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut project = Project::new(f.project.root()).unwrap().stop_with(flag.clone());
    let tests = project.root().join("tests");
    fs::create_dir(&tests).unwrap();
    fs::write(
        tests.join("test_slow.py"),
        "import time, unittest\nclass S(unittest.TestCase):\n    def test(self): time.sleep(60)\n",
    )
    .unwrap();
    let stopper = {
        let flag = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(800));
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        })
    };
    let started = std::time::Instant::now();
    let run = json!({"action": "test", "runner": "unittest"});
    let err = project.execute(&run, &mut |_, _| true, false).unwrap_err();
    stopper.join().unwrap();
    assert_eq!(err, Error::Bad("Тесты остановлены".into()));
    assert!(started.elapsed().as_secs() < 10);
}

#[test]
fn test_result_is_reported_by_bfcode_not_the_model() {
    let python = std::env::var("BFCODE_PYTHON").unwrap_or_else(|_| "python".into());
    if std::process::Command::new(&python).arg("--version").output().is_err() {
        return;
    }
    let mut f = fixture();
    let tests = f.project.root().join("tests");
    fs::create_dir(&tests).unwrap();
    fs::write(
        tests.join("test_bad.py"),
        "import unittest\nclass B(unittest.TestCase):\n    def test(self): self.fail()\n",
    )
    .unwrap();
    // модель «уверяет», что всё прошло, но итог показывает настоящий код выхода
    let replies = actions(&[
        json!({"action": "test", "runner": "unittest"}),
        json!({"action": "done", "message": "Тесты прошли успешно."}),
    ]);
    let (result, _) = drive(&mut f.project, "run", replies, &mut |_, _| true, &|| false);
    assert!(result.unwrap().ends_with("Тесты запускались: exit=1."));
}
