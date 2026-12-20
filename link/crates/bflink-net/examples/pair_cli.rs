//! Сопряжение с машиной без окна Link: `cargo run -p bflink-net --example pair_cli -- <адрес> <код машины> [порт]`.
//! Ключ этого ПК — тот же `%APPDATA%\BlackFoxLink\device.bin`, что у bflink.exe.

use bflink_core::Machine;
use bflink_net::{identity, AgentClient};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("pair_cli <адрес> <код машины> [порт]");
        std::process::exit(2);
    }
    match identity::this_pc() {
        Ok(me) => println!("Код этого ПК: {}", identity::code(&me)),
        Err(e) => {
            eprintln!("Нет ключа этого ПК: {e}");
            std::process::exit(1);
        }
    }
    let m = Machine {
        host: a[1].clone(),
        key: a[2].clone(),
        agent_port: a
            .get(3)
            .and_then(|p| p.parse().ok())
            .unwrap_or(bflink_core::AGENT_PORT),
        ..Machine::default()
    };
    println!(
        "Запрос на {}:{} … ответьте в консоли машины (до ~75 с)",
        m.host, m.agent_port
    );
    match AgentClient::for_machine(&m).pair() {
        Ok(access) => println!("ПРАВО: {access}"),
        Err(e) => {
            eprintln!("ОШИБКА: {e}");
            std::process::exit(1);
        }
    }
}
