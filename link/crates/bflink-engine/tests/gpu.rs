//! Видеокарта против процессора на крошечных моделях. Без карты NVIDIA пропускается.

mod common;

use bflink_engine::{Model, Session};
use common::{write_model, DENSE, GPT_OSS, MOE, MOE_BIAS};

fn worst(a: &[f32], b: &[f32]) -> f32 {
    let scale = a.iter().fold(1.0f32, |m, v| m.max(v.abs()));
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).abs() / scale)
        .fold(0.0, f32::max)
}

#[test]
fn gpu_gives_the_same_logits_as_cpu() {
    match bflink_engine::gpu::available() {
        Ok(_) => {}
        Err(e) if e.to_string().contains("nvcuda.dll") => {
            println!("пропуск: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    }
    let dir = tempfile::tempdir().unwrap();
    // длиннее одной порции, чтобы проверить и границу
    let long: Vec<u32> = (0..600).map(|i| 3 + i * 7 % 60).collect();
    // сколько слоёв экспертов оставить на карте: все, ни одного, один
    let dense = DENSE.into_iter().map(|s| (s, usize::MAX));
    let moe = MOE
        .into_iter()
        .chain([MOE_BIAS])
        .chain(GPT_OSS)
        .flat_map(|s| [usize::MAX, 0, 1].map(|layers| (s, layers)));
    for (spec, expert_layers) in dense.chain(moe) {
        let model = Model::load(&write_model(dir.path(), spec), 1 << 30).unwrap();
        let mut cpu = Session::new(&model, 1, 4);
        let mut gpu = Session::on_gpu_split(&model, 1024, 4, expert_layers).unwrap();
        let check = |what: &str, tokens: &[u32], cpu: &mut Session, gpu: &mut Session| {
            let a = cpu.feed(tokens).unwrap();
            let b = gpu.feed(tokens).unwrap();
            let difference = worst(&a, &b);
            println!(
                "{:14} слоёв на процессоре {}, {what}: {difference:.2e}",
                spec.name,
                gpu.cpu_expert_layers()
            );
            // MXFP4 на процессоре переводит активации в int8, на карте они остаются в float
            let limit = if spec.name.ends_with("mxfp4") {
                0.05
            } else {
                2e-3
            };
            assert!(difference < limit, "{} {what}: {difference}", spec.name);
        };
        check("промпт", &long[..7], &mut cpu, &mut gpu);
        check("по одному", &long[7..8], &mut cpu, &mut gpu);
        check("600 токенов", &long, &mut cpu, &mut gpu);
        // откат кэша: дальше диалог расходится
        cpu.truncate(5);
        gpu.truncate(5);
        check("после отката", &long[20..29], &mut cpu, &mut gpu);
        assert!(
            gpu.feed(&vec![1; 1100]).is_err(),
            "предел позиций не проверен"
        );
    }
}
