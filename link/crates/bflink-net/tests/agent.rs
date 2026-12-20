//! Клиент Link (`AgentClient`) против настоящего узла `bf-agent` на 127.0.0.1.
//! Наследник тестов протокола HTTP-агента: тот же смысл, но канал bf-core и сопряжение
//! вместо токена. Всё, что меняет Windows, идёт через `machine::Fake`: схема питания,
//! брандмауэр и rpc-server не трогаются, проверяются команды, которые были бы выполнены.

use std::io::Write;
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use bf_agent::actions::ShellRun;
use bf_agent::machine::{config, Fake};
use bf_agent::node::{Access, Confirm, Node};
use bf_agent::store::{State, Trusted};
use bf_core::wire::{code, generate, Addr};
use bflink_net::identity::Secret;
use bflink_net::{AgentClient, AgentError, RpcStart};
use serde_json::{json, Value};

struct Machine {
    node: Arc<Node>,
    fake: Arc<Fake>,
    home: tempfile::TempDir,
}

impl Machine {
    fn profile(&self) -> std::path::PathBuf {
        self.home.path().join("default")
    }

    fn client(&self, me: &Secret) -> AgentClient {
        AgentClient::with_identity(
            Ok(me.clone()),
            "127.0.0.1",
            self.node.id.addr.port(),
            &code(&self.node.id.key()),
        )
    }

    fn agent_json(&self) -> Value {
        let text = std::fs::read_to_string(config::agent_path(&self.profile())).unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

/// Узел без окна, как `bf-agent` в фоне; разрешения выданы раньше и лежат в профиле.
fn start(grants: &[(&Secret, Access)], confirm: Confirm) -> Machine {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join("default");
    let mut s = State::default();
    for (who, access) in grants {
        s.trusted.push(Trusted {
            key: code(&who.1),
            access: *access,
            source: "127.0.0.1".into(),
        });
    }
    s.save(&profile).unwrap();
    let fake = Arc::new(Fake::new(true));
    let node = Node::start_host(
        Addr::new(Ipv4Addr::LOCALHOST, 0),
        &profile,
        confirm,
        fake.clone(),
    )
    .unwrap();
    Machine { node, fake, home }
}

fn pc() -> Secret {
    generate().unwrap()
}

fn refused(r: Result<impl std::fmt::Debug, AgentError>) -> String {
    match r {
        Err(AgentError::Refused(m)) => m,
        other => panic!("ожидался отказ агента: {other:?}"),
    }
}

#[test]
fn without_pairing_everything_is_refused() {
    let (stranger, owner) = (pc(), pc());
    let m = start(&[(&owner, Access::Owner)], Confirm::Deny);
    let c = m.client(&stranger);
    assert!(matches!(c.status(), Err(AgentError::Pairing(_))));
    assert!(matches!(c.rpc_stop(), Err(AgentError::Pairing(_))));
    // без окна новое сопряжение отклоняется сразу
    assert!(matches!(c.pair(), Err(AgentError::Refused(m)) if m.contains("без окна")));
    // код машины не тот: канал не устанавливается вовсе
    let wrong = AgentClient::with_identity(
        Ok(owner.clone()),
        "127.0.0.1",
        m.node.id.addr.port(),
        &code(&pc().1),
    );
    assert!(matches!(wrong.status(), Err(AgentError::Offline(_))));
    // запись без кода (старая, с токеном): до сети дело не доходит
    let old = bflink_core::Machine {
        host: "127.0.0.1".into(),
        agent_port: m.node.id.addr.port(),
        token: "t0k".into(),
        ..bflink_core::Machine::default()
    };
    assert!(matches!(
        AgentClient::for_machine(&old).status(),
        Err(AgentError::Pairing(_))
    ));
    // мусор вместо рукопожатия не роняет узел
    let mut s = TcpStream::connect(m.node.id.addr).unwrap();
    s.write_all(b"\x16\x03\x01 garbage\r\n\r\n").unwrap();
    drop(s);
    assert!(m.client(&owner).status().is_ok());
    assert!(std::fs::read_to_string(m.profile().join("audit.log"))
        .unwrap()
        .contains("отказ без окна: сопряжение"));
}

#[test]
fn monitor_reads_status_but_cannot_start_rpc() {
    let me = pc();
    let m = start(&[(&me, Access::Monitor)], Confirm::Deny);
    let c = m.client(&me);
    let s = c.status().expect("status");
    assert_eq!(s.agent.version, bf_agent::VERSION);
    assert!(s.system.ram.total_gb > 1.0);
    assert!(!s.system.cpu_name.is_empty());
    assert_eq!(s.rpc.port, 50052);
    assert!(!s.rpc.running);
    assert!(!s.agent.shell_enabled);
    assert!(s.agent.admin, "прослойка теста — «администратор»");
    let (_, ms) = c.status_timed().unwrap();
    assert!(ms >= 0.0);
    assert_eq!(c.config().unwrap()["config"]["rpc_port"], 50052);
    assert!(c.log(5).unwrap().is_empty());
    assert!(c.models().unwrap()["files"].as_array().unwrap().is_empty());
    let m2 = refused(c.rpc_start(&RpcStart::default()));
    assert!(m2.contains("Полный доступ не разрешён"), "{m2}");
    refused(c.set_power("high"));
    refused(c.firewall(true, 50052));
    refused(c.speed_up(1));
    assert!(m.fake.find("spawn").is_empty() && m.fake.find("/setactive").is_empty());
    assert!(c.latency(3).ok());
}

#[test]
fn full_access_without_window_cannot_change_the_machine() {
    let me = pc();
    let m = start(&[(&me, Access::Full)], Confirm::Deny);
    let c = m.client(&me);
    assert!(c.rpc_status().is_ok());
    let e = refused(c.set_power("high"));
    assert!(e.contains("без окна"), "{e}");
    assert!(m.fake.find("powercfg /setactive").is_empty());
}

#[test]
fn config_roundtrip_and_validation() {
    let me = pc();
    let m = start(&[(&me, Access::Owner)], Confirm::Deny);
    let c = m.client(&me);
    let r = c
        .set_config(json!({"rpc_threads": "4", "rpc_cache": 1}))
        .unwrap();
    assert_eq!(r["ok"], true);
    let cfg = c.config().unwrap();
    assert_eq!(cfg["config"]["rpc_threads"], 4);
    assert_eq!(cfg["config"]["rpc_cache"], true);
    assert!(cfg["config"].get("shell_enabled").is_none());
    assert_eq!(m.agent_json()["rpc_threads"], 4);
    for bad in [
        json!({"shell_enabled": true}),
        json!({"allowed_clients": ["8.8.8.8"]}),
        json!({"rpc_port": 80}),
        json!({"rpc_threads": 0}),
        json!({"bin_dir": "Z:/нет/такой/папки"}),
        json!({"rpc_port": "abc"}),
    ] {
        let msg = refused(c.set_config(bad.clone()));
        assert!(msg.starts_with("Неверный запрос"), "{bad}: {msg}");
    }
    assert_eq!(m.agent_json()["shell_enabled"], false);
}

#[test]
fn owner_rpc_without_llama_explains_and_fake_records_commands() {
    let me = pc();
    let m = start(&[(&me, Access::Owner)], Confirm::Deny);
    let c = m.client(&me);
    let empty = tempfile::tempdir().unwrap();
    c.set_config(json!({"bin_dir": empty.path().to_string_lossy()}))
        .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let req = RpcStart {
        rpc_bind: "0.0.0.0".into(),
        rpc_port: port,
        rpc_threads: 5,
        rpc_device: String::new(),
        rpc_cache: false,
    };
    let e = refused(c.rpc_start(&req));
    assert!(e.contains("Укажите папку"), "{e}");
    assert_eq!(
        m.agent_json()["rpc_threads"],
        5,
        "параметры из запроса сохраняются, как у агента Link"
    );
    assert!(m.fake.find("spawn").is_empty());
    let st = c.rpc_stop().unwrap();
    assert!(!st.running);
    assert_eq!(c.log(20).unwrap(), "");
    // с rpc-server.exe в папке команда собирается, но запускает её прослойка
    std::fs::write(empty.path().join("ggml-rpc-server.exe"), b"").unwrap();
    let st = c.rpc_start(&req).unwrap();
    assert!(st.running);
    let spawned = m.fake.find("spawn");
    assert_eq!(spawned.len(), 1);
    assert!(
        spawned[0].ends_with(&format!("ggml-rpc-server.exe -H 0.0.0.0 -p {port} -t 5")),
        "{spawned:?}"
    );
    assert!(c.rpc_status().unwrap().running);
    assert!(!c.rpc_stop().unwrap().running);
    assert_eq!(m.fake.find("taskkill").len(), 1);
    // питание и брандмауэр — только команды прослойки
    assert!(c
        .set_power("high")
        .unwrap()
        .contains("Высокая производительность"));
    assert_eq!(
        m.fake.find("powercfg /setactive"),
        ["powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"]
    );
    refused(c.set_power("turbo"));
    c.firewall(true, 50052).unwrap();
    let add = m.fake.find(" add rule");
    assert!(
        add.len() == 1
            && add[0].contains("localport=50052")
            && add[0].ends_with("remoteip=127.0.0.1"),
        "{add:?}"
    );
    assert!(c.status().unwrap().firewall_rule);
    c.firewall(false, 50052).unwrap();
    assert!(!c.status().unwrap().firewall_rule);
}

#[test]
fn shell_is_off_until_switched_on_at_the_machine() {
    let (me, other) = (pc(), pc());
    let m = start(
        &[(&me, Access::Owner), (&other, Access::Full)],
        Confirm::Deny,
    );
    let c = m.client(&me);
    let run = ShellRun {
        cmd: "echo hi".into(),
        shell: "cmd".into(),
        timeout: 10,
        cwd: String::new(),
    };
    let e = refused(c.shell(run.clone()));
    assert!(e.contains("выключена"), "{e}");
    // включение — только на самой машине (bf-agent --shell on)
    let path = config::agent_path(&m.profile());
    let mut cfg = config::load(&path, &config::agent_defaults());
    cfg.insert("shell_enabled".into(), true.into());
    config::save(&path, &cfg).unwrap();
    let v = c.shell(run.clone()).unwrap();
    assert_eq!(v["rc"], 0);
    assert_eq!(v["out"], "fake: echo hi");
    assert_eq!(m.fake.find("cmd /d /c echo hi").len(), 1);
    assert!(m.profile().join("shell.log").exists());
    // сохранение настроек с ПК не выключает командную строку обратно
    c.set_config(json!({"rpc_threads": 3})).unwrap();
    assert_eq!(m.agent_json()["shell_enabled"], true);
    let bash = ShellRun {
        shell: "bash".into(),
        ..run.clone()
    };
    assert!(refused(c.shell(bash)).starts_with("Неверный запрос"));
    // «полный доступ» командной строки не получает
    let e = refused(m.client(&other).shell(run));
    assert!(e.contains("только владельцу"), "{e}");
}

#[test]
fn speed_both_ways() {
    let me = pc();
    let m = start(&[(&me, Access::Owner)], Confirm::Deny);
    let c = m.client(&me);
    assert!(c.speed_up(4).unwrap() > 0.0);
    assert!(c.speed_down(4).unwrap() > 0.0);
    refused(c.speed_down(4000));
}

/// Сопряжение как на машине: `bf-agent --pair` и человек у консоли.
#[test]
fn pairing_through_the_console() {
    let me = pc();
    let m = start(&[], Confirm::Console);
    let c = m.client(&me);
    let (granted, reply) = std::thread::scope(|s| {
        let h = s.spawn(|| c.pair());
        let mut out = vec![];
        let r = bf_agent::pair::console(
            &m.node,
            &mut "1\n".as_bytes(),
            &mut out,
            false,
            Duration::from_secs(20),
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains(&code(&me.1)),
            "консоль показывает код ПК: {text}"
        );
        (r, h.join().unwrap())
    });
    assert_eq!(granted.unwrap(), Some((code(&me.1), Access::Monitor)));
    assert_eq!(reply.unwrap(), "Monitor");
    assert!(c.status().is_ok());
    assert!(refused(c.rpc_stop()).contains("Полный доступ"));
    assert_eq!(State::load(&m.profile()).unwrap().trusted.len(), 1);
}

#[test]
fn locate_by_code_on_loopback() {
    let me = pc();
    let m = start(&[], Confirm::Deny);
    let ip = bflink_net::locate(&me, &code(&m.node.id.key()), m.node.id.addr.port()).unwrap();
    assert_eq!(ip, Ipv4Addr::LOCALHOST);
    assert!(bflink_net::locate(&me, &code(&pc().1), m.node.id.addr.port()).is_err());
}
