//! Постоянный пул потоков для коротких параллельных участков.
//!
//! Умножение матрицы длится доли миллисекунды, поэтому потоки не создаются заново: они
//! немного крутятся в ожидании следующей работы и только потом засыпают.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Сколько крутиться в ожидании, прежде чем уснуть.
const SPIN: Duration = Duration::from_micros(300);

/// Замыкание вызывающего потока; жизненный цикл стёрт, см. `Pool::run`.
struct Task(*const (dyn Fn(usize) + Sync));

// SAFETY: указатель разыменовывается только пока `run` ждёт окончания всех частей,
// а само замыкание `Sync`.
unsafe impl Send for Task {}
unsafe impl Sync for Task {}

struct Job {
    task: Task,
    parts: usize,
    next: AtomicUsize,
    done: AtomicUsize,
    panicked: AtomicBool,
}

impl Job {
    fn work(&self) {
        loop {
            let part = self.next.fetch_add(1, Ordering::Relaxed);
            if part >= self.parts {
                return;
            }
            // SAFETY: часть ещё не засчитана, значит `run` не вернулся и замыкание живо.
            let task = unsafe { &*self.task.0 };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(part))).is_err() {
                self.panicked.store(true, Ordering::Relaxed);
            }
            self.done.fetch_add(1, Ordering::Release);
        }
    }
}

#[derive(Default)]
struct Shared {
    /// Растёт с каждым новым заданием.
    epoch: AtomicU64,
    job: Mutex<Option<Arc<Job>>>,
    wake: Condvar,
    quit: AtomicBool,
}

pub struct Pool {
    shared: Arc<Shared>,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// Занят, пока идёт задание: вложенный вызов выполняется в своём потоке.
    running: Mutex<()>,
}

impl Pool {
    /// `threads` вместе с вызывающим потоком.
    pub fn new(threads: usize) -> Self {
        let shared = Arc::new(Shared::default());
        let workers = (1..threads.max(1))
            .map(|_| {
                let shared = shared.clone();
                std::thread::spawn(move || worker(&shared))
            })
            .collect();
        Self {
            shared,
            workers,
            running: Mutex::new(()),
        }
    }

    pub fn threads(&self) -> usize {
        self.workers.len() + 1
    }

    /// Вызывает `task(i)` для `i` в `0..parts` и возвращается, когда все части выполнены.
    pub fn run(&self, parts: usize, task: impl Fn(usize) + Sync) {
        // после паники в задании замок отравлен, но свободен: продолжаем параллельно
        let guard = match self.running.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        };
        if guard.is_none() || self.workers.is_empty() || parts < 2 {
            (0..parts).for_each(task);
            return;
        }
        let erased: &(dyn Fn(usize) + Sync) = &task;
        // SAFETY: стирается только время жизни; `run` не вернётся, пока все части не готовы,
        // а после этого рабочие потоки замыкание уже не вызывают.
        let erased: &'static (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(erased) };
        let job = Arc::new(Job {
            task: Task(erased),
            parts,
            next: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            panicked: AtomicBool::new(false),
        });
        {
            let mut slot = self.shared.job.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(job.clone());
            self.shared.epoch.fetch_add(1, Ordering::Release);
        }
        self.shared.wake.notify_all();
        job.work();
        while job.done.load(Ordering::Acquire) < parts {
            std::hint::spin_loop();
        }
        assert!(
            !job.panicked.load(Ordering::Relaxed),
            "сбой в потоке движка"
        );
    }

    /// Делит `out` на куски по `len` и заполняет их параллельно.
    pub fn chunks<T: Send>(
        &self,
        out: &mut [T],
        len: usize,
        fill: impl Fn(usize, &mut [T]) + Sync,
    ) {
        let len = len.max(1);
        let total = out.len();
        let base = out.as_mut_ptr() as usize;
        self.run(total.div_ceil(len), |i| {
            let start = i * len;
            // SAFETY: куски не пересекаются, каждый номер выдаётся один раз,
            // а `out` заимствован до возврата из `run`.
            let part = unsafe {
                std::slice::from_raw_parts_mut((base as *mut T).add(start), len.min(total - start))
            };
            fill(i, part);
        });
    }
}

fn worker(shared: &Shared) {
    let mut seen = 0;
    loop {
        let started = Instant::now();
        while shared.epoch.load(Ordering::Acquire) == seen {
            if shared.quit.load(Ordering::Relaxed) {
                return;
            }
            if started.elapsed() < SPIN {
                std::hint::spin_loop();
                continue;
            }
            let slot = shared.job.lock().unwrap_or_else(|e| e.into_inner());
            // повторная проверка под замком: задание могли опубликовать только что
            if shared.epoch.load(Ordering::Acquire) == seen && !shared.quit.load(Ordering::Relaxed)
            {
                drop(shared.wake.wait(slot).unwrap_or_else(|e| e.into_inner()));
            }
        }
        seen = shared.epoch.load(Ordering::Acquire);
        let job = shared.job.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(job) = job {
            job.work();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        {
            let _slot = self.shared.job.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.quit.store(true, Ordering::Relaxed);
        }
        self.shared.wake.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_runs_exactly_once_over_many_jobs() {
        let pool = Pool::new(8);
        let mut out = vec![0u32; 1003];
        for round in 0..2000 {
            pool.chunks(&mut out, 17, |_, part| {
                part.iter_mut().for_each(|v| *v += 1)
            });
            if round % 500 == 0 {
                // даём потокам уснуть: проверяется пробуждение
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(out.iter().all(|&v| v == 2000));
    }

    #[test]
    fn panic_in_a_part_keeps_the_pool_parallel() {
        let pool = Pool::new(4);
        let hit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.run(8, |i| assert!(i != 3, "сбой"));
        }));
        assert!(hit.is_err());
        let threads = Mutex::new(std::collections::HashSet::new());
        for _ in 0..50 {
            pool.run(64, |_| {
                threads.lock().unwrap().insert(std::thread::current().id());
                std::thread::sleep(Duration::from_micros(200));
            });
        }
        assert!(threads.lock().unwrap().len() > 1);
    }

    #[test]
    fn nested_call_runs_inline() {
        let pool = Pool::new(4);
        let total = AtomicUsize::new(0);
        pool.run(8, |_| {
            pool.run(5, |_| {
                total.fetch_add(1, Ordering::Relaxed);
            });
        });
        assert_eq!(total.load(Ordering::Relaxed), 40);
    }
}
