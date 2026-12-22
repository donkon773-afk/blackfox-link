//! Работа вне потока интерфейса: git, папки, картинки, предпросмотр файлов.
//!
//! Задача возвращает не данные, а «что сделать с состоянием»: замыкание выполнится в потоке
//! интерфейса на следующем кадре. У задач `latest` есть номер поколения: пока считалась
//! разница для одной папки, пользователь мог открыть другую — ответ для прежней не нужен.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, Sender};

use eframe::egui::Context;

pub type Apply<T> = Box<dyn FnOnce(&mut T) + Send>;

struct Done<T> {
    slot: String,
    generation: u64,
    latest_only: bool,
    apply: Option<Apply<T>>,
}

#[derive(Default)]
struct Slot {
    generation: u64,
    running: usize,
}

pub struct Jobs<T> {
    tx: Sender<Done<T>>,
    rx: Receiver<Done<T>>,
    slots: HashMap<String, Slot>,
}

impl<T: 'static> Default for Jobs<T> {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, slots: HashMap::new() }
    }
}

impl<T: 'static> Jobs<T> {
    /// Ответ нужен, только пока в этом же месте не попросили что-то новее.
    pub fn latest(&mut self, ctx: &Context, slot: &str, work: impl FnOnce() -> Apply<T> + Send + 'static) {
        self.start(ctx, slot, true, work);
    }

    /// Итог нужен всегда: коммит или вложение сделаны, даже если рядом начали следующее.
    pub fn always(&mut self, ctx: &Context, slot: &str, work: impl FnOnce() -> Apply<T> + Send + 'static) {
        self.start(ctx, slot, false, work);
    }

    fn start(&mut self, ctx: &Context, slot: &str, latest_only: bool, work: impl FnOnce() -> Apply<T> + Send + 'static) {
        let s = self.slots.entry(slot.to_string()).or_default();
        s.generation += 1;
        s.running += 1;
        let (tx, ctx, slot, generation) = (self.tx.clone(), ctx.clone(), slot.to_string(), s.generation);
        std::thread::spawn(move || {
            // паника в задаче не должна оставить кнопку навсегда «занятой»
            let apply = catch_unwind(AssertUnwindSafe(work)).ok();
            if tx.send(Done { slot, generation, latest_only, apply }).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub fn busy(&self, slot: &str) -> bool {
        self.slots.get(slot).is_some_and(|s| s.running > 0)
    }

    /// Ответы, которые уже не нужны (сменили папку, закрыли файл), будут отброшены.
    pub fn forget(&mut self, slot: &str) {
        if let Some(s) = self.slots.get_mut(slot) {
            s.generation += 1;
        }
    }

    /// Готовые ответы в порядке завершения.
    pub fn finished(&mut self) -> Vec<Apply<T>> {
        let mut out = Vec::new();
        while let Ok(done) = self.rx.try_recv() {
            let Some(s) = self.slots.get_mut(&done.slot) else { continue };
            s.running = s.running.saturating_sub(1);
            if done.latest_only && done.generation != s.generation {
                continue;
            }
            out.extend(done.apply);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn settle(jobs: &mut Jobs<Vec<u32>>, slot: &str, state: &mut Vec<u32>) {
        let until = Instant::now() + Duration::from_secs(10);
        while jobs.busy(slot) {
            assert!(Instant::now() < until, "задача не завершилась");
            for f in jobs.finished() {
                f(state);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn only_the_newest_answer_is_applied() {
        let (ctx, mut jobs, mut state) = (Context::default(), Jobs::default(), Vec::new());
        let (go, wait) = channel::<()>();
        // первая задача ждёт, пока вторая уже запрошена: её ответ устарел
        jobs.latest(&ctx, "git", move || {
            let _ = wait.recv();
            Box::new(|s: &mut Vec<u32>| s.push(1))
        });
        jobs.latest(&ctx, "git", || Box::new(|s: &mut Vec<u32>| s.push(2)));
        go.send(()).unwrap();
        settle(&mut jobs, "git", &mut state);
        assert_eq!(state, [2]);
    }

    #[test]
    fn a_finished_commit_is_never_dropped() {
        let (ctx, mut jobs, mut state) = (Context::default(), Jobs::default(), Vec::new());
        for n in 1..=3 {
            jobs.always(&ctx, "op", move || Box::new(move |s: &mut Vec<u32>| s.push(n)));
        }
        settle(&mut jobs, "op", &mut state);
        state.sort();
        assert_eq!(state, [1, 2, 3]);
    }

    #[test]
    fn forgotten_and_crashed_jobs_free_the_slot() {
        let (ctx, mut jobs, mut state) = (Context::default(), Jobs::default(), Vec::new());
        jobs.latest(&ctx, "file", || Box::new(|s: &mut Vec<u32>| s.push(1)));
        jobs.forget("file");
        settle(&mut jobs, "file", &mut state);
        jobs.latest(&ctx, "file", || panic!("проверка: задача упала"));
        settle(&mut jobs, "file", &mut state);
        assert!(state.is_empty());
    }
}
