//! Мастер добавления машины: черновик → код и адрес → пакет → сопряжение → проверка → сохранение.

use std::time::Duration;

use bflink_core::{Machine, TerminalConfig};
use bflink_net::{tcp_probe, AgentClient, AgentError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Bad,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub level: Level,
    pub text: String,
    pub fix: String,
}

fn item(level: Level, text: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        level,
        text: text.into(),
        fix: fix.into(),
    }
}

/// Новая машина со свободным именем. Код машины вводится при сопряжении.
pub fn new_draft(cfg: &TerminalConfig) -> Machine {
    let n = (1..)
        .find(|n| cfg.machines.iter().all(|m| m.name != bflink_i18n::trs(format!("Машина {n}"))))
        .unwrap_or(1);
    Machine {
        name: bflink_i18n::trs(format!("Машина {n}")),
        ..Machine::default()
    }
}

/// Что мешает сохранить машину (пусто — можно).
pub fn problems(cfg: &TerminalConfig, draft: &Machine) -> Vec<String> {
    let mut errs = draft.validate();
    let host = draft.host.trim();
    if draft.needs_pairing() {
        errs.push(bflink_i18n::tr("Не задан код машины: его показывает pair_agent.bat (bf-agent --pair).").into());
    } else if bf_core::wire::decode(&draft.key).is_err() {
        errs.push(bflink_i18n::tr("Код машины неполный: скопируйте его целиком.").into());
    } else if let Some(other) = cfg
        .machines
        .iter()
        .find(|m| m.id != draft.id && m.key.trim() == draft.key.trim())
    {
        errs.push(bflink_i18n::trs(format!("Этот код уже у машины «{}».", other.name)));
    }
    if !host.is_empty() {
        if bflink_sys::is_this_computer(host) {
            errs.push(bflink_i18n::tr("Это адрес самого ПК — он уже участвует, добавлять его не нужно.").into());
        }
        if let Some(other) = cfg
            .machines
            .iter()
            .find(|m| m.id != draft.id && m.host.eq_ignore_ascii_case(host))
        {
            errs.push(bflink_i18n::trs(format!("Адрес {host} уже занят машиной «{}».", other.name)));
        }
    }
    errs
}

/// Добавляет новую машину или заменяет существующую с тем же id; возвращает id.
/// Токен старого HTTP-агента после сопряжения больше не хранится.
pub fn save(cfg: &mut TerminalConfig, mut draft: Machine) -> Result<String, Vec<String>> {
    let errs = problems(cfg, &draft);
    if !errs.is_empty() {
        return Err(errs);
    }
    draft.key = draft.key.trim().to_string();
    draft.token.clear();
    if let Some(existing) = cfg.machines.iter_mut().find(|m| m.id == draft.id) {
        *existing = draft.clone();
        return Ok(draft.id);
    }
    cfg.add_machine(draft)
        .map(|m| m.id.clone())
        .map_err(|e| vec![e.to_string()])
}

/// Проверка связи с машиной. Только читает: ничего на ней не запускает и не меняет.
pub fn check(m: &Machine) -> Vec<Check> {
    check_with(m, &AgentClient::for_machine(m))
}

/// То же с готовым клиентом (тесты: свой ключ ПК).
pub fn check_with(m: &Machine, client: &AgentClient) -> Vec<Check> {
    let timeout = Duration::from_secs(2);
    if m.needs_pairing() {
        return vec![item(
            Level::Bad,
            bflink_i18n::tr("Машина ещё не сопряжена с этим ПК."),
            bflink_i18n::tr("На машине запустите pair_agent.bat (bf-agent --pair), введите здесь её код и отправьте запрос."),
        )];
    }
    let status = match client.status_timed() {
        Ok(s) => s,
        Err(e) => {
            let fix = match e {
                AgentError::Offline(_) => {
                    bflink_i18n::tr("Включена ли машина, в той ли сети, запущен ли на ней start_agent.bat? Совпадает ли код машины?")
                }
                AgentError::Pairing(_) => {
                    bflink_i18n::tr("Машина не знает этот ПК: запустите на ней pair_agent.bat и повторите сопряжение.")
                }
                _ => bflink_i18n::tr("Перезапустите bf-agent на машине."),
            };
            let mut out = vec![item(Level::Bad, e.to_string(), fix)];
            if tcp_probe(&m.host, m.rpc_port, timeout).is_some() {
                out.push(item(
                    Level::Warn,
                    bflink_i18n::trs(format!(
                        "RPC-порт {} открыт: машина в сети, не отвечает только узел.",
                        m.rpc_port
                    )),
                    "",
                ));
            }
            return out;
        }
    };
    let (status, ms) = status;
    let mut out = vec![
        item(
            Level::Ok,
            bflink_i18n::trs(format!("Канал с машиной установлен ({ms:.0} мс), код машины совпал.")),
            "",
        ),
        item(
            Level::Ok,
            bflink_i18n::trs(format!("Машина знает этот ПК (bf-agent {}).", status.agent.version)),
            "",
        ),
    ];
    if !status.agent.admin {
        out.push(item(
            Level::Warn,
            bflink_i18n::tr("bf-agent без прав администратора: порт в брандмауэре он не откроет."),
            bflink_i18n::tr("Закройте окно bf-agent и запустите start_agent.bat (он сам попросит права)."),
        ));
    }
    if status.agent.rpc_exe {
        out.push(item(
            Level::Ok,
            bflink_i18n::trs(format!("rpc-server найден: {}", status.agent.bin_dir)),
            "",
        ));
    } else {
        out.push(item(
            Level::Bad,
            bflink_i18n::tr("На машине не найден ggml-rpc-server.exe."),
            bflink_i18n::tr("Скопируйте туда сборку llama.cpp той же версии и укажите папку в настройках машины."),
        ));
    }
    if tcp_probe(&m.host, m.rpc_port, timeout).is_some() {
        out.push(item(
            Level::Ok,
            bflink_i18n::trs(format!("RPC-порт {} открыт.", m.rpc_port)),
            "",
        ));
    } else if status.rpc.running {
        out.push(item(
            Level::Bad,
            bflink_i18n::tr("RPC запущен, но снаружи порт закрыт."),
            bflink_i18n::tr("Откройте порт для этого ПК (кнопка брандмауэра)."),
        ));
    } else {
        out.push(item(
            Level::Warn,
            bflink_i18n::tr("RPC-сервер не запущен."),
            bflink_i18n::tr("Запустите RPC."),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(cfg: &TerminalConfig, host: &str) -> Machine {
        Machine {
            host: host.into(),
            key: bf_core::wire::code(&bf_core::wire::generate().unwrap().1),
            ..new_draft(cfg)
        }
    }

    #[test]
    fn drafts_get_unique_names_and_need_a_code() {
        let mut cfg = TerminalConfig::default();
        let a = draft(&cfg, "203.0.113.5");
        save(&mut cfg, a).unwrap();
        let b = new_draft(&cfg);
        assert_eq!(b.name, "Машина 2");
        assert!(b.needs_pairing());
        let b = Machine {
            host: "203.0.113.6".into(),
            ..b
        };
        assert!(problems(&cfg, &b).iter().any(|e| e.contains("код машины")));
        let short = Machine {
            key: "abc".into(),
            ..b.clone()
        };
        assert!(problems(&cfg, &short).iter().any(|e| e.contains("неполный")));
        let twin = Machine {
            key: cfg.machines[0].key.clone(),
            ..b
        };
        assert!(problems(&cfg, &twin).iter().any(|e| e.contains("уже у машины")));
    }

    #[test]
    fn rejects_this_pc_and_duplicate_address_but_allows_editing() {
        let mut cfg = TerminalConfig::default();
        let local = draft(&cfg, "127.0.0.1");
        assert!(save(&mut cfg, local).is_err());
        let first = draft(&cfg, "203.0.113.5");
        let id = save(&mut cfg, first).unwrap();
        let twin = draft(&cfg, "203.0.113.5");
        assert!(save(&mut cfg, twin).is_err());
        let mut edited = cfg.machine(&id).unwrap().clone();
        edited.name = "Ноутбук Лёши".into();
        edited.token = "старый".into();
        assert_eq!(save(&mut cfg, edited).unwrap(), id);
        assert_eq!(cfg.machines.len(), 1);
        assert!(cfg.machines[0].token.is_empty(), "токен после сопряжения не хранится");
    }

    #[test]
    fn unpaired_machine_is_not_contacted() {
        let m = Machine {
            host: "203.0.113.5".into(),
            token: "старый".into(),
            ..Machine::default()
        };
        let checks = check(&m);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].level, Level::Bad);
        assert!(checks[0].fix.contains("pair_agent.bat"));
    }
}
