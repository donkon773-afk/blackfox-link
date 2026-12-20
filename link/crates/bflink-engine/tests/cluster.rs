//! Кластер по слоям: координатор и воркеры в одном процессе на loopback против монолитного прохода.

mod common;

use std::net::TcpListener;
use std::ops::Range;

use bflink_engine::wire::{self, WorkerOptions};
use bflink_engine::{EngineError, Model, Session};
use common::{write_model, DENSE, GPT_OSS, MOE};

const KEY: &[u8] = b"cluster-test-key-0123456789";

fn worst(a: &[f32], b: &[f32]) -> f32 {
    let scale = a.iter().fold(1.0f32, |m, v| m.max(v.abs()));
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).abs() / scale)
        .fold(0.0, f32::max)
}

/// Воркер в фоновом потоке; модель живёт до конца процесса.
fn worker(model: &'static Model, key: Option<&[u8]>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let options = WorkerOptions {
        threads: 2,
        gpu: None,
        key: key.map(<[u8]>::to_vec),
    };
    std::thread::spawn(move || wire::serve(&listener, model, &options));
    addr
}

fn leak(model: Model) -> &'static Model {
    Box::leak(Box::new(model))
}

#[test]
fn layer_split_gives_the_same_logits_as_one_machine() {
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<u32> = (0..600).map(|i| 3 + i * 7 % 60).collect();
    // какие слои у воркеров (у моделей тестов три слоя); остальное у координатора
    #[allow(clippy::single_range_in_vec_init)] // один воркер со слоями 1..3, а не список чисел
    let splits: [&[Range<usize>]; 3] = [&[1..3], &[0..1, 2..3], &[0..2, 2..3]];
    for spec in DENSE.into_iter().chain(MOE).chain(GPT_OSS) {
        let path = write_model(dir.path(), spec);
        let model = leak(Model::load(&path, 1 << 30).unwrap());
        for split in splits {
            let remotes = split
                .iter()
                .map(|r| (worker(model, Some(KEY)), r.clone()))
                .collect();
            let mut one = Session::new(model, 1, 2);
            let mut many = Session::cluster(model, 2, None, remotes, Some(KEY.to_vec())).unwrap();
            let check = |what: &str, tokens: &[u32], one: &mut Session, many: &mut Session| {
                let a = one.feed(tokens).unwrap();
                let b = many.feed(tokens).unwrap();
                let d = worst(&a, &b);
                assert!(d < 1e-5, "{} {split:?} {what}: {d}", spec.name);
                assert_eq!(one.len(), many.len());
            };
            check("промпт", &long[..7], &mut one, &mut many);
            check("по одному", &long[7..8], &mut one, &mut many);
            // откат: координатор обрезает свой KV, воркеры — по `past` следующего запроса
            one.truncate(5);
            many.truncate(5);
            check("после отката", &long[20..23], &mut one, &mut many);
            one.truncate(0);
            many.truncate(0);
            check("600 токенов", &long, &mut one, &mut many);
            println!("{:14} {split:?}: совпало", spec.name);
        }
    }
}

#[test]
fn worker_refuses_wrong_key_and_other_model() {
    let dir = tempfile::tempdir().unwrap();
    let model = leak(Model::load(&write_model(dir.path(), DENSE[0]), 1 << 30).unwrap());
    let addr = worker(model, Some(KEY));
    let wrong = Session::cluster(
        model,
        2,
        None,
        vec![(addr.clone(), 1..3)],
        Some(b"x".repeat(20)),
    );
    assert!(matches!(wrong, Err(EngineError::Network(m)) if m.contains("auth")));
    let none = Session::cluster(model, 2, None, vec![(addr.clone(), 1..3)], None);
    assert!(matches!(none, Err(EngineError::Network(m)) if m.contains("auth")));

    let other_dir = tempfile::tempdir().unwrap();
    let other = leak(Model::load(&write_model(other_dir.path(), DENSE[1]), 1 << 30).unwrap());
    assert_ne!(model.fingerprint(), other.fingerprint());
    let mismatch = Session::cluster(
        other,
        2,
        None,
        vec![(addr.clone(), 1..3)],
        Some(KEY.to_vec()),
    );
    assert!(matches!(mismatch, Err(EngineError::Network(m)) if m.contains("отпечаток")));

    let outside = Session::cluster(model, 2, None, vec![(addr, 2..9)], Some(KEY.to_vec()));
    assert!(matches!(outside, Err(EngineError::Request(_))));
}

#[test]
fn lost_worker_kv_is_reported_and_recomputed() {
    let dir = tempfile::tempdir().unwrap();
    let model = leak(Model::load(&write_model(dir.path(), MOE[0]), 1 << 30).unwrap());
    let addr = worker(model, None);
    let tokens: Vec<u32> = (0..12).map(|i| 5 + i * 3).collect();
    let mut one = Session::new(model, 1, 2);
    let mut a = Session::cluster(model, 2, None, vec![(addr.clone(), 1..3)], None).unwrap();
    a.feed(&tokens[..8]).unwrap();
    // другой координатор забирает воркер — KV первого пропадает
    let mut b = Session::cluster(model, 2, None, vec![(addr, 1..3)], None).unwrap();
    b.feed(&tokens[..3]).unwrap();
    let lost = a.feed(&tokens[8..9]);
    assert!(
        matches!(lost, Err(EngineError::Network(m)) if m.contains("kv_lost")),
        "ожидалась потеря KV"
    );
    // как делает сервер: пересчитать диалог с начала
    a.truncate(0);
    let expected = one.feed(&tokens[..9]).unwrap();
    let again = a.feed(&tokens[..9]).unwrap();
    assert!(worst(&expected, &again) < 1e-5);
}

/// Видеокарта на части участков: координатор и воркеры по очереди на карте и процессоре.
#[test]
fn gpu_ranges_match_cpu() {
    match bflink_engine::gpu::available() {
        Ok(_) => {}
        Err(e) if e.to_string().contains("nvcuda.dll") => {
            println!("пропуск: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    }
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<u32> = (0..600).map(|i| 3 + i * 7 % 60).collect();
    for spec in DENSE.into_iter().chain(MOE).chain(GPT_OSS) {
        let model = leak(Model::load(&write_model(dir.path(), spec), 1 << 30).unwrap());
        let limit = if spec.name.ends_with("mxfp4") {
            0.05
        } else {
            2e-3
        };
        // (координатор на карте, воркер 1..2 на карте): ЦП→карта→ЦП и карта→ЦП→карта
        for (here, there) in [(false, true), (true, false), (true, true)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let options = WorkerOptions {
                threads: 2,
                gpu: there.then_some((1024, usize::MAX)),
                key: None,
            };
            std::thread::spawn(move || wire::serve(&listener, model, &options));
            let gpu = here.then_some((1024, usize::MAX));
            let mut one = Session::new(model, 1, 2);
            let mut many = Session::cluster(model, 2, gpu, vec![(addr, 1..2)], None).unwrap();
            for (what, tokens) in [("промпт", &long[..7]), ("токен", &long[7..8])] {
                let d = worst(&one.feed(tokens).unwrap(), &many.feed(tokens).unwrap());
                assert!(d < limit, "{} {here}/{there} {what}: {d}", spec.name);
            }
            one.truncate(3);
            many.truncate(3);
            let d = worst(&one.feed(&long).unwrap(), &many.feed(&long).unwrap());
            assert!(d < limit, "{} {here}/{there} длинный: {d}", spec.name);
            println!(
                "{:14} координатор {here}, воркер {there}: {d:.2e}",
                spec.name
            );
        }
    }
}
