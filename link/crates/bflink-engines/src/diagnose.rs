//! Почему сервер модели завершился: разбор его лога и исправления, которые можно применить одной
//! кнопкой.
//!
//! llama.cpp пишет о падении одной строкой без объяснений («Remote RPC server crashed…»), а причина
//! видна только по соседним строкам: на каком шаге загрузки он был и какая машина отвалилась.

use bflink_core::config::LaunchConfig;
use bflink_core::Machine;

/// Исправление, которое Link может применить к настройкам запуска сам.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    /// Flash Attention выкл.; сжатый кэш V без него не работает — тогда V в f16.
    FlashAttnOff,
    /// Запускать только на этом ПК.
    WithoutMachines,
    /// Кэш V в f16 (сжатый требует Flash Attention).
    CacheVF16,
    /// Контекст вдвое меньше.
    HalveContext,
}

impl Fix {
    pub fn label(self) -> &'static str {
        match self {
            Fix::FlashAttnOff => bflink_i18n::tr("Выключить Flash Attention и запустить"),
            Fix::WithoutMachines => bflink_i18n::tr("Запустить только на этом ПК"),
            Fix::CacheVF16 => bflink_i18n::tr("Кэш V в f16 и запустить"),
            Fix::HalveContext => bflink_i18n::tr("Уменьшить контекст вдвое и запустить"),
        }
    }

    /// Меняет настройки и говорит, что поменялось.
    pub fn apply(self, launch: &mut LaunchConfig) -> String {
        match self {
            Fix::FlashAttnOff => {
                launch.flash_attn = "off".into();
                if launch.cache_v != "f16" {
                    launch.cache_v = "f16".into();
                    bflink_i18n::tr("Flash Attention выключен, кэш V — f16 (сжатый без Flash Attention не работает).")
                        .into()
                } else {
                    bflink_i18n::tr("Flash Attention выключен.").into()
                }
            }
            Fix::WithoutMachines => {
                launch.use_rpc = false;
                bflink_i18n::tr("Машины в раскладке выключены: модель запускается только на этом ПК.").into()
            }
            Fix::CacheVF16 => {
                launch.cache_v = "f16".into();
                bflink_i18n::tr("Кэш V — f16.").into()
            }
            Fix::HalveContext => {
                launch.ctx = (launch.ctx / 2).max(2048);
                bflink_i18n::trs(format!("Контекст уменьшен до {}.", launch.ctx))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    /// Что случилось и что делать, человеческим языком.
    pub reason: String,
    /// Исправления по убыванию вероятности помочь.
    pub fixes: Vec<Fix>,
}

/// На каком шаге оборвался лог llama-server. Шаги загрузки видны только при подробном логе
/// (`-lv 4`); при обычном о них ничего не известно, и шаг не угадывается.
fn stage(log: &str) -> &'static str {
    if log.contains("server is listening") || log.contains("listening on http") {
        bflink_i18n::tr("во время работы")
    } else if log.contains("sched_reserve") || log.contains("graph_reserve") {
        bflink_i18n::tr("при резервировании памяти под вычисления (последний шаг загрузки)")
    } else if log.contains("llama_kv_cache") || log.contains("llama_context:") {
        bflink_i18n::tr("при создании кэша контекста")
    } else if log.contains("load_tensors") {
        bflink_i18n::tr("при загрузке весов модели")
    } else {
        bflink_i18n::tr("во время загрузки модели")
    }
}

/// Машины, чей адрес RPC встречается в логе (`RPC0[192.168.0.84:50052]` или `--rpc …`).
fn machines_in<'a>(log: &str, machines: &'a [Machine]) -> Vec<&'a Machine> {
    machines
        .iter()
        .filter(|m| !m.host.is_empty() && log.contains(&m.rpc_addr()))
        .collect()
}

fn names(ms: &[&Machine], fallback: &str) -> String {
    if ms.is_empty() {
        fallback.to_string()
    } else {
        ms.iter()
            .map(|m| format!("«{}»", m.name))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Последняя строка лога с ошибкой — показывается, если причина не распознана.
fn last_error(log: &str) -> Option<&str> {
    log.lines().rev().map(str::trim).find(|l| {
        let low = l.to_lowercase();
        low.starts_with("error") || low.contains(" e ") || low.contains("failed")
    })
}

/// Разобрать лог упавшего llama-server. `None` — причина не распознана.
pub fn server_exit(log: &str, launch: &LaunchConfig, machines: &[Machine]) -> Option<Diagnosis> {
    let low = log.to_lowercase();
    let rpc = machines_in(log, machines);
    let used_rpc = !rpc.is_empty() || log.contains("--rpc") || log.contains("RPC0[");

    if low.contains("quantized v cache requires flash_attn") {
        return Some(Diagnosis {
            reason: bflink_i18n::tr("Сжатый кэш V работает только с Flash Attention, а он выключен \
                     (или в режиме auto сборка решила его не включать).")
                .into(),
            fixes: vec![Fix::CacheVF16],
        });
    }

    if used_rpc && (low.contains("failed to connect") || low.contains("connection refused")) {
        return Some(Diagnosis {
            reason: bflink_i18n::trs(format!(
                "Нет связи с RPC-сервером машины {}. Проверьте на вкладке «Машины», \
                 что он запущен и порт открыт.",
                names(&rpc, bflink_i18n::tr("из раскладки"))
            )),
            fixes: vec![Fix::WithoutMachines],
        });
    }

    if used_rpc && (low.contains("remote rpc server crashed") || low.contains("recv failed")) {
        let who = names(&rpc, bflink_i18n::tr("из раскладки"));
        let when = stage(log);
        let mut fixes = Vec::new();
        let reason = if launch.flash_attn != "off" {
            fixes.push(Fix::FlashAttnOff);
            bflink_i18n::trs(format!(
                "Упал RPC-сервер на машине {who} {when}. Чаще всего так падает Flash Attention \
                 на её видеокарте: у части карт и моделей его ядра не работают, а RPC-сервер \
                 завершается молча. Выключите Flash Attention (кэш V тогда f16) или запустите \
                 модель без машин — если она помещается на этом ПК, так обычно и быстрее: \
                 через сеть каждый токен ждёт обмена между машинами."
            ))
        } else {
            bflink_i18n::trs(format!(
                "Упал RPC-сервер на машине {who} {when}. Flash Attention уже выключен — \
                 вероятнее всего, на машине не хватило видеопамяти. Уменьшите её долю слоёв \
                 или контекст, либо запустите модель без машин."
            ))
        };
        fixes.push(Fix::WithoutMachines);
        if launch.flash_attn == "off" && launch.ctx > 4096 {
            fixes.push(Fix::HalveContext);
        }
        return Some(Diagnosis { reason, fixes });
    }

    if low.contains("out of memory")
        || low.contains("cudamalloc failed")
        || low.contains("failed to allocate")
        || low.contains("unable to allocate")
    {
        let mut fixes = Vec::new();
        if launch.ctx > 4096 {
            fixes.push(Fix::HalveContext);
        }
        return Some(Diagnosis {
            reason: bflink_i18n::trs(format!(
                "Не хватило памяти {}. Уменьшите контекст, число слоёв на видеокарте \
                 или перенесите экспертов MoE на процессор.",
                stage(log)
            )),
            fixes,
        });
    }

    if low.contains("unknown model architecture") {
        return Some(Diagnosis {
            reason: bflink_i18n::tr("Эта сборка llama.cpp не знает архитектуру модели. Нужна более новая сборка \
                     (вкладка «Движки») или другой движок.")
                .into(),
            fixes: Vec::new(),
        });
    }

    if low.contains("invalid argument") || low.contains("unknown argument") {
        return Some(Diagnosis {
            reason: bflink_i18n::trs(format!(
                "Сборка llama.cpp не приняла ключ запуска: {}. Уберите его из «Доп. ключей» \
                 или обновите сборку.",
                last_error(log).unwrap_or(bflink_i18n::tr("см. лог"))
            )),
            fixes: Vec::new(),
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Хвост настоящего лога: Qwen MoE на ПК + ноутбук с GTX 1650 Ti, `-fa on`.
    const RPC_CRASH: &str = "\
# C:\\llama.cpp\\b13159\\llama-server.exe -m model.gguf --rpc 192.168.0.84:50052 -fa on -ctk q4_1 -ctv q4_1
0.06.031.424 I load_tensors: RPC0[192.168.0.84:50052] model buffer size =  1338.83 MiB
0.27.893.098 I llama_kv_cache: RPC0[192.168.0.84:50052] KV buffer size =   280.00 MiB
0.28.033.050 I sched_reserve: reserving ...
0.29.120.241 E recv failed (bytes_recv=0, size_to_recv=8)
D:/a/llama.cpp/llama.cpp/ggml/src/ggml-rpc/ggml-rpc.cpp:860: Remote RPC server crashed or returned malformed response";

    fn laptop() -> Machine {
        Machine {
            name: "Ноутбук".into(),
            host: "192.168.0.84".into(),
            ..Machine::default()
        }
    }

    fn launch(fa: &str, cache_v: &str) -> LaunchConfig {
        LaunchConfig {
            flash_attn: fa.into(),
            cache_v: cache_v.into(),
            use_rpc: true,
            ctx: 65500,
            ..LaunchConfig::default()
        }
    }

    #[test]
    fn rpc_crash_with_flash_attn_names_machine_and_stage() {
        let d = server_exit(RPC_CRASH, &launch("on", "q4_1"), &[laptop()]).unwrap();
        assert!(d.reason.contains("«Ноутбук»"), "{}", d.reason);
        assert!(d.reason.contains("резервировании памяти"), "{}", d.reason);
        assert_eq!(d.fixes, vec![Fix::FlashAttnOff, Fix::WithoutMachines]);
    }

    #[test]
    fn rpc_crash_without_flash_attn_points_at_memory() {
        let d = server_exit(RPC_CRASH, &launch("off", "f16"), &[laptop()]).unwrap();
        assert!(d.reason.contains("видеопамяти"), "{}", d.reason);
        assert_eq!(d.fixes, vec![Fix::WithoutMachines, Fix::HalveContext]);
    }

    #[test]
    fn default_verbosity_does_not_guess_stage() {
        // так выглядит настоящий лог при обычной подробности: шагов загрузки в нём нет
        let log = "# llama-server.exe --rpc 192.168.0.84:50052 -fa on\n\
                   0.04.587.749 W model has unused tensor blk.40.nextn.hc_head_up.weight -- ignoring\n\
                   0.27.310.788 E recv failed (bytes_recv=0, size_to_recv=8)\n\
                   ggml-rpc.cpp:860: Remote RPC server crashed or returned malformed response";
        let d = server_exit(log, &launch("on", "q4_1"), &[laptop()]).unwrap();
        assert!(
            d.reason.contains("во время загрузки модели"),
            "{}",
            d.reason
        );
        assert!(!d.reason.contains("весов"), "{}", d.reason);
    }

    #[test]
    fn unknown_machine_still_diagnosed() {
        let d = server_exit(RPC_CRASH, &launch("auto", "f16"), &[]).unwrap();
        assert!(d.reason.contains("из раскладки"), "{}", d.reason);
        assert_eq!(d.fixes[0], Fix::FlashAttnOff);
    }

    #[test]
    fn flash_attn_off_also_moves_quantized_v_to_f16() {
        let mut l = launch("on", "q4_1");
        let said = Fix::FlashAttnOff.apply(&mut l);
        assert_eq!((l.flash_attn.as_str(), l.cache_v.as_str()), ("off", "f16"));
        assert!(said.contains("f16"));
        // и это уже проходит проверку перед запуском
        let mut fixed = launch("on", "q8_0");
        Fix::FlashAttnOff.apply(&mut fixed);
        assert_eq!(fixed.cache_v, "f16");
        Fix::WithoutMachines.apply(&mut l);
        assert!(!l.use_rpc);
        Fix::HalveContext.apply(&mut l);
        assert_eq!(l.ctx, 32750);
    }

    #[test]
    fn quantized_v_without_flash_attn() {
        let log = "0.20.417.673 E llama_init_from_model: quantized V cache requires flash_attn to be enabled";
        let d = server_exit(log, &launch("off", "q4_1"), &[]).unwrap();
        assert_eq!(d.fixes, vec![Fix::CacheVF16]);
    }

    #[test]
    fn local_out_of_memory() {
        let log = "llama_kv_cache: ...\nggml_backend_cuda_buffer_type_alloc_buffer: allocating 9000 MiB on device 0: cudaMalloc failed: out of memory";
        let mut l = launch("on", "f16");
        l.use_rpc = false;
        let d = server_exit(log, &l, &[]).unwrap();
        assert!(d.reason.contains("кэша контекста"), "{}", d.reason);
        assert_eq!(d.fixes, vec![Fix::HalveContext]);
    }

    #[test]
    fn unrelated_log_is_not_guessed() {
        assert_eq!(
            server_exit("srv  main: exiting", &launch("on", "f16"), &[laptop()]),
            None
        );
    }
}
