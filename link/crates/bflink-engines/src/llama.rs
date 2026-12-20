//! Сборка команды llama-server, доли `-ts` по видеопамяти и оценка, поместится ли модель.

use std::path::{Path, PathBuf};

use bflink_core::config::{LaunchConfig, PcConfig};

use crate::params::{self, Emit, Param};

/// Архитектуры, которые сборка b13159 не загружает.
pub const UNSUPPORTED_ARCH: [&str; 1] = ["strata-ple"];

/// Машина в схеме: адрес rpc-server и память каждого устройства, которое она отдаёт.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcNode {
    pub addr: String,
    /// МБ по устройствам в порядке `--list-devices`; пусто — неизвестно.
    pub device_mb: Vec<u64>,
}

/// Доли для `-ts` в порядке «этот ПК, затем устройства RPC»: так их перечисляет llama.cpp
/// b13159 (`--list-devices` показывает `CUDA0`, затем `RPC0`).
///
/// ПК получает заданный процент, остаток делится пропорционально памяти устройств.
/// Устройства с неизвестной памятью получают средний вес.
pub fn tensor_split(pc_percent: u8, nodes: &[RpcNode]) -> Vec<u32> {
    let pc = u32::from(pc_percent.clamp(1, 99));
    let devices: Vec<u64> = nodes
        .iter()
        .flat_map(|n| {
            if n.device_mb.is_empty() {
                vec![0]
            } else {
                n.device_mb.clone()
            }
        })
        .collect();
    if devices.is_empty() {
        return vec![pc];
    }
    let known: Vec<u64> = devices.iter().copied().filter(|&m| m > 0).collect();
    let average = if known.is_empty() {
        1.0
    } else {
        known.iter().sum::<u64>() as f64 / known.len() as f64
    };
    let weights: Vec<f64> = devices
        .iter()
        .map(|&m| if m > 0 { m as f64 } else { average })
        .collect();
    let total: f64 = weights.iter().sum();
    let rest = 100 - pc;
    let exact: Vec<f64> = weights
        .iter()
        .map(|w| f64::from(rest) * w / total)
        .collect();
    let mut shares: Vec<u32> = exact.iter().map(|x| *x as u32).collect();
    // метод наибольших остатков: сумма долей ровно `rest`
    let mut order: Vec<usize> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| exact[b].fract().total_cmp(&exact[a].fract()));
    let missing = rest - shares.iter().sum::<u32>();
    for &i in order.iter().take(missing as usize) {
        shares[i] += 1;
    }
    std::iter::once(pc).chain(shares).collect()
}

pub fn server_exe(bin_dir: &str) -> PathBuf {
    Path::new(bin_dir).join("llama-server.exe")
}

/// Разбор поля «дополнительные ключи»: пробелы разделяют, двойные кавычки объединяют.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut has) = (false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Ключи, которые понимает найденная сборка `llama-server` (по выводу `--help`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Flags(std::collections::BTreeSet<String>);

impl Flags {
    /// Все слова вида `-x` / `--xxx` из справки. Лишние (из описаний) не мешают: это тоже ключи.
    pub fn parse(help: &str) -> Self {
        let set = help
            .split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| matches!(c, ',' | '(' | ')' | '`' | '\'' | '[' | ']'))
            })
            .filter(|w| {
                let body = w.trim_start_matches('-');
                (w.starts_with('-') && w.len() - body.len() <= 2)
                    && body.starts_with(|c: char| c.is_ascii_alphabetic())
                    && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
            .map(str::to_string)
            .collect();
        Self(set)
    }

    pub fn has(&self, flag: &str) -> bool {
        self.0.contains(flag)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Спрашивает у `llama-server --help`, какие ключи он знает. Только чтение: сервер не
/// запускается, уже работающие процессы не трогаются.
pub fn detect_flags(bin_dir: &str) -> Option<Flags> {
    let exe = server_exe(bin_dir);
    if !exe.is_file() {
        return None;
    }
    let out = bflink_sys::command(&exe.to_string_lossy())
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    let flags = Flags::parse(&text);
    (!flags.is_empty()).then_some(flags)
}

/// Понимает ли сборка параметр. Неизвестная сборка (`None`) — считаем, что понимает.
pub fn supported(p: &Param, flags: Option<&Flags>) -> bool {
    match (p.emit.flag(), flags) {
        (Some(flag), Some(f)) => f.has(flag),
        _ => true,
    }
}

/// Имя модели в API: заданное или из имени файла.
pub fn alias(launch: &LaunchConfig, pc: &PcConfig) -> String {
    let own = params::get(launch, pc, "alias").as_text();
    if !own.trim().is_empty() {
        return own.trim().to_string();
    }
    Path::new(&launch.model)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Режим загрузки: новые сборки знают `--load-mode`, старые — `--no-mmap`/`--mlock`.
fn load_args(launch: &LaunchConfig, pc: &PcConfig, flags: Option<&Flags>) -> Vec<String> {
    let mlock = params::get(launch, pc, "mlock").as_bool();
    // у форка ik_llama.cpp --load-mode нет, а в его справке это слово может встретиться
    let modern = launch.engine != crate::runtimes::IK && flags.is_none_or(|f| f.has("--load-mode"));
    let args: &[&str] = match (modern, launch.mmap, mlock) {
        (true, true, false) | (false, true, false) => &[],
        (true, false, false) => &["--load-mode", "none"],
        (true, true, true) => &["--load-mode", "mmap+mlock"],
        (true, false, true) => &["--load-mode", "mlock"],
        (false, false, false) => &["--no-mmap"],
        (false, true, true) => &["--mlock"],
        (false, false, true) => &["--no-mmap", "--mlock"],
    };
    args.iter().map(|s| s.to_string()).collect()
}

/// Ключи параметров реестра, которые передаются простым `флаг значение`.
fn generic_args(launch: &LaunchConfig, pc: &PcConfig, flags: Option<&Flags>) -> Vec<String> {
    let mut out = Vec::new();
    for p in params::of_engine(params::LLAMA) {
        if p.emit == Emit::Custom || !params::relevant(p, launch, pc) || !supported(p, flags) {
            continue;
        }
        let v = params::get(launch, pc, p.id);
        if !p.always && v == p.default.val() {
            continue;
        }
        match p.emit {
            Emit::Value(flag) => {
                let text = v.as_text();
                if !text.is_empty() {
                    out.extend([flag.to_string(), text]);
                }
            }
            Emit::Switch(flag) if v.as_bool() => out.push(flag.into()),
            Emit::Toggle(on, off) => out.push(if v.as_bool() { on } else { off }.into()),
            _ => {}
        }
    }
    // путь к черновику без выбранного способа — значит, способ «модель-черновик»
    let draft = !params::get(launch, pc, "draft_model").as_text().is_empty();
    if draft && params::get(launch, pc, "spec_type").as_text() == "none" {
        out.extend(["--spec-type".into(), "draft-simple".into()]);
    }
    out
}

/// Команда `llama-server`. `flags` — ключи найденной сборки: незнакомые ей параметры
/// не передаются (иначе сервер не запустится).
pub fn build_server_cmd(
    launch: &LaunchConfig,
    pc: &PcConfig,
    nodes: &[RpcNode],
    flags: Option<&Flags>,
) -> Vec<String> {
    let mut cmd: Vec<String> = vec![server_exe(&pc.bin_dir).to_string_lossy().into_owned()];
    let mut add = |items: &[&str]| cmd.extend(items.iter().map(|s| s.to_string()));
    add(&["-m", &launch.model]);
    add(&[
        "--host",
        &pc.server_host,
        "--port",
        &pc.server_port.to_string(),
    ]);
    add(&["--alias", &alias(launch, pc)]);
    let nodes = if launch.use_rpc { nodes } else { &[] };
    if !nodes.is_empty() {
        let list: Vec<&str> = nodes.iter().map(|n| n.addr.as_str()).collect();
        add(&["--rpc", &list.join(",")]);
    }
    if launch.mode == "auto" {
        if launch.engine == crate::runtimes::IK {
            // в ik_llama.cpp --fit — переключатель без значения и без --fit-ctx
            add(&["--fit"]);
        } else {
            add(&[
                "--fit",
                "on",
                "--fit-ctx",
                &launch.ctx.min(4096).to_string(),
            ]);
        }
    } else {
        if launch.engine != crate::runtimes::IK {
            add(&["--fit", "off"]);
        }
        add(&["-ngl", &launch.ngl.to_string()]);
        add(&["-sm", &launch.split_mode]);
        if params::get(launch, pc, "cpu_moe").as_bool() {
            // ключ -cmoe добавит общий проход по реестру
        } else if launch.n_cpu_moe > 0 {
            add(&["-ncmoe", &launch.n_cpu_moe.to_string()]);
        }
        let own_split = params::get(launch, pc, "tensor_split").as_text();
        if !own_split.trim().is_empty() {
            add(&["-ts", own_split.trim()]);
        } else if !nodes.is_empty() {
            let ts: Vec<String> = tensor_split(launch.split_pc_percent, nodes)
                .iter()
                .map(u32::to_string)
                .collect();
            add(&["-ts", &ts.join(",")]);
        }
    }
    cmd.extend(generic_args(launch, pc, flags));
    cmd.extend(load_args(launch, pc, flags));
    cmd.extend(split_args(&launch.extra));
    cmd
}

pub fn cmd_to_text(cmd: &[String]) -> String {
    cmd.iter()
        .map(|c| {
            if c.is_empty() || c.contains(' ') {
                format!("\"{c}\"")
            } else {
                c.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Что мешает запуску (пусто — можно).
pub fn problems(launch: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let mut errs = Vec::new();
    if !server_exe(&pc.bin_dir).is_file() {
        errs.push(bflink_i18n::trs(format!("Не найден llama-server.exe в «{}».", pc.bin_dir)));
    }
    let model = Path::new(&launch.model);
    if launch.model.is_empty() {
        errs.push(bflink_i18n::tr("Не выбрана модель.").into());
    } else if !model.is_file() {
        errs.push(bflink_i18n::trs(format!("Файл модели не найден: {}", launch.model)));
    } else if let Ok(info) = bflink_gguf::read_file(model) {
        if UNSUPPORTED_ARCH.contains(&info.arch()) {
            errs.push(bflink_i18n::trs(format!(
                "Архитектура «{}» не загружается этой сборкой llama.cpp.",
                info.arch()
            )));
        }
    }
    if pc.server_port == 0 {
        errs.push(bflink_i18n::tr("Порт сервера должен быть от 1 до 65535.").into());
    }
    if launch.ctx < 256 {
        errs.push(bflink_i18n::tr("Контекст слишком мал (минимум 256).").into());
    }
    if launch.threads == 0 {
        errs.push(bflink_i18n::tr("Потоков должно быть не меньше 1.").into());
    }
    if !["on", "off", "auto"].contains(&launch.flash_attn.as_str()) {
        errs.push(bflink_i18n::tr("Flash Attention: on, off или auto.").into());
    }
    if launch.cache_v != "f16" && launch.flash_attn == "off" {
        errs.push(bflink_i18n::tr("Сжатый кэш V требует Flash Attention.").into());
    }
    let dummy = PcConfig::default();
    let text = |id: &str| params::get(launch, &dummy, id).as_text();
    for (id, what) in [
        ("draft_model", bflink_i18n::tr("Модель-черновик")),
        ("mmproj", bflink_i18n::tr("Файл зрения")),
    ] {
        let path = text(id);
        if !path.trim().is_empty() && !Path::new(path.trim()).is_file() {
            errs.push(bflink_i18n::trs(format!("{what}: файл не найден — {}", path.trim())));
        }
    }
    let (batch, ubatch) = (
        params::get(launch, &dummy, "batch").as_int(),
        params::get(launch, &dummy, "ubatch").as_int(),
    );
    if ubatch > batch {
        errs.push(bflink_i18n::trs(format!(
            "Микропакет ({ubatch}) не может быть больше пакета ({batch})."
        )));
    }
    errs
}

/// Предупреждения, которые не мешают запуску: заданные параметры, которых нет в этой сборке.
pub fn warnings(launch: &LaunchConfig, pc: &PcConfig, flags: Option<&Flags>) -> Vec<String> {
    params::of_engine(params::LLAMA)
        .filter(|p| !supported(p, flags) && params::relevant(p, launch, pc))
        .filter(|p| params::get(launch, pc, p.id) != p.default.val())
        .map(|p| {
            bflink_i18n::trs(format!(
                "«{}»: эта сборка llama.cpp не знает ключ {} — параметр не передаётся.",
                p.label,
                p.emit.flag().unwrap_or("?")
            ))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Целиком в видеопамяти.
    Fits,
    /// Не меньше половины на видеокартах, остаток на процессоре.
    Partly,
    /// Больше половины на процессоре.
    MostlyRam,
    /// Не помещается в память: часть читается с диска.
    Disk,
}

/// Память одной машины для оценки, ГБ.
#[derive(Debug, Clone, Copy, Default)]
pub struct Memory {
    pub vram_gb: f64,
    pub ram_gb: f64,
}

/// Грубая прикидка без кэша контекста (запас 1,5 ГБ на карте ПК, как в Python-версии).
pub fn estimate_fit(model_gb: f64, pc: Memory, others: &[Memory]) -> Verdict {
    let gpu = (pc.vram_gb - 1.5).max(0.0)
        + others
            .iter()
            .map(|m| (m.vram_gb - 0.5).max(0.0))
            .sum::<f64>();
    let ram = (pc.ram_gb - 4.0).max(0.0)
        + others
            .iter()
            .map(|m| (m.ram_gb - 3.0).max(0.0))
            .sum::<f64>();
    if model_gb > gpu + ram + 0.05 {
        Verdict::Disk
    } else if model_gb.min(gpu) < model_gb * 0.5 {
        Verdict::MostlyRam
    } else if model_gb > gpu {
        Verdict::Partly
    } else {
        Verdict::Fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(addr: &str, mb: &[u64]) -> RpcNode {
        RpcNode {
            addr: addr.into(),
            device_mb: mb.to_vec(),
        }
    }

    #[test]
    fn split_follows_video_memory_not_equal_parts() {
        let nodes = [node("a:1", &[12288]), node("b:1", &[4096])];
        assert_eq!(tensor_split(60, &nodes), [60, 30, 10]);
        // неизвестная память — средний вес, сумма всегда 100
        let odd = [node("a:1", &[]), node("b:1", &[]), node("c:1", &[])];
        assert_eq!(tensor_split(70, &odd), [70, 10, 10, 10]);
        assert_eq!(tensor_split(71, &odd).iter().sum::<u32>(), 100);
        // одна доля на каждое устройство: GPU + CPU ноутбука — две позиции
        assert_eq!(
            tensor_split(50, &[node("a:1", &[3000, 1000])]),
            [50, 38, 12]
        );
        assert_eq!(tensor_split(70, &[]), [70]);
    }

    #[test]
    fn command_matches_the_python_layout() {
        let launch = LaunchConfig {
            model: r"H:\m\Model-A.gguf".into(),
            mode: "manual".into(),
            n_cpu_moe: 3,
            extra: r#"--no-warmup --alias "мой алиас""#.into(),
            ..LaunchConfig::default()
        };
        let pc = PcConfig::default();
        let cmd = build_server_cmd(&launch, &pc, &[node("192.168.0.84:50052", &[4096])], None);
        let text = cmd.join(" ");
        assert!(text.contains("--alias model-a --rpc 192.168.0.84:50052 --fit off -ngl 99"));
        assert!(text.contains("-ncmoe 3 -ts 70,30"));
        assert_eq!(cmd.last().unwrap(), "мой алиас");

        let solo = LaunchConfig {
            use_rpc: false,
            ..LaunchConfig::default()
        };
        let text = build_server_cmd(&solo, &pc, &[node("a:1", &[])], None).join(" ");
        assert!(!text.contains("--rpc") && text.contains("--fit on --fit-ctx 4096"));
        assert!(text.contains("-c 8192") && text.contains("-t 6") && text.contains("-fa on"));
        assert!(text.contains("--jinja") && text.contains("--metrics"));
        // умолчания реестра не передаются: сервер возьмёт свои
        assert!(!text.contains("--temp") && !text.contains("-b ") && !text.contains("-np"));
    }

    const HELP: &str = "-t,    --threads N        number of threads\n\
        -kvo,  --kv-offload, -nkvo, --no-kv-offload\n\
        -lm,   --load-mode MODE   model loading mode (default: -1)\n\
        --temp, --temperature N   temperature (default: 0.80)\n\
        -fa,   --flash-attn [on|off|auto]\n";

    #[test]
    fn flags_are_read_from_help_text() {
        let f = Flags::parse(HELP);
        for flag in [
            "-t",
            "--threads",
            "-kvo",
            "--no-kv-offload",
            "-lm",
            "--temp",
            "-fa",
        ] {
            assert!(f.has(flag), "{flag}");
        }
        assert!(!f.has("-1") && !f.has("N") && !f.has("--mlock"));
    }

    #[test]
    fn registry_values_become_flags_and_unknown_flags_are_dropped() {
        let (mut l, mut pc) = (LaunchConfig::default(), PcConfig::default());
        l.use_rpc = false;
        params::set(&mut l, &mut pc, "temp", params::Val::Float(0.6));
        params::set(&mut l, &mut pc, "top_k", params::Val::Int(20));
        params::set(&mut l, &mut pc, "kv_offload", params::Val::Bool(false));
        params::set(
            &mut l,
            &mut pc,
            "draft_model",
            params::Val::Text("d.gguf".into()),
        );
        let text = build_server_cmd(&l, &pc, &[], None).join(" ");
        assert!(text.contains("--temp 0.6") && text.contains("--top-k 20"));
        assert!(
            text.contains("-nkvo")
                && text.contains("-md d.gguf")
                && text.contains("--spec-type draft-simple")
        );
        // сборка без --top-k: ключ не передаётся, а пользователь видит предупреждение
        let f = Flags::parse(HELP);
        let text = build_server_cmd(&l, &pc, &[], Some(&f)).join(" ");
        assert!(text.contains("--temp 0.6") && !text.contains("--top-k"));
        assert!(warnings(&l, &pc, Some(&f))
            .iter()
            .any(|w| w.contains("Top-K")));
    }

    #[test]
    fn mmap_and_mlock_follow_the_build_dialect() {
        let (mut l, mut pc) = (LaunchConfig::default(), PcConfig::default());
        let tail =
            |l: &LaunchConfig, pc: &PcConfig, f: Option<&Flags>| load_args(l, pc, f).join(" ");
        assert_eq!(tail(&l, &pc, None), "");
        l.mmap = false;
        assert_eq!(tail(&l, &pc, None), "--load-mode none");
        params::set(&mut l, &mut pc, "mlock", params::Val::Bool(true));
        assert_eq!(tail(&l, &pc, None), "--load-mode mlock");
        let old = Flags::parse("--no-mmap  --mlock  -t");
        assert_eq!(tail(&l, &pc, Some(&old)), "--no-mmap --mlock");
    }

    #[test]
    fn manual_mode_with_all_experts_on_cpu_and_own_split() {
        let (mut l, mut pc) = (LaunchConfig::default(), PcConfig::default());
        l.mode = "manual".into();
        l.n_cpu_moe = 5;
        params::set(&mut l, &mut pc, "cpu_moe", params::Val::Bool(true));
        params::set(
            &mut l,
            &mut pc,
            "tensor_split",
            params::Val::Text("3,1".into()),
        );
        let text = build_server_cmd(&l, &pc, &[node("a:1", &[4096])], None).join(" ");
        assert!(text.contains("-cmoe") && !text.contains("-ncmoe"));
        assert!(text.contains("-ts 3,1"));
    }

    #[test]
    fn fit_estimate_counts_all_machines() {
        let pc = Memory {
            vram_gb: 12.0,
            ram_gb: 32.0,
        };
        let lap = Memory {
            vram_gb: 4.0,
            ram_gb: 16.0,
        };
        assert_eq!(estimate_fit(10.0, pc, &[]), Verdict::Fits);
        assert_eq!(estimate_fit(15.0, pc, &[]), Verdict::Partly);
        assert_eq!(estimate_fit(30.0, pc, &[lap]), Verdict::MostlyRam);
        assert_eq!(estimate_fit(45.0, pc, &[]), Verdict::Disk);
        assert_eq!(estimate_fit(45.0, pc, &[lap]), Verdict::MostlyRam);
    }
}
