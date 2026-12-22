//! Наблюдения и запуск через WinAPI: процессы, сеансы, кто слушает TCP-порт, создание
//! процесса, который не зависит от нас.

use std::ffi::{OsString, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, InitializeProcThreadAttributeList, OpenProcess, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
    PROCESS_CREATE_PROCESS, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, ResumeThread, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
};
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

use crate::probe::Proc;

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

// ------------------------------------------------------------ наблюдения

/// Все процессы: имя и родитель видны и без прав на сам процесс. Путь и сеанс дополняют
/// отдельно, только у нужных.
pub fn processes() -> Vec<Proc> {
    let mut out = Vec::new();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return out;
    }
    let snap = Owned(snap);
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap.0, &mut e) } != 0;
    while ok {
        let end = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
        out.push(Proc {
            pid: e.th32ProcessID,
            ppid: e.th32ParentProcessID,
            name: String::from_utf16_lossy(&e.szExeFile[..end]),
            path: None,
            session: 0,
        });
        ok = unsafe { Process32NextW(snap.0, &mut e) } != 0;
    }
    out
}

fn open(pid: u32, access: u32) -> Option<Owned> {
    let h = unsafe { OpenProcess(access, 0, pid) };
    (!h.is_null()).then_some(Owned(h))
}

pub fn process_path(pid: u32) -> Option<String> {
    let p = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buf = vec![0u16; 32768];
    let mut n = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(p.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) };
    (ok != 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

pub fn session_of(pid: u32) -> u32 {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(pid, &mut session) };
    session
}

/// Сырая таблица слушающих TCP-сокетов семейства `af` с PID владельцев.
fn tcp_table(af: u16) -> Vec<u8> {
    let mut size = 0u32;
    let mut buf: Vec<u8> = Vec::new();
    // таблица может вырасти между вызовами
    for _ in 0..5 {
        let at = if buf.is_empty() { null_mut() } else { buf.as_mut_ptr().cast::<c_void>() };
        let rc = unsafe { GetExtendedTcpTable(at, &mut size, 0, af as u32, TCP_TABLE_OWNER_PID_LISTENER, 0) };
        if rc == NO_ERROR && !buf.is_empty() {
            return buf;
        }
        if rc != ERROR_INSUFFICIENT_BUFFER && rc != NO_ERROR {
            break;
        }
        buf = vec![0u8; size as usize + 4096];
        size = buf.len() as u32;
    }
    Vec::new()
}

/// Строки таблицы: (порт, PID). Порт — в сетевом порядке байтов в младших 16 битах.
fn rows<T: Copy>(buf: &[u8], port_pid: impl Fn(&T) -> (u32, u32)) -> Vec<(u16, u32)> {
    let Some(count) = buf.first_chunk::<4>() else { return Vec::new() };
    let (off, row) = (align_of::<T>().max(4), size_of::<T>());
    let fit = buf.len().saturating_sub(off) / row;
    (0..(u32::from_ne_bytes(*count) as usize).min(fit))
        .map(|i| {
            let r: T = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off + i * row).cast()) };
            let (port, pid) = port_pid(&r);
            (u16::from_be((port & 0xffff) as u16), pid)
        })
        .collect()
}

/// Кто слушает TCP-порты на любых адресах этого ПК.
pub fn listeners() -> Vec<(u16, u32)> {
    let mut out = rows::<MIB_TCPROW_OWNER_PID>(&tcp_table(AF_INET), |r| (r.dwLocalPort, r.dwOwningPid));
    out.extend(rows::<MIB_TCP6ROW_OWNER_PID>(&tcp_table(AF_INET6), |r| (r.dwLocalPort, r.dwOwningPid)));
    out
}

pub fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    let mut p = null_mut();
    let hr = unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut p) };
    let out = (hr >= 0 && !p.is_null()).then(|| {
        let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
        PathBuf::from(OsString::from_wide(unsafe { std::slice::from_raw_parts(p, len) }))
    });
    unsafe { CoTaskMemFree(p.cast()) };
    out
}

// ------------------------------------------------------------ запуск

/// Аргумент в кавычках по правилам разбора командной строки Windows.
fn quote(arg: &str, out: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '"']) {
        return out.push_str(arg);
    }
    out.push('"');
    let mut slashes = 0;
    for c in arg.chars() {
        // косые черты перед кавычкой удваиваются, иначе они её «съедают»
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', slashes));
    out.push('"');
}

pub fn command_line(exe: &Path, args: &[String]) -> String {
    let mut line = format!("\"{}\"", exe.display());
    for a in args {
        line.push(' ');
        quote(a, &mut line);
    }
    line
}

/// Блок окружения для `CreateProcessW`: пары по алфавиту, каждая с нулём, в конце ещё ноль.
fn env_block(env: &[(OsString, OsString)]) -> Vec<u16> {
    let mut env: Vec<_> = env.iter().collect();
    env.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut out = Vec::new();
    for (k, v) in env {
        out.extend(k.encode_wide().chain(Some(u16::from(b'='))).chain(v.encode_wide()).chain(Some(0)));
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

fn in_job(process: HANDLE) -> bool {
    let mut yes = 0;
    unsafe { IsProcessInJob(process, null_mut(), &mut yes) != 0 && yes != 0 }
}

/// Проводник этого сеанса, если он сам не в задании: от него программы обычно и запускаются.
fn explorer() -> Option<Owned> {
    let session = session_of(std::process::id());
    processes()
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case("explorer.exe") && session_of(p.pid) == session)
        .filter_map(|p| open(p.pid, PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION))
        .find(|h| !in_job(h.0))
}

/// Список атрибутов с одним значением — «родитель». Буфер живёт вместе со списком.
struct ParentList {
    buf: Vec<usize>,
    parent: Box<HANDLE>,
}

impl ParentList {
    fn new(parent: HANDLE) -> io::Result<Self> {
        let mut size = 0usize;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
        let mut list = Self { buf: vec![0; size.div_ceil(size_of::<usize>())], parent: Box::new(parent) };
        if unsafe { InitializeProcThreadAttributeList(list.buf.as_mut_ptr().cast(), 1, 0, &mut size) } == 0 {
            // список не создан — удалять в Drop нечего
            let e = io::Error::last_os_error();
            list.buf.clear();
            return Err(e);
        }
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.buf.as_mut_ptr().cast(),
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                (&raw const *list.parent).cast(),
                size_of::<HANDLE>(),
                null_mut(),
                null(),
            )
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(list) }
    }
}

impl Drop for ParentList {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            unsafe { DeleteProcThreadAttributeList(self.buf.as_mut_ptr().cast()) };
        }
    }
}

struct Program<'a> {
    exe: &'a Path,
    args: &'a [String],
    cwd: &'a Path,
    env: &'a [(OsString, OsString)],
}

/// Создаёт процесс без консоли и без наших дескрипторов. Остановленный процесс возвращается
/// вместе с потоком: его ещё можно проверить и отменить.
fn create(p: &Program, flags: u32, parent: Option<&mut ParentList>) -> io::Result<(Owned, Owned, u32)> {
    let exe = wide(p.exe);
    let mut line = wide(command_line(p.exe, p.args));
    let cwd = wide(p.cwd);
    let env = env_block(p.env);
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    if let Some(list) = parent {
        si.lpAttributeList = list.buf.as_mut_ptr().cast();
    }
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let flags = flags
        | EXTENDED_STARTUPINFO_PRESENT
        | CREATE_UNICODE_ENVIRONMENT
        | DETACHED_PROCESS
        | CREATE_NEW_PROCESS_GROUP;
    let ok = unsafe {
        CreateProcessW(
            exe.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            env.as_ptr().cast(),
            if p.cwd.as_os_str().is_empty() { null() } else { cwd.as_ptr() },
            &si.StartupInfo,
            &mut pi,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok((Owned(pi.hProcess), Owned(pi.hThread), pi.dwProcessId)) }
}

/// Запускает программу так, чтобы она пережила нас: без наших дескрипторов, консоли и
/// задания (job). Если мы сами в задании, оно могло бы закрыть программу вместе с нами,
/// поэтому родителем становится Проводник, а без него — выход из задания с проверкой.
pub fn spawn_detached(exe: &Path, args: &[String], cwd: &Path, env: &[(OsString, OsString)]) -> io::Result<u32> {
    let p = Program { exe, args, cwd, env };
    if !in_job(unsafe { GetCurrentProcess() }) {
        return create(&p, 0, None).map(|(_, _, pid)| pid);
    }
    if let Some(shell) = explorer() {
        let mut list = ParentList::new(shell.0)?;
        return create(&p, 0, Some(&mut list)).map(|(_, _, pid)| pid);
    }
    let (process, thread, pid) = create(&p, CREATE_BREAKAWAY_FROM_JOB | CREATE_SUSPENDED, None)?;
    if in_job(process.0) {
        // вышли только из внутреннего задания: внешнее всё ещё может закрыть программу
        unsafe { TerminateProcess(process.0, 1) };
        return Err(io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32));
    }
    unsafe { ResumeThread(thread.0) };
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_the_way_windows_splits_them() {
        let line = |args: &[&str]| {
            command_line(Path::new(r"C:\A B\x.exe"), &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(line(&["a", "b c", ""]), r#""C:\A B\x.exe" a "b c" """#);
        assert_eq!(line(&[r"C:\dir x\"]), r#""C:\A B\x.exe" "C:\dir x\\""#);
        assert_eq!(line(&[r#"say "hi""#]), r#""C:\A B\x.exe" "say \"hi\"""#);
        assert_eq!(line(&[r#"\\" x"#]), r#""C:\A B\x.exe" "\\\\\" x""#);
    }

    #[test]
    fn environment_block_ends_with_two_zeros_even_when_empty() {
        assert_eq!(env_block(&[]), [0, 0]);
        let b = env_block(&[("b".into(), "2".into()), ("A".into(), "1".into())]);
        assert_eq!(String::from_utf16(&b).unwrap(), "A=1\0b=2\0\0");
    }
}
