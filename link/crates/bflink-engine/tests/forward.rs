//! Свойства прямого прохода, не требующие llama.cpp.

mod common;

use bflink_engine::{argmax, EngineError, Model, Session};
use common::{write_model, DENSE, EXPERTS_USED, MOE};

const PROMPT: [u32; 6] = [1, 5, 9, 17, 33, 2];
const LIMIT: u64 = 1 << 30;

#[test]
fn feeding_in_pieces_gives_the_same_logits() {
    let dir = tempfile::tempdir().unwrap();
    for spec in DENSE.into_iter().chain(MOE) {
        let model = Model::load(&write_model(dir.path(), spec), LIMIT).unwrap();
        let whole = Session::new(&model, 1, 1).feed(&PROMPT).unwrap();
        let mut session = Session::new(&model, 1, 1);
        session.feed(&PROMPT[..2]).unwrap();
        let mut last = Vec::new();
        for &t in &PROMPT[2..] {
            last = session.feed(&[t]).unwrap();
        }
        assert_eq!(session.len(), PROMPT.len());
        for (a, b) in whole.iter().zip(&last) {
            assert!((a - b).abs() < 1e-4, "{}: {a} != {b}", spec.name);
        }
    }
}

#[test]
fn expert_placement_does_not_change_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let model = Model::load(&write_model(dir.path(), MOE[0]), LIMIT).unwrap();
    assert!(model.is_moe());
    let mut one = Session::new(&model, 1, 4);
    let mut three = Session::new(&model, 3, 4);
    assert_eq!(one.feed(&PROMPT).unwrap(), three.feed(&PROMPT).unwrap());

    // каждый токен в каждом слое идёт ровно к top-k экспертам
    let calls = (PROMPT.len() * model.config.n_layers * EXPERTS_USED) as u64;
    assert_eq!(one.stats.device_calls, [calls]);
    assert_eq!(three.stats.device_calls.iter().sum::<u64>(), calls);
    assert_eq!(one.stats.expert_calls, three.stats.expert_calls);
    assert_eq!(one.stats.remote_rounds, 0);
    assert!(three.stats.remote_rounds > 0 && three.stats.remote_bytes > 0);
}

#[test]
fn command_line_prints_the_same_tokens_as_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_model(dir.path(), MOE[0]);
    let model = Model::load(&path, LIMIT).unwrap();
    let mut session = Session::new(&model, 2, 2);
    let mut logits = session.feed(&PROMPT).unwrap();
    let mut expected = Vec::new();
    for _ in 0..4 {
        let next = argmax(&logits);
        expected.push(next.to_string());
        logits = session.feed(&[next]).unwrap();
    }
    let run = std::process::Command::new(env!("CARGO_BIN_EXE_bfmoe"))
        .arg(&path)
        .args(["--tokens", "1,5,9,17,33,2", "-n", "4", "--devices", "2"])
        .output()
        .unwrap();
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        expected.join(",")
    );
}

#[test]
fn bad_requests_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_model(dir.path(), DENSE[0]);
    let model = Model::load(&path, LIMIT).unwrap();
    let mut session = Session::new(&model, 1, 1);
    assert!(matches!(session.feed(&[]), Err(EngineError::Request(_))));
    assert!(matches!(
        session.feed(&[9999]),
        Err(EngineError::Request(_))
    ));
    assert!(session.is_empty());
    assert!(matches!(
        Model::load(&path, 1024),
        Err(EngineError::Unsupported(_))
    ));
}
