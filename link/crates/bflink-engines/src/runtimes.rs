//! Другие движки, которые запускает BlackFox Link: ik_llama.cpp, RustingStrata, QuestWend,
//! ExLlamaV3 (TabbyAPI) и Strata (её запуск — в `strata.rs`). Кроме Strata, те же, что у хаба BlackFox: id, ключи и места поиска совпадают с
//! `node_agent.py` (ENGINES, find_engine, _engine_command, _exl3_plan), чтобы набор и
//! профиль, сохранённые в одной программе, значили то же самое в другой.
//!
//! Программы движков Link не скачивает: их ставит владелец (или кнопка установки в хабе —
//! она кладёт их в `%LOCALAPPDATA%\BlackFox\runtimes`, где Link их и найдёт).

use std::path::{Path, PathBuf};

use bflink_core::config::{LaunchConfig, PcConfig};

use crate::llama::{alias, split_args};
use crate::params;
use crate::strata;

pub const IK: &str = "ik_llama";
/// RustingStrata. Движок Strata — другая программа, его id — `strata::ENGINE`.
pub const STRATA: &str = "rustingstrata";
pub const QUESTWEND: &str = "questwend";
pub const EXL3: &str = "exllamav3";

pub struct Runtime {
    pub id: &'static str,
    pub title: &'static str,
    /// Имя программы без `.exe`; у TabbyAPI — `main.py`.
    bin: &'static str,
    /// Начало имени папки в каталоге runtimes (`ik*`, `questwend*`…).
    dirs: &'static str,
    /// Имя процесса: по нему проверяется, что PID всё ещё наш.
    pub image: &'static str,
    pub home: &'static str,
    /// Архитектуры GGUF, которые движок понимает (пусто — не проверяем).
    pub archs: &'static [&'static str],
    /// Одной фразой: что за движок и когда он лучше.
    pub about: &'static str,
}

const IK_ARCHS: &[&str] = &[
    "arctic",
    "baichuan",
    "bailingmoe2",
    "bert",
    "bitnet",
    "bloom",
    "chatglm",
    "cohere2",
    "command-r",
    "dbrx",
    "deci",
    "deepseek2",
    "dots1",
    "ernie4_5",
    "ernie4_5-moe",
    "falcon",
    "gemma",
    "gemma2",
    "gemma3",
    "gemma4",
    "glm4",
    "glm4moe",
    "gpt-oss",
    "gpt2",
    "gptj",
    "gptneox",
    "granite",
    "granitemoe",
    "grok",
    "hunyuan-moe",
    "internlm2",
    "lfm2",
    "llama",
    "llama4",
    "mamba",
    "minicpm",
    "minimax-m2",
    "mistral3",
    "mpt",
    "nemotron_h",
    "olmo",
    "phi2",
    "phi3",
    "qwen",
    "qwen2",
    "qwen2moe",
    "qwen2vl",
    "qwen3",
    "qwen35",
    "qwen35moe",
    "qwen3moe",
    "qwen3next",
    "qwen3vl",
    "qwen3vlmoe",
    "seed_oss",
    "smollm3",
    "stablelm",
    "starcoder",
    "starcoder2",
    "t5",
    "xverse",
];
const STRATA_ARCHS: &[&str] = &[
    "qwen3",
    "qwen3moe",
    "qwen35",
    "qwen35moe",
    "qwen3next",
    "qwen4exp",
    "flint",
    "sensenova_loop",
    "gemma4",
    "deepseek41",
    "glm5-next",
    "hy_v4_flash",
    "kolibri1",
    "gigachat4",
    "inkling2",
    "inkling2_loop",
    "raon1",
];
const QUESTWEND_ARCHS: &[&str] = &[
    "qwen3",
    "qwen3moe",
    "qwen35",
    "qwen35moe",
    "qwen3next",
    "qwen4exp",
    "lfm2",
    "lfm2moe",
    "inkling2",
    "inkling2_loop",
];

pub const ALL: [Runtime; 5] = [
    Runtime {
        id: IK,
        title: "ik_llama.cpp",
        bin: "llama-server",
        dirs: "ik",
        image: "llama-server.exe",
        home: "https://github.com/ikawrakow/ik_llama.cpp",
        archs: IK_ARCHS,
        about: "Форк llama.cpp с быстрыми квантами IQ_K и ускоренным MoE на процессоре; \
                ключи и параметры те же, что у llama.cpp.",
    },
    Runtime {
        id: STRATA,
        title: "RustingStrata",
        bin: "rustingstrata",
        dirs: "rustingstrata",
        image: "rustingstrata.exe",
        home: "https://github.com/RustingStudio/RustingStrata",
        archs: STRATA_ARCHS,
        about: "Движок на Rust для новых Qwen3/3.5 и других свежих архитектур: сам раскладывает \
                модель по видеокарте и памяти, умеет MTP и выгрузку по простою.",
    },
    Runtime {
        id: QUESTWEND,
        title: "QuestWend",
        bin: "qw-server",
        dirs: "questwend",
        image: "qw-server.exe",
        home: "https://github.com/kishida/questwend",
        archs: QUESTWEND_ARCHS,
        about: "Лёгкий сервер для Qwen3/3.5 и LFM2 с бюджетом видеопамяти и выбором экспертов; \
                на незнакомый ключ завершается сразу.",
    },
    Runtime {
        id: EXL3,
        title: "ExLlamaV3 (TabbyAPI)",
        bin: "main.py",
        dirs: "tabbyapi",
        image: "python.exe",
        home: "https://github.com/turboderp-org/exllamav3",
        archs: &[],
        about: "Самый быстрый вариант для моделей EXL3 целиком на видеокарте NVIDIA; модель — \
                папка с config.json, а не файл GGUF.",
    },
    Runtime {
        id: strata::ENGINE,
        title: "Strata",
        bin: "server.py",
        dirs: "strata",
        image: "python.exe",
        home: "https://github.com/Niko1221/Strata",
        archs: &[],
        about: "Большие модели MoE на обычной видеокарте: эксперты делятся между видеопамятью, \
                ОЗУ и диском. Модели готовятся в самой Strata, здесь их можно запустить без её окна.",
    },
];

pub fn get(id: &str) -> Option<&'static Runtime> {
    ALL.iter().find(|r| r.id == id)
}

pub fn is_runtime(engine: &str) -> bool {
    get(engine).is_some()
}

/// Движок с ключами llama.cpp (ik_llama.cpp — форк).
pub fn llama_like(engine: &str) -> bool {
    engine == crate::params::LLAMA || engine == IK
}

/// Общий с хабом каталог движков: `%LOCALAPPDATA%\BlackFox\runtimes`.
pub fn runtimes_home() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("BlackFox")
        .join("runtimes")
}

fn exe_name(r: &Runtime) -> String {
    if r.bin.ends_with(".py") || !cfg!(windows) {
        r.bin.into()
    } else {
        format!("{}.exe", r.bin)
    }
}

/// Программа движка: путь с вкладки «Движки», `BLACKFOX_ENGINE_<ID>`, каталог runtimes
/// (свежая версия — последняя по имени), обычное место установщика, `PATH`.
pub fn find(id: &str, pc: &PcConfig) -> Option<PathBuf> {
    let r = get(id)?;
    if id == strata::ENGINE {
        return strata::find(pc);
    }
    let own = pc.engine_paths.get(id).map(|s| s.trim()).unwrap_or("");
    if !own.is_empty() {
        let p = PathBuf::from(own);
        // можно указать и папку движка
        let p = if p.is_dir() { p.join(exe_name(r)) } else { p };
        return p.is_file().then_some(p);
    }
    if let Some(p) = std::env::var_os(format!("BLACKFOX_ENGINE_{}", id.to_uppercase())) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let name = exe_name(r);
    if let Ok(entries) = std::fs::read_dir(runtimes_home()) {
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .starts_with(r.dirs)
            })
            .map(|e| e.path().join(&name))
            .filter(|p| p.is_file())
            .collect();
        found.sort();
        if let Some(p) = found.pop() {
            return Some(p);
        }
    }
    if id == STRATA {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local)
                .join("Programs")
                .join("RustingStrata")
                .join(&name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    // llama-server из PATH — обычный llama.cpp, а не ik_llama: форк только из своих мест
    if id == STRATA || id == QUESTWEND {
        return in_path(&name);
    }
    None
}

fn in_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// Python окружения TabbyAPI рядом с `main.py` (его создаёт `start.bat`).
pub fn tabby_python(main: &Path) -> Option<PathBuf> {
    let root = main.parent()?;
    ["venv", ".venv"]
        .iter()
        .map(|v| {
            if cfg!(windows) {
                root.join(v).join("Scripts").join("python.exe")
            } else {
                root.join(v).join("bin").join("python")
            }
        })
        .find(|p| p.is_file())
}

/// Настройки ПК для команды ik_llama.cpp: та же сборка ключей llama.cpp, но своя папка.
pub fn llama_pc(engine: &str, pc: &PcConfig) -> PcConfig {
    let mut pc = pc.clone();
    if engine == IK {
        pc.bin_dir = find(IK, &pc)
            .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
            .unwrap_or_else(|| {
                runtimes_home()
                    .join("ik_llama")
                    .to_string_lossy()
                    .into_owned()
            });
    }
    pc
}

fn program(id: &str, pc: &PcConfig) -> String {
    find(id, pc).map_or_else(
        || get(id).map_or_else(String::new, exe_name),
        |p| p.to_string_lossy().into_owned(),
    )
}

/// Команда запуска RustingStrata, QuestWend или TabbyAPI (ik_llama.cpp собирает `llama.rs`).
pub fn build_server_cmd(engine: &str, l: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let get = |id: &str| params::get(l, pc, id);
    let text = |id: &str| get(id).as_text().trim().to_string();
    let changed = |id: &str| params::find(id).is_some_and(|p| get(id) != p.default.val());
    let port = pc.server_port.to_string();
    let mut cmd: Vec<String> = Vec::new();
    let mut add = |items: &[&str]| cmd.extend(items.iter().map(|s| s.to_string()));
    match engine {
        STRATA => {
            let addr = format!("{}:{}", pc.server_host, port);
            add(&[&program(STRATA, pc), "serve", "--model", &l.model, "--gpu"]);
            add(&["--addr", &addr, "--ctx", &l.ctx.to_string()]);
            add(&[
                "--alias",
                &alias(l, pc),
                "--threads",
                &l.threads.to_string(),
            ]);
            add(&["--parallel", &l.parallel.to_string()]);
            for (id, flag) in [
                ("cache_k", "--k"),
                ("cache_v", "--v"),
                ("cache_ram_mib", "--cache-ram"),
                ("vram_margin_mib", "--vram-margin"),
                ("idle_ttl_s", "--auto-unload"),
            ] {
                if changed(id) {
                    add(&[flag, &text(id)]);
                }
            }
            if !text("tensor_split").is_empty() {
                add(&["--split", &text("tensor_split")]);
            }
            if get("mtp").as_bool() {
                add(&["--mtp"]);
                if get("draft_tokens").as_int() > 0 {
                    add(&[&text("draft_tokens")]);
                }
            }
            if !text("mmproj").is_empty() {
                add(&["--mmproj", &text("mmproj")]);
            }
            if !text("draft_model").is_empty() {
                add(&["--draft-model", &text("draft_model")]);
            }
        }
        QUESTWEND => {
            add(&[&program(QUESTWEND, pc), "-m", &l.model]);
            add(&["--host", &pc.server_host, "--port", &port]);
            add(&["--n-ctx", &l.ctx.to_string()]);
            if get("qw_vram_gib").as_f64() > 0.0 {
                add(&["--vram-budget", &text("qw_vram_gib")]);
            }
            if !text("qw_experts").is_empty() {
                add(&["--experts", &text("qw_experts")]);
            }
            if !text("tensor_split").is_empty() {
                add(&["--gpu-split", &text("tensor_split")]);
            }
            // «авто» qw-server не знает и завершается с ошибкой
            let reasoning = text("reasoning");
            if reasoning == "on" || reasoning == "off" {
                add(&["--reasoning", &reasoning]);
            }
            if get("mtp").as_bool() {
                add(&["--mtp"]);
                if get("draft_tokens").as_int() > 0 {
                    add(&["--draft", &text("draft_tokens")]);
                }
            }
            if !text("mmproj").is_empty() {
                add(&["--mmproj", &text("mmproj")]);
            }
        }
        EXL3 => {
            let main = program(EXL3, pc);
            let python = tabby_python(Path::new(&main))
                .map_or_else(|| "python".into(), |p| p.to_string_lossy().into_owned());
            let dir = PathBuf::from(text("exl3_dir"));
            let parent = dir
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // проверка ключа выключена — поэтому сервер слушает только этот ПК, а браузерам
            // разрешён лишь собственный адрес (иначе TabbyAPI пускает любой сайт)
            let origin = format!("http://127.0.0.1:{port}");
            add(&[&python, &main, "--host", "127.0.0.1", "--port", &port]);
            add(&["--model-dir", &parent, "--model-name", &name]);
            add(&[
                "--max-seq-len",
                &l.ctx.to_string(),
                "--disable-auth",
                "true",
            ]);
            add(&["--allowed-origins", &origin]);
        }
        _ => {}
    }
    if engine != EXL3 {
        cmd.extend(split_args(&text("extra")));
    }
    cmd
}

/// Что мешает запуску. Архитектура вне списка движка — не помеха (см. `warnings`).
pub fn problems(engine: &str, l: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let Some(r) = get(engine) else {
        return Vec::new();
    };
    let mut errs = Vec::new();
    let found = find(engine, pc);
    match &found {
        None => errs.push(bflink_i18n::trs(format!(
            "{} не найден: укажите программу на вкладке «Движки» ({}).",
            r.title, r.home
        ))),
        Some(main) if engine == EXL3 && tabby_python(main).is_none() => errs.push(
            bflink_i18n::tr("TabbyAPI: рядом с main.py нет окружения venv — сначала запустите его start.bat.")
                .into(),
        ),
        _ => {}
    }
    if engine == EXL3 {
        let dir = params::get(l, pc, "exl3_dir").as_text();
        if dir.trim().is_empty() {
            errs.push(bflink_i18n::tr("Не указана папка модели EXL3.").into());
        } else if !Path::new(dir.trim()).join("config.json").is_file() {
            errs.push(bflink_i18n::trs(format!(
                "В папке «{}» нет config.json — это не модель EXL3.",
                dir.trim()
            )));
        }
    } else if l.model.is_empty() {
        errs.push(bflink_i18n::tr("Не выбрана модель.").into());
    } else if !Path::new(&l.model).is_file() {
        errs.push(bflink_i18n::trs(format!("Файл модели не найден: {}", l.model)));
    }
    errs
}

/// Подсказки: архитектура модели не из списка движка.
pub fn warnings(engine: &str, l: &LaunchConfig) -> Vec<String> {
    let Some(r) = get(engine) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if engine == STRATA {
        // замер 12.12.2026, RTX 3060: компиляция заняла 3 минуты, порт открыт уже во время неё
        out.push(
            bflink_i18n::tr("Первый запуск RustingStrata на этой видеокарте компилирует ядра CUDA — до \
             нескольких минут; сервер уже отвечает, но модель ещё грузится.")
                .to_string(),
        );
    }
    if r.archs.is_empty() || l.model.is_empty() {
        return out;
    }
    if let Ok(info) = bflink_gguf::read_file(Path::new(&l.model)) {
        if !r.archs.contains(&info.arch()) {
            out.push(bflink_i18n::trs(format!(
                "Архитектуры «{}» нет в списке {} — движок может её не открыть.",
                info.arch(),
                r.title
            )));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{set, Val};

    fn config(engine: &str) -> (LaunchConfig, PcConfig) {
        let l = LaunchConfig {
            engine: engine.into(),
            model: r"H:\m\Qwen3-8B-Q4_K_M.gguf".into(),
            ..LaunchConfig::default()
        };
        let pc = PcConfig {
            server_host: "127.0.0.1".into(),
            server_port: 8090,
            ..PcConfig::default()
        };
        (l, pc)
    }

    #[test]
    fn strata_command_matches_hub() {
        let (mut l, mut pc) = config(STRATA);
        set(&mut l, &mut pc, "mtp", Val::Bool(true));
        set(&mut l, &mut pc, "draft_tokens", Val::Int(3));
        set(&mut l, &mut pc, "idle_ttl_s", Val::Int(600));
        let cmd = build_server_cmd(STRATA, &l, &pc).join(" ");
        assert!(
            cmd.contains("serve --model H:\\m\\Qwen3-8B-Q4_K_M.gguf --gpu"),
            "{cmd}"
        );
        assert!(
            cmd.contains("--addr 127.0.0.1:8090 --ctx 8192")
                || cmd.contains("--addr 127.0.0.1:8090 --ctx"),
            "{cmd}"
        );
        assert!(cmd.contains("--alias qwen3-8b-q4_k_m"), "{cmd}");
        assert!(
            cmd.contains("--auto-unload 600") && cmd.contains("--mtp 3"),
            "{cmd}"
        );
        assert!(!cmd.contains("--k "), "умолчание кэша не передаётся: {cmd}");
    }

    #[test]
    fn questwend_never_gets_auto_reasoning() {
        let (mut l, mut pc) = config(QUESTWEND);
        let cmd = build_server_cmd(QUESTWEND, &l, &pc).join(" ");
        assert!(
            cmd.contains("--n-ctx") && !cmd.contains("--reasoning"),
            "{cmd}"
        );
        set(&mut l, &mut pc, "reasoning", Val::Text("off".into()));
        set(&mut l, &mut pc, "qw_vram_gib", Val::Float(10.5));
        set(&mut l, &mut pc, "mtp", Val::Bool(true));
        set(&mut l, &mut pc, "draft_tokens", Val::Int(2));
        let cmd = build_server_cmd(QUESTWEND, &l, &pc).join(" ");
        assert!(
            cmd.contains("--reasoning off") && cmd.contains("--vram-budget 10.5"),
            "{cmd}"
        );
        assert!(cmd.contains("--mtp --draft 2"), "{cmd}");
    }

    #[test]
    fn tabby_listens_only_here_and_needs_a_folder() {
        let (mut l, mut pc) = config(EXL3);
        pc.server_host = "0.0.0.0".into();
        set(
            &mut l,
            &mut pc,
            "exl3_dir",
            Val::Text(r"D:\exl3\Qwen3-8B-exl3".into()),
        );
        let cmd = build_server_cmd(EXL3, &l, &pc);
        let text = cmd.join(" ");
        assert!(text.contains("--host 127.0.0.1 --port 8090"), "{text}");
        assert!(
            text.contains(r"--model-dir D:\exl3 --model-name Qwen3-8B-exl3"),
            "{text}"
        );
        assert!(
            text.contains("--allowed-origins http://127.0.0.1:8090"),
            "{text}"
        );
        let (l2, pc2) = config(EXL3);
        assert!(problems(EXL3, &l2, &pc2).iter().any(|e| e.contains("EXL3")));
    }

    #[test]
    fn ik_llama_gets_bare_fit_and_old_load_flags() {
        let (mut l, mut pc) = config(IK);
        l.mmap = false;
        let flags = crate::llama::Flags::parse("--fit -ngl --no-mmap --mlock -fa --jinja -t -c");
        let cmd = crate::launch::command(&l, &pc, &[], Some(&flags)).join(" ");
        assert!(
            cmd.contains(" --fit ") && !cmd.contains("--fit on") && !cmd.contains("--fit-ctx"),
            "{cmd}"
        );
        assert!(
            cmd.contains("--no-mmap") && !cmd.contains("--load-mode"),
            "{cmd}"
        );
        set(&mut l, &mut pc, "mode", Val::Text("manual".into()));
        let cmd = crate::launch::command(&l, &pc, &[], Some(&flags)).join(" ");
        assert!(cmd.contains("-ngl") && !cmd.contains("--fit"), "{cmd}");
    }

    #[test]
    fn own_path_wins_and_missing_engine_is_reported() {
        let (l, mut pc) = config(STRATA);
        pc.engine_paths
            .insert(STRATA.into(), r"Z:\нет\rustingstrata.exe".into());
        assert!(find(STRATA, &pc).is_none());
        assert!(problems(STRATA, &l, &pc)
            .iter()
            .any(|e| e.contains("RustingStrata")));
    }
}
