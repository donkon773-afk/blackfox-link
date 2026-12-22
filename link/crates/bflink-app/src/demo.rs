//! Учебные данные для снимков: показывают вкладки в работе, не раскрывая настоящих машин.
//! Адреса — из диапазона для документации (192.0.2.0/24), такие сети не существуют.

use std::time::Instant;

use bflink_core::{Gpu, Machine, Ram, Snapshot};
use bflink_engines::chat::Message;
use bflink_gguf::{GgufInfo, TensorInfo, Value};
use bflink_net::{AgentStatus, RpcState};

use crate::app::App;
use crate::worker::{MachineState, ModelRow, Poll};

fn gpu(name: &str, total: f64, used: f64, temp: f64, util: f64, watts: f64) -> Gpu {
    Gpu {
        name: name.into(),
        mem_total_mb: Some(total * 1024.0),
        mem_used_mb: Some(used * 1024.0),
        mem_free_mb: Some((total - used) * 1024.0),
        temp_c: Some(temp),
        util: Some(util),
        power_w: Some(watts),
    }
}

/// Плавная, но не ровная нагрузка: `k` — номер опроса.
fn wave(k: usize, base: f64, swing: f64, speed: f64) -> f64 {
    let t = k as f64 * speed;
    (base + swing * (t.sin() * 0.6 + (t * 2.7).sin() * 0.4)).clamp(0.0, 100.0)
}

fn poll(k: usize) -> Poll {
    let pc = Snapshot {
        host: "MAIN-PC".into(),
        cpu_name: "8-Core Processor".into(),
        cpu_load: wave(k, 34.0, 26.0, 0.31),
        ram: Ram { total_gb: 32.0, free_gb: 14.4 - wave(k, 2.0, 1.5, 0.12) },
        gpus: vec![gpu(
            "NVIDIA GeForce RTX 4070",
            12.0,
            7.2 + wave(k, 1.0, 1.0, 0.2),
            61.0,
            wave(k, 58.0, 30.0, 0.4),
            148.0,
        )],
    };
    let studio = AgentStatus {
        system: Snapshot {
            host: "STUDIO".into(),
            cpu_name: "6-Core Processor".into(),
            cpu_load: wave(k, 12.0, 10.0, 0.23),
            ram: Ram { total_gb: 16.0, free_gb: 9.1 },
            gpus: vec![gpu("NVIDIA GeForce RTX 4060 Ti", 16.0, 15.4, 57.0, 41.0, 96.0)],
        },
        rpc: RpcState { running: true, pid: 7312, port: 50052, port_open: true, ..Default::default() },
        firewall_rule: true,
        disk_free_gb: Some(212.0),
        ..Default::default()
    };
    Poll {
        taken: Some(Instant::now()),
        pc,
        machines: vec![
            ("studio".into(), MachineState::Online(Box::new(studio), 2.0)),
            ("laptop".into(), MachineState::Offline),
            ("spare".into(), MachineState::NeedPairing),
        ],
        ..Default::default()
    }
}

fn model(file: &str, gb: f64, arch: &str, layers: u64, experts: Option<(u64, u64)>, ggml_type: u32) -> ModelRow {
    let mut info = GgufInfo {
        // тип весов считается по матрицам, поэтому одна нужна
        tensors: vec![TensorInfo { name: "blk.0.w".into(), dims: vec![64, 64], ggml_type, offset: 0 }],
        ..Default::default()
    };
    info.meta.insert("general.architecture".into(), Value::Str(arch.into()));
    info.meta.insert(format!("{arch}.block_count"), Value::U(layers));
    if let Some((used, all)) = experts {
        info.meta.insert(format!("{arch}.expert_count"), Value::U(all));
        info.meta.insert(format!("{arch}.expert_used_count"), Value::U(used));
    }
    ModelRow {
        path: format!(r"D:\Models\{file}").into(),
        size_bytes: (gb * f64::from(1 << 30)) as u64,
        info: Some(info),
        facts: None,
    }
}

/// Заполняет программу учебными данными. Настройки меняются только в памяти.
pub fn fill(app: &mut App) {
    app.demo = true;
    let machine = |id: &str, name: &str, host: &str, enabled: bool| Machine {
        id: id.into(),
        name: name.into(),
        host: host.into(),
        key: "A".repeat(43),
        enabled,
        ..Default::default()
    };
    app.cfg.machines = vec![
        machine("studio", "Studio", "192.0.2.21", true),
        machine("laptop", "Laptop", "192.0.2.34", true),
        Machine { key: String::new(), ..machine("spare", "Spare", "192.0.2.40", false) },
    ];
    app.cfg.pc.bin_dir = r"D:\llama.cpp".into();
    app.cfg.pc.model_dirs = vec![r"D:\Models".into()];
    app.models.rows = vec![
        model("example-30b-moe-q4_k.gguf", 17.3, "qwen3moe", 48, Some((8, 128)), 12),
        model("example-14b-q5_k.gguf", 9.8, "qwen3", 40, None, 13),
        model("example-8b-q8_0.gguf", 8.1, "llama", 32, None, 8),
        model("example-70b-q4_k.gguf", 39.6, "llama", 80, None, 12),
    ];
    app.history = Default::default();
    for k in 0..46 {
        app.history.push(&poll(k));
    }
    app.poll = poll(45);
}

/// Следующий опрос с заметно другими числами — чтобы снять переход показаний.
pub fn next_poll(app: &mut App) {
    let p = poll(52);
    app.history.push(&p);
    app.poll = p;
}

pub fn chat(app: &mut App) {
    let say = |role, content: &str| Message { role, content: content.into() };
    app.chat.history = vec![
        say("user", "Сколько слоёв модели поместится в 12 ГБ видеопамяти?"),
        say(
            "assistant",
            "Зависит от размера слоя. Разделите размер файла модели на число слоёв и оставьте около \
             1,5 ГБ на контекст.\n\nДля файла 18 ГБ и 48 слоёв один слой занимает примерно 0,38 ГБ, \
             значит, поместится 27 слоёв.",
        ),
        say("user", "А если добавить вторую машину с 16 ГБ?"),
    ];
    app.chat.busy = true;
}
