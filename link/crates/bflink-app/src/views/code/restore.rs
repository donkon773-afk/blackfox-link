//! «Вернуть ход» и «Вернуть файл»: правки агента отменяются из контрольных точек сессии
//! (`bflink_code::checkpoints`). Git для этого не нужен.

use std::path::{Path, PathBuf};

use bflink_code::checkpoints::{self, rel_key, Checkpoint, RestoreError};
use bflink_code::session::EntryKind;
use bflink_i18n::{tr, trs};
use eframe::egui::{RichText, Ui};

use super::parts;
use crate::app::App;
use crate::theme;
use crate::widgets::{self, muted, ToastKind};

/// Столько ходов видно в списке; более старые доступны командой `!rewind list`.
const SHOWN: usize = 5;

/// Что вернуть: весь ход или один его файл.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    turn: String,
    path: Option<String>,
}

#[derive(Default)]
pub struct Memory {
    /// Ходы открытой сессии, новые первыми.
    turns: Vec<Checkpoint>,
    of: String,
    pub wanted: bool,
    /// Возврат в этой сессии, который остановили чужие правки: цель и файлы.
    refused: Option<(Target, Vec<String>)>,
}

/// Перечитывает список в фоне: после хода, возврата и смены сессии.
pub fn pump(app: &mut App, ctx: &eframe::egui::Context) {
    let id = app.code.active_id.clone();
    let m = &mut app.code.restore;
    if m.of != id {
        *m = Memory { of: id.clone(), wanted: true, ..Default::default() };
    }
    if !std::mem::take(&mut m.wanted) {
        return;
    }
    app.code.jobs.latest(ctx, "turns", move || {
        let turns = checkpoints::list(&id);
        Box::new(move |app: &mut App| {
            if app.code.restore.of == id {
                app.code.restore.turns = turns;
            }
        })
    });
}

impl Memory {
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Ход, в котором файл стал таким, как в правке с временем `at`.
    fn turn_of(&self, path: &str, at: u64) -> Option<&Checkpoint> {
        let path = rel_key(path);
        self.turns
            .iter()
            .filter(|t| !t.undo && !t.reverted && t.created_at <= at)
            .find(|t| t.files.iter().any(|f| f.path == path))
    }

    /// Список ходов над правками сессии. `None` — ничего не нажато.
    pub fn turns(&self, ui: &mut Ui) -> Option<(Target, bool)> {
        let mut out = None;
        if let Some((target, files)) = &self.refused {
            parts::banner(ui, theme::WARN, |ui| {
                ui.vertical(|ui| {
                    ui.label(tr("Ничего не возвращено: после агента эти файлы изменил кто-то ещё."));
                    muted(ui, files.join(", "));
                    ui.horizontal(|ui| {
                        let tip = tr("Чужие правки в этих файлах пропадут из проекта, но останутся в точке возврата.");
                        if parts::quiet(ui, None, tr("Всё равно вернуть"), tip).clicked() {
                            out = Some((target.clone(), true));
                        }
                    });
                });
            });
        }
        // отменить можно только самый свежий возврат: после новых правок он уже не последний
        if let Some(undo) = self.turns.first().filter(|t| t.undo && !t.reverted && !t.undone.is_empty()) {
            let tip = tr("Правки агента, которые убрал последний возврат, появятся снова.");
            if parts::quiet(ui, None, tr("Отменить возврат"), tip).clicked() {
                out = Some((Target { turn: undo.turn.clone(), path: None }, false));
            }
        }
        for t in self.turns.iter().filter(|t| !t.undo && !t.reverted).take(SHOWN) {
            let names: Vec<&str> = t.files.iter().map(|f| f.path.as_str()).collect();
            let click = std::cell::Cell::new(false);
            parts::split_row(
                ui,
                26.0,
                |ui| {
                    let tip = tr("Файлы станут такими, какими были до этого хода. Более поздние ходы отменятся вместе с ним.");
                    click.set(parts::quiet(ui, None, tr("Вернуть ход"), tip).clicked());
                },
                |ui| {
                    let title = t.title.lines().next().unwrap_or("").trim();
                    let title = if title.is_empty() { tr("Ход без описания") } else { title };
                    ui.add(eframe::egui::Label::new(RichText::new(title).size(12.5)).truncate())
                        .on_hover_text(format!("{title}\n\n{}", names.join("\n")));
                },
            );
            if click.get() {
                out = Some((Target { turn: t.turn.clone(), path: None }, false));
            }
        }
        out
    }

    /// Кнопка под правкой одного файла.
    pub fn file(&self, ui: &mut Ui, path: &str, at: u64) -> Option<(Target, bool)> {
        let turn = self.turn_of(path, at)?;
        let tip = tr("Файл станет таким, каким был до этого хода. Его более поздние правки тоже пропадут.");
        parts::quiet(ui, None, tr("Вернуть файл"), tip)
            .clicked()
            .then(|| (Target { turn: turn.turn.clone(), path: Some(path.to_string()) }, false))
    }
}

/// Папка, файлы которой вернёт `/rewind` с такими словами. Ход выбирается так же, как в
/// `checkpoints::command`; `None` — команда ничего не вернёт.
pub fn rewind_root(session_id: &str, args: &str) -> Option<PathBuf> {
    let words: Vec<String> = args.split_whitespace().map(str::to_lowercase).collect();
    if words.iter().any(|w| w == "list") {
        return None;
    }
    let number = words.iter().find_map(|w| w.parse::<usize>().ok()).unwrap_or(1);
    let turns = checkpoints::list(session_id);
    let turn = turns.iter().filter(|t| !t.reverted && !t.undo).nth(number.checked_sub(1)?)?;
    Some(PathBuf::from(&turn.root))
}

/// Возвращать файлы в этой папке из открытой сессии сейчас нельзя: их меняет агент или
/// прошлый возврат.
pub fn blocked(app: &App, dir: &Path) -> bool {
    let agent = app.code.is_busy(&app.code.active_id) || app.code.folder_busy(dir);
    if agent {
        let text = tr("Сначала остановите ход: файлы сейчас меняет агент.");
        widgets::toast(&app.tx.ctx, ToastKind::Warn, text);
    }
    agent || super::restoring(app)
}

pub fn start(app: &mut App, target: Target, force: bool) {
    // ход мог идти в другой папке: файлы вернутся туда, а не в нынешнюю папку сессии
    let turn = app.code.restore.turns.iter().find(|t| t.turn == target.turn);
    let dir = turn.map_or_else(|| app.code.active_working_dir(), |t| PathBuf::from(&t.root));
    if blocked(app, &dir) {
        return;
    }
    let (id, ctx) = (app.code.active_id.clone(), app.tx.ctx.clone());
    app.code.restore.refused = None;
    app.code.jobs.always(&ctx, "restore", move || {
        let res = match &target.path {
            Some(path) => checkpoints::restore_file(&id, &target.turn, path, force),
            None => checkpoints::restore_turn(&id, &target.turn, force),
        };
        Box::new(move |app: &mut App| finish(app, id, target, res))
    });
}

fn finish(app: &mut App, id: String, target: Target, res: Result<Vec<String>, RestoreError>) {
    let ctx = app.tx.ctx.clone();
    match res {
        Ok(files) if files.is_empty() => widgets::toast(&ctx, ToastKind::Info, tr("Файлы уже в прежнем состоянии.")),
        Ok(files) => {
            widgets::toast(&ctx, ToastKind::Done, trs(format!("Возвращено файлов: {}", files.len())));
            // модель должна знать, что её правок в файлах больше нет
            if let Some(s) = app.code.store.get_mut(&id) {
                s.push(EntryKind::System, format!("{} {}", tr("Возвращены файлы:"), files.join(", ")));
            }
            let _ = app.code.store.save_by_id(&id);
        }
        Err(RestoreError::Changed(files)) if app.code.restore.of == id && app.code.active_id == id => {
            app.code.restore.refused = Some((target, files));
        }
        // пока шёл возврат, открыли другую сессию: её панели этот вопрос не относится
        Err(RestoreError::Changed(files)) => {
            let title = app.code.store.get(&id).map_or("", |s| s.title.as_str());
            let text = tr("Ничего не возвращено: после агента эти файлы изменил кто-то ещё.");
            widgets::toast(&ctx, ToastKind::Warn, format!("{title}: {text} {}", files.join(", ")));
        }
        Err(RestoreError::Failed(e)) => {
            widgets::toast(&ctx, ToastKind::Error, format!("{} {e}", tr("Не удалось вернуть файлы:")));
        }
    }
    app.code.refresh_git();
    app.code.refresh_files();
}

#[cfg(test)]
mod tests {
    use bflink_code::checkpoints::SavedFile;

    use super::*;

    fn turn(name: &str, at: u64, path: &str) -> Checkpoint {
        Checkpoint {
            turn: name.into(),
            created_at: at,
            files: vec![SavedFile { path: path.into(), ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn a_change_finds_the_turn_that_made_it() {
        let mut m = Memory { turns: vec![turn("3", 30, "a.rs"), turn("2", 20, "b.rs"), turn("1", 10, "a.rs")], ..Default::default() };
        let of = |m: &Memory, path: &str, at| m.turn_of(path, at).map(|t| t.turn.clone());
        assert_eq!(of(&m, "a.rs", 31).as_deref(), Some("3"));
        assert_eq!(of(&m, "./a.rs", 25).as_deref(), Some("1"), "правка раньше третьего хода");
        assert_eq!(of(&m, "b.rs", 15), None);
        m.turns[0].reverted = true;
        assert_eq!(of(&m, "a.rs", 31).as_deref(), Some("1"), "отменённый ход возвращать нечего");
    }

    #[test]
    fn a_question_about_foreign_edits_stays_in_its_session() {
        let mut app = App::idle();
        let a = app.code.new_session("сессия A", Some(super::super::testbed::folder("refused-a")));
        let b = app.code.new_session("b", Some(super::super::testbed::folder("refused-b")));
        let ctx = app.tx.ctx.clone();
        pump(&mut app, &ctx);
        let target = Target { turn: "1".into(), path: None };
        let changed = || Err(RestoreError::Changed(vec!["a.rs".into()]));
        // возврат шёл в A, а открыта уже B
        finish(&mut app, a.clone(), target.clone(), changed());
        assert!(app.code.restore.refused.is_none(), "«Всё равно вернуть» сработало бы в чужой сессии");
        let said = widgets::toast_texts(&ctx);
        assert!(said.iter().any(|t| t.contains("сессия A") && t.contains("a.rs")), "{said:?}");
        finish(&mut app, b, target.clone(), changed());
        assert_eq!(app.code.restore.refused, Some((target, vec!["a.rs".to_string()])));
        app.code.select_session(&a);
        pump(&mut app, &ctx);
        assert!(app.code.restore.refused.is_none());
    }

    #[test]
    fn files_are_not_restored_under_a_working_agent() {
        let mut app = App::idle();
        let dir = super::super::testbed::folder("blocked");
        let other = app.code.new_session("другая", Some(dir.clone()));
        app.code.new_session("открытая", Some(dir));
        super::super::testbed::busy(&mut app, &other);
        start(&mut app, Target { turn: "1".into(), path: None }, false);
        assert!(!app.code.jobs.busy("restore"));
        app.code.busy_flags.clear();
        start(&mut app, Target { turn: "1".into(), path: None }, false);
        assert!(app.code.jobs.busy("restore"));
        super::super::testbed::settle(&mut app);
    }

    #[test]
    fn an_old_turn_is_checked_by_its_own_folder() {
        let mut app = App::idle();
        let (project, tree) = (super::super::testbed::folder("old-root"), super::super::testbed::folder("new-root"));
        let other = app.code.new_session("другая", Some(project.clone()));
        app.code.new_session("открытая", Some(tree.clone()));
        super::super::testbed::settle(&mut app);
        let at = |name: &str, root: &Path| Checkpoint { root: root.to_string_lossy().into_owned(), ..turn(name, 1, "a.rs") };
        app.code.restore.turns = vec![at("2", &tree), at("1", &project)];
        super::super::testbed::busy(&mut app, &other);
        start(&mut app, Target { turn: "1".into(), path: None }, false);
        assert!(!app.code.jobs.busy("restore"), "в папке этого хода работает другой агент");
        start(&mut app, Target { turn: "2".into(), path: None }, false);
        assert!(app.code.jobs.busy("restore"));
        super::super::testbed::settle(&mut app);
    }
}
