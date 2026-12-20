//! Связь с машинами: клиент узла `bf-agent`, ключ этого ПК, поиск машины по коду,
//! задержка и скорость.
//!
//! Протокол — канал bf-core (Noise IK, как у OnePC): машина известна по коду устройства,
//! этот ПК — по своему коду из `%APPDATA%\BlackFoxLink\device.bin`; доступ — после
//! сопряжения (`bf-agent --pair` на машине).

pub mod client;
pub mod discover;
pub mod identity;
pub mod link;

pub use client::{AgentClient, AgentError, AgentStatus, Device, RpcStart, RpcState};
pub use discover::locate;
pub use link::{tcp_probe, Latency};
