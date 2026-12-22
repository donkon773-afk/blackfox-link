//! Одна точка для вкладки «Запуск» и кнопки «Запустить»: проверки и команда выбранного
//! движка, какой бы он ни был.

use std::io;
use std::path::Path;

use bflink_core::config::{LaunchConfig, PcConfig};

use crate::llama::{self, Flags, RpcNode};
use crate::server::Managed;
use crate::{bfmoe, runtimes, strata};

/// Ошибки, из-за которых запускать нельзя.
pub fn problems(l: &LaunchConfig, pc: &PcConfig) -> Vec<String> {
    let engine = l.engine.as_str();
    if engine == bfmoe::ENGINE {
        bfmoe::problems(l, pc)
    } else if engine == strata::ENGINE {
        strata::problems(l, pc)
    } else if runtimes::llama_like(engine) {
        llama::problems(l, &runtimes::llama_pc(engine, pc))
    } else if runtimes::is_runtime(engine) {
        runtimes::problems(engine, l, pc)
    } else {
        vec![bflink_i18n::trs(format!("Неизвестный движок «{engine}»."))]
    }
}

/// Предупреждения: запустить можно, но стоит знать.
pub fn warnings(l: &LaunchConfig, pc: &PcConfig, flags: Option<&Flags>) -> Vec<String> {
    let engine = l.engine.as_str();
    if runtimes::llama_like(engine) {
        let mut out = llama::warnings(l, &runtimes::llama_pc(engine, pc), flags);
        out.extend(runtimes::warnings(engine, l));
        out
    } else if engine == strata::ENGINE {
        strata::warnings(l, pc)
    } else {
        runtimes::warnings(engine, l)
    }
}

/// Раскладывает ли движок модель по машинам сети (`--rpc`).
pub fn distributed(engine: &str) -> bool {
    runtimes::llama_like(engine)
}

/// Команда запуска.
pub fn command(
    l: &LaunchConfig,
    pc: &PcConfig,
    nodes: &[RpcNode],
    flags: Option<&Flags>,
) -> Vec<String> {
    let engine = l.engine.as_str();
    if engine == bfmoe::ENGINE {
        bfmoe::build_server_cmd(l, pc)
    } else if engine == strata::ENGINE {
        strata::build_cmd(l, pc)
    } else if runtimes::llama_like(engine) {
        let pc = runtimes::llama_pc(engine, pc);
        // у форка ключей меньше: незнакомый ключ роняет сервер, поэтому без справки не собираем
        let detected = (engine == runtimes::IK && flags.is_none())
            .then(|| llama::detect_flags(&pc.bin_dir))
            .flatten();
        llama::build_server_cmd(l, &pc, nodes, flags.or(detected.as_ref()))
    } else {
        runtimes::build_server_cmd(engine, l, pc)
    }
}

/// Останавливает сервер, запущенный этой программой. `Ok(false)` — останавливать было нечего.
pub fn stop(engine: &str, home: &Path) -> io::Result<bool> {
    if engine == strata::ENGINE {
        strata::stop(home)
    } else {
        Managed::of_engine(engine, home.into()).stop()
    }
}

/// Папка, ключи `llama-server` из которой нужно сверять (у ik_llama.cpp — своя).
pub fn flags_dir(l: &LaunchConfig, pc: &PcConfig) -> String {
    runtimes::llama_pc(&l.engine, pc).bin_dir
}
