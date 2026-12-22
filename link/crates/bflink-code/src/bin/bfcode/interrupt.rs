//! Ctrl+C и закрытие консоли: первый сигнал просит ход остановиться, второй завершает
//! программу сразу.

use std::sync::atomic::{AtomicBool, Ordering};

/// Просьба остановиться: Ctrl+C или закрытый читателем stdout.
pub static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
pub fn install() {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }
    unsafe extern "system" fn on_signal(kind: u32) -> i32 {
        if STOP.swap(true, Ordering::Relaxed) {
            return 0; // повторный сигнал — обычное завершение
        }
        // 0 и 1 — Ctrl+C и Ctrl+Break; при закрытии окна Windows снимает процесс, как только
        // обработчик вернётся, поэтому даём ходу время сохранить сессию
        if kind > 1 {
            std::thread::sleep(std::time::Duration::from_secs(4));
        }
        1
    }
    unsafe {
        SetConsoleCtrlHandler(Some(on_signal), 1);
    }
}

#[cfg(not(windows))]
pub fn install() {}

pub fn stopped() -> bool {
    STOP.load(Ordering::Relaxed)
}
