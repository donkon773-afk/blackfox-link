use bflink_core::Ram;
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE,
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, RelationProcessorCore, MEMORYSTATUSEX,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, GetSystemTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

const GIB: f64 = (1u64 << 30) as f64;

pub fn ram() -> Ram {
    // SAFETY: структура заполнена нулями, dwLength задан, как требует API.
    let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut st) } == 0 {
        return Ram::default();
    }
    Ram {
        total_gb: st.ullTotalPhys as f64 / GIB,
        free_gb: st.ullAvailPhys as f64 / GIB,
    }
}

/// Физических ядер процессора (по записям `RelationProcessorCore`); `None` — не удалось узнать.
pub fn physical_cores() -> Option<u32> {
    let mut len = 0u32;
    // SAFETY: первый вызов с пустым буфером только сообщает нужный размер.
    unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len)
    };
    if len == 0 {
        return None;
    }
    // буфер из u64, чтобы записи были выровнены
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: буфер не меньше len байт, API заполняет его записями переменной длины.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, buf.as_mut_ptr().cast(), &mut len)
    };
    if ok == 0 {
        return None;
    }
    let bytes = buf.as_ptr().cast::<u8>();
    let (mut offset, mut cores) = (0usize, 0u32);
    let head = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
    while offset + head <= len as usize {
        // SAFETY: смещение внутри заполненной части; читаем только заголовок записи.
        let rec = unsafe {
            &*bytes
                .add(offset)
                .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()
        };
        if rec.Size == 0 {
            break;
        }
        if rec.Relationship == RelationProcessorCore {
            cores += 1;
        }
        offset += rec.Size as usize;
    }
    (cores > 0).then_some(cores)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn cpu_name() -> String {
    let key = wide(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let value = wide("ProcessorNameString");
    let mut buf = [0u16; 256];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: буфер и его размер в байтах соответствуют друг другу, строки нуль-терминированы.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if rc != 0 {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `(простой, всего)` в тиках; «ядро» уже включает простой.
pub fn cpu_times() -> Option<(u64, u64)> {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: три действительных указателя на FILETIME.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let v = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    Some((v(idle), v(kernel) + v(user)))
}

pub fn disk_free_gb(path: &std::path::Path) -> Option<f64> {
    let p = wide(path.to_str()?);
    let mut free = 0u64;
    // SAFETY: путь нуль-терминирован, два ненужных результата передаются нулевыми указателями.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            p.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then(|| free as f64 / GIB)
}

/// Дескриптор процесса, закрывается сам.
struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: дескриптор получен от OpenProcess и закрывается один раз.
        unsafe { CloseHandle(self.0) };
    }
}

/// Открывает процесс и подтверждает, что он жив и запущен из файла `image`.
/// Дальнейшие действия идут через тот же дескриптор, поэтому повторно выданный PID не опасен.
fn open_image(pid: u32, image: &str, access: u32) -> Option<Process> {
    // SAFETY: обычный вызов OpenProcess; нулевой результат проверяется.
    let handle = unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let process = Process(handle);
    let mut code = 0u32;
    // SAFETY: дескриптор действителен, указатель на u32 тоже.
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 || code != STILL_ACTIVE as u32 {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: буфер и его длина в символах соответствуют друг другу.
    if unsafe { QueryFullProcessImageNameW(process.0, 0, buf.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let name = path.rsplit('\\').next().unwrap_or("");
    name.eq_ignore_ascii_case(image).then_some(process)
}

/// Не удалось спросить — считаем, что анимации включены (так по умолчанию в Windows).
pub fn animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut on: windows_sys::core::BOOL = 1;
    // SAFETY: для этого запроса Windows пишет по указателю ровно один BOOL.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0)
    };
    ok == 0 || on != 0
}

pub fn process_running(pid: u32, image: &str) -> bool {
    open_image(pid, image, 0).is_some()
}

/// `Ok(false)` — такого процесса уже нет.
pub fn stop_process(pid: u32, image: &str) -> std::io::Result<bool> {
    let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
    let Some(process) = open_image(pid, image, access) else {
        if process_running(pid, image) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        return Ok(false);
    };
    // SAFETY: дескриптор открыт с правами на завершение и ожидание.
    if unsafe { TerminateProcess(process.0, 1) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe { WaitForSingleObject(process.0, 8000) };
    Ok(true)
}

/// Время создания живого процесса.
fn created(process: &Process) -> Option<u64> {
    let mut code = 0u32;
    // SAFETY: дескриптор действителен, указатель на u32 тоже.
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 || code != STILL_ACTIVE as u32 {
        return None;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut born, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: четыре действительных указателя на FILETIME.
    if unsafe { GetProcessTimes(process.0, &mut born, &mut exit, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime))
}

fn open(pid: u32, access: u32) -> Option<Process> {
    // SAFETY: обычный вызов OpenProcess; нулевой результат проверяется.
    let handle = unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    (!handle.is_null()).then_some(Process(handle))
}

pub fn process_created(pid: u32) -> Option<u64> {
    created(&open(pid, 0)?)
}

pub fn processes() -> Vec<crate::ProcessEntry> {
    // SAFETY: снимок списка процессов; неудача проверяется.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snapshot = Process(handle);
    // SAFETY: структура заполнена нулями, dwSize задан, как требует API.
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut out = Vec::new();
    // SAFETY: дескриптор снимка действителен, структура заполняется системой.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut e) } != 0;
    while more {
        let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
        out.push(crate::ProcessEntry {
            pid: e.th32ProcessID,
            parent: e.th32ParentProcessID,
            name: String::from_utf16_lossy(&e.szExeFile[..len]),
        });
        // SAFETY: то же.
        more = unsafe { Process32NextW(snapshot.0, &mut e) } != 0;
    }
    out
}

/// Завершает процесс, если он создан именно тогда. Проверка и завершение идут через один
/// дескриптор, поэтому номер не может достаться другому процессу между ними.
pub fn stop_if_created(pid: u32, at: u64) -> std::io::Result<bool> {
    let Some(process) = open(pid, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE) else {
        if process_created(pid) == Some(at) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        return Ok(false);
    };
    if created(&process) != Some(at) {
        return Ok(false);
    }
    // SAFETY: дескриптор открыт с правами на завершение и ожидание.
    if unsafe { TerminateProcess(process.0, 1) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe { WaitForSingleObject(process.0, 8000) };
    Ok(true)
}
