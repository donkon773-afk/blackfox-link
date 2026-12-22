//! Общие утилиты: время, идентификаторы, хеши, атомарная запись, кодировки, процессы.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Корневая папка данных BFCode (`%APPDATA%\BlackFoxLink\bfcode` или `$BFLINK_HOME\bfcode`).
pub fn bfcode_home() -> PathBuf {
    bflink_core::paths::home_dir().join("bfcode")
}

/// Первые `n` символов UTF-8 строки.
pub fn clip_chars(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// Текущее время в секундах от эпохи Unix.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Текущее время в миллисекундах от эпохи Unix.
pub fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// Форматирует Unix timestamp в компактный UTC `YYYY-MM-DD HH:MM`.
pub fn format_ts(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    // Алгоритм Говарда Хиннанта: дни от 1970-01-01 -> (год, месяц, день).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// Короткий уникальный идентификатор (без внешних генераторов).
pub fn new_id(prefix: &str) -> String {
    let ms = now_millis() as u64;
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut h = Sha256::new();
    h.update(ms.to_le_bytes());
    h.update(seq.to_le_bytes());
    h.update(pid.to_le_bytes());
    h.update(prefix.as_bytes());
    let digest = h.finalize();
    let hex = hex_encode(&digest[..5]);
    if prefix.is_empty() {
        hex
    } else {
        format!("{prefix}-{hex}")
    }
}

/// 256-битный случайный токен в hex (из `SystemTime`, `pid`, `ID_SEQ` и адреса стека/ОС-энтропии).
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    let filled = fill_os_random(&mut bytes);
    if !filled {
        let mut h = Sha256::new();
        h.update(now_millis().to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        h.update(ID_SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        h.update((&bytes as *const _ as usize).to_le_bytes());
        bytes.copy_from_slice(&h.finalize());
    }
    hex_encode(&bytes)
}

#[cfg(windows)]
fn fill_os_random(out: &mut [u8]) -> bool {
    #[link(name = "advapi32")]
    extern "system" {
        fn SystemFunction036(buf: *mut u8, len: u32) -> u8;
    }
    // RtlGenRandom — встроенная крипто-функция Windows (advapi32).
    unsafe { SystemFunction036(out.as_mut_ptr(), out.len() as u32) != 0 }
}

#[cfg(not(windows))]
fn fill_os_random(out: &mut [u8]) -> bool {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(out))
        .is_ok()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex_encode(&h.finalize())
}

/// Атомарная запись файла (через временный файл в той же папке).
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Сбрасывает `CREATE_NO_WINDOW` на Windows, чтобы фоновые CLI-инструменты не мигали консолью.
pub fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Результат запуска внешней команды.
#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && !self.cancelled && self.code == 0
    }

    pub fn combined(&self) -> String {
        let mut out = String::new();
        if !self.stdout.is_empty() {
            out.push_str(&self.stdout);
        }
        if !self.stderr.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&self.stderr);
        }
        out
    }
}

/// Завершает процесс вместе с потомками.
pub fn kill_process_tree(child: &mut Child) -> bool {
    #[cfg(windows)]
    let tree = {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_no_window(&mut cmd);
        cmd.status().is_ok_and(|s| s.success())
    };
    #[cfg(not(windows))]
    let tree = true;
    let exited = matches!(child.try_wait(), Ok(Some(_)));
    let _ = child.kill();
    let _ = child.wait();
    tree || exited
}

/// Сколько ждать конца вывода после завершения программы: запущенный ею и ещё живой процесс
/// держит тот же канал открытым, и без предела команда ждала бы его.
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// Запускает команду с таймаутом, отменой и ограничением чтения stdout/stderr.
pub fn run_cmd(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> Result<CmdOutput, String> {
    run_cmd_env(program, args, cwd, &[], stdin_bytes, timeout, stop)
}

/// То же, что [`run_cmd`], с дополнительными переменными окружения для процесса.
pub fn run_cmd_env(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &[(String, String)],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> Result<CmdOutput, String> {
    let mut cmd = Command::new(program);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    configure_no_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| bflink_i18n::trs(format!("Не удалось запустить {program}: {e}")))?;
    if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        let bytes = bytes.to_vec();
        // программа, которая не читает ввод, остановила бы запись до таймаута и «Стоп»
        std::thread::spawn(move || stdin.write_all(&bytes));
    }
    let (stdout_bytes, out_reader) = read_pipe_capped(child.stdout.take(), 256 * 1024);
    let (stderr_bytes, err_reader) = read_pipe_capped(child.stderr.take(), 128 * 1024);
    let started = Instant::now();
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {}
            Err(_) => break None,
        }
        if stop.is_some_and(|f| f.load(Ordering::Relaxed)) {
            cancelled = true;
            kill_process_tree(&mut child);
            break None;
        }
        if started.elapsed() > timeout {
            timed_out = true;
            kill_process_tree(&mut child);
            break None;
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let ended = Instant::now();
    while !(out_reader.is_finished() && err_reader.is_finished()) && ended.elapsed() < PIPE_GRACE {
        std::thread::sleep(Duration::from_millis(5));
    }
    let text = |bytes: &Mutex<Vec<u8>>| decode_text_bytes(&bytes.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(CmdOutput {
        code: status.and_then(|s| s.code()).unwrap_or(-1),
        stdout: text(&stdout_bytes),
        stderr: text(&stderr_bytes),
        timed_out,
        cancelled,
    })
}

/// Читает канал в отдельном потоке: прочитанное видно сразу, не дожидаясь конца канала.
fn read_pipe_capped<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
    cap: usize,
) -> (Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let to = out.clone();
    let reader = std::thread::spawn(move || {
        let Some(mut r) = pipe else { return };
        let mut buf = [0u8; 8192];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let mut out = to.lock().unwrap_or_else(|e| e.into_inner());
            let left = cap.saturating_sub(out.len());
            out.extend_from_slice(&buf[..n.min(left)]);
        }
    });
    (out, reader)
}

/// Декодирует текст: сначала UTF-8 (с удалением BOM), при ошибке — Windows-1251 fallback.
pub fn decode_text_bytes(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    // Если валидных UTF-8 последовательностей явно больше — делаем lossy, иначе cp1251.
    let cp1251: String = bytes.iter().map(|&b| cp1251_char(b)).collect();
    let lossy = String::from_utf8_lossy(bytes);
    if lossy.chars().filter(|&c| c == '\u{FFFD}').count() * 4 < bytes.len().max(1) {
        lossy.into_owned()
    } else {
        cp1251
    }
}

fn cp1251_char(b: u8) -> char {
    if b < 0x80 {
        return b as char;
    }
    if b >= 0xC0 {
        // А-Я, а-я
        return char::from_u32(0x0410 + (b - 0xC0) as u32).unwrap_or('?');
    }
    match b {
        0xA8 => 'Ё',
        0xB8 => 'ё',
        0xAA => 'Є',
        0xBA => 'є',
        0xAF => 'Ї',
        0xBF => 'ї',
        0xB2 => 'І',
        0xB3 => 'і',
        0xA5 => 'Ґ',
        0xB4 => 'ґ',
        0xAB => '«',
        0xBB => '»',
        0x96 => '–',
        0x97 => '—',
        0x85 => '…',
        0xB9 => '№',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0xA0 => ' ',
        _ => '?',
    }
}

/// Убирает Windows prefix `\\?\` из канонического пути.
pub fn plain_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// Размер папки на диске (рекурсивно, без следования симлинкам).
pub fn dir_size(path: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&p));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Рекурсивное копирование папки (без симлинков) — для сохранения scratch-сессии.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<usize> {
    fs::create_dir_all(dst)?;
    let mut count = 0usize;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let meta = fs::symlink_metadata(&from)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let to = dst.join(entry.file_name());
        if meta.is_dir() {
            count += copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
            count += 1;
        }
    }
    Ok(count)
}

/// Человекочитаемый размер файла.
pub fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        bflink_i18n::trs(format!("{bytes} Б"))
    } else if bytes < 1024 * 1024 {
        bflink_i18n::trs(format!("{:.1} КиБ", bytes as f64 / 1024.0))
    } else if bytes < 1024 * 1024 * 1024 {
        bflink_i18n::trs(format!("{:.1} МиБ", bytes as f64 / (1024.0 * 1024.0)))
    } else {
        bflink_i18n::trs(format!("{:.2} ГиБ", bytes as f64 / (1024.0 * 1024.0 * 1024.0)))
    }
}

/// Имя Python для doc-bridge и тестов (`BFCODE_PYTHON` или `python`).
pub fn python_bin() -> String {
    std::env::var("BFCODE_PYTHON").unwrap_or_else(|_| "python".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn cmd(line: &str, stdin: Option<&[u8]>, timeout: Duration) -> (CmdOutput, Duration) {
        let started = Instant::now();
        let out = run_cmd("cmd", &["/D".into(), "/C".into(), line.into()], None, stdin, timeout, None).unwrap();
        (out, started.elapsed())
    }

    #[test]
    fn left_child_does_not_hold_the_command() {
        // ping унаследовал вывод cmd и живёт дольше него
        let (out, took) = cmd("echo ready& start /b ping -n 12 127.0.0.1", None, Duration::from_secs(60));
        assert!(out.success() && out.stdout.contains("ready"), "{out:?}");
        assert!(took < Duration::from_secs(8), "{took:?}");
    }

    #[test]
    fn unread_input_does_not_block_the_timeout() {
        let big = vec![b'x'; 4 * 1024 * 1024];
        let (out, took) = cmd("ping -n 12 127.0.0.1 >nul", Some(&big), Duration::from_secs(1));
        assert!(out.timed_out, "{out:?}");
        assert!(took < Duration::from_secs(8), "{took:?}");
    }

    #[test]
    fn whole_output_and_input_still_arrive() {
        let (out, _) = cmd("sort", Some("б\r\nа\r\n".as_bytes()), Duration::from_secs(30));
        assert_eq!(out.stdout.split_whitespace().count(), 2, "{out:?}");
        let (out, _) = cmd("for /L %i in (1,1,3000) do @echo line %i", None, Duration::from_secs(60));
        assert!(out.stdout.trim_end().ends_with("line 3000"), "{}", out.stdout.len());
    }
}
