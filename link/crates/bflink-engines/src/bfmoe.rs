//! Запуск своего движка: `bfmoe serve`. Программа лежит рядом с интерфейсом.

use std::path::{Path, PathBuf};

use bflink_core::config::{LaunchConfig, PcConfig};

use crate::params;

/// Значение `launch.engine` в настройках.
pub const ENGINE: &str = "bfmoe";

const EXE: &str = if cfg!(windows) { "bfmoe.exe" } else { "bfmoe" };

/// `None` — не собран (`cargo build --release`).
pub fn exe() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.with_file_name(EXE);
    path.is_file().then_some(path)
}

/// Предел контекста bfmoe на видеокарте (на процессоре предела нет).
pub const GPU_CTX_LIMIT: u32 = bflink_engine::gpu::MAX_POSITIONS as u32;

pub fn build_server_cmd(launch: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let program = exe().map_or_else(|| EXE.into(), |p| p.to_string_lossy().into_owned());
    let mut cmd: Vec<String> = [
        &program,
        "serve",
        &launch.model,
        "--host",
        &pc.server_host,
        "--port",
        &pc.server_port.to_string(),
        "--ctx",
        &launch.ctx.to_string(),
        "--threads",
        &launch.threads.to_string(),
        "--device",
        &launch.bfmoe_device,
    ]
    .map(str::to_string)
    .into();
    let alias = params::get(launch, pc, "alias").as_text();
    if !alias.trim().is_empty() {
        cmd.extend(["--alias".into(), alias.trim().to_string()]);
    }
    let experts = params::get(launch, pc, "gpu_experts").as_int();
    if experts >= 0 && launch.bfmoe_device != "cpu" {
        cmd.extend(["--gpu-experts".into(), experts.to_string()]);
    }
    let max_gb = params::get(launch, pc, "max_gb").as_f64();
    if (max_gb - 16.0).abs() > f64::EPSILON {
        cmd.extend(["--max-gb".into(), params::fmt_float(max_gb)]);
    }
    for worker in workers(launch, pc) {
        cmd.extend(["--remote".into(), worker]);
    }
    let key = params::get(launch, pc, "cluster_key_file").as_text();
    if !key.trim().is_empty() {
        cmd.extend(["--key-file".into(), key.trim().to_string()]);
    }
    cmd
}

/// Воркеры кластера из настроек: `адрес=начало..конец` через запятую или пробел.
pub fn workers(launch: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    params::get(launch, pc, "cluster_workers")
        .as_text()
        .split([',', ';', ' ', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Что мешает запуску (пусто — можно).
pub fn problems(launch: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let mut errs = Vec::new();
    if exe().is_none() {
        errs.push(bflink_i18n::trs(format!(
            "Рядом с программой нет {EXE}: соберите всё командой cargo build --release."
        )));
    }
    let model = Path::new(&launch.model);
    if launch.model.is_empty() {
        errs.push(bflink_i18n::tr("Не выбрана модель.").into());
    } else if !model.is_file() {
        errs.push(bflink_i18n::trs(format!("Файл модели не найден: {}", launch.model)));
    } else if let Err(e) = bflink_engine::serve::check_model(model) {
        errs.push(bflink_i18n::trs(format!("bfmoe эту модель не откроет — {e}.")));
    }
    if pc.server_port == 0 {
        errs.push(bflink_i18n::tr("Порт сервера должен быть от 1 до 65535.").into());
    }
    for worker in workers(launch, pc) {
        if let Err(e) = bflink_engine::wire::parse_remote(&worker) {
            errs.push(bflink_i18n::trs(format!("Кластер: {e}.")));
        }
    }
    let key = params::get(launch, pc, "cluster_key_file").as_text();
    if !key.trim().is_empty() && !Path::new(key.trim()).is_file() {
        errs.push(bflink_i18n::trs(format!("Кластер: файл ключа не найден: {}", key.trim())));
    }
    if launch.ctx < 256 {
        errs.push(bflink_i18n::tr("Контекст слишком мал (минимум 256).").into());
    }
    if !["auto", "cuda", "cpu"].contains(&launch.bfmoe_device.as_str()) {
        errs.push(bflink_i18n::tr("Устройство bfmoe: auto, cuda или cpu.").into());
    }
    if launch.threads == 0 {
        errs.push(bflink_i18n::tr("Потоков должно быть не меньше 1.").into());
    }
    if launch.bfmoe_device == "cuda" && launch.ctx > GPU_CTX_LIMIT {
        errs.push(bflink_i18n::trs(format!(
            "На видеокарте bfmoe держит не больше {GPU_CTX_LIMIT} токенов контекста: \
             уменьшите контекст или выберите «авто»/«процессор»."
        )));
    }
    errs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_carries_the_settings_and_the_port_is_findable() {
        let mut launch = LaunchConfig {
            model: "m.gguf".into(),
            ctx: 2048,
            threads: 4,
            ..LaunchConfig::default()
        };
        launch.engine = ENGINE.into();
        let pc = PcConfig::default();
        let cmd = build_server_cmd(&launch, &pc);
        assert_eq!(&cmd[1..3], ["serve", "m.gguf"]);
        let after = |key: &str| &cmd[cmd.iter().position(|a| a == key).unwrap() + 1];
        assert_eq!(after("--port"), &pc.server_port.to_string());
        assert_eq!(after("--ctx"), "2048");
        assert_eq!(after("--device"), "auto");
        assert!(problems(&launch, &pc).iter().any(|e| e.contains("m.gguf")));
        assert!(!cmd.contains(&"--gpu-experts".to_string()));

        let mut pc2 = pc.clone();
        params::set(&mut launch, &mut pc2, "gpu_experts", params::Val::Int(10));
        params::set(&mut launch, &mut pc2, "max_gb", params::Val::Float(12.0));
        params::set(
            &mut launch,
            &mut pc2,
            "alias",
            params::Val::Text("qwen".into()),
        );
        launch.bfmoe_device = "cuda".into();
        launch.ctx = 16384;
        let cmd = build_server_cmd(&launch, &pc2);
        let after = |key: &str| cmd[cmd.iter().position(|a| a == key).unwrap() + 1].clone();
        assert_eq!(after("--gpu-experts"), "10");
        assert_eq!(after("--max-gb"), "12");
        assert_eq!(after("--alias"), "qwen");
        assert!(problems(&launch, &pc2).iter().any(|e| e.contains("8192")));
    }

    #[test]
    fn cluster_workers_become_remote_flags() {
        let mut launch = LaunchConfig {
            model: "m.gguf".into(),
            ..LaunchConfig::default()
        };
        let mut pc = PcConfig::default();
        let text = "10.0.0.2:7070=12..18, 10.0.0.3:7070=18..24";
        params::set(
            &mut launch,
            &mut pc,
            "cluster_workers",
            params::Val::Text(text.into()),
        );
        let cmd = build_server_cmd(&launch, &pc);
        let remotes: Vec<&String> = cmd
            .iter()
            .zip(cmd.iter().skip(1))
            .filter(|(k, _)| *k == "--remote")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(remotes, ["10.0.0.2:7070=12..18", "10.0.0.3:7070=18..24"]);
        assert!(!problems(&launch, &pc)
            .iter()
            .any(|e| e.starts_with("Кластер")));

        params::set(
            &mut launch,
            &mut pc,
            "cluster_workers",
            params::Val::Text("10.0.0.2:7070".into()),
        );
        params::set(
            &mut launch,
            &mut pc,
            "cluster_key_file",
            params::Val::Text("нет-такого.key".into()),
        );
        let errs = problems(&launch, &pc);
        assert!(
            errs.iter().any(|e| e.contains("адрес=начало..конец")),
            "{errs:?}"
        );
        assert!(errs.iter().any(|e| e.contains("файл ключа")), "{errs:?}");
        assert!(build_server_cmd(&launch, &pc).contains(&"--key-file".to_string()));
    }
}
