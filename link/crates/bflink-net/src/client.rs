//! Клиент узла `bf-agent` на машине: те же методы, что были у HTTP-клиента агента Link,
//! но поверх канала bf-core (Noise IK). Машину узнаём по её коду устройства: подменить её
//! в сети нельзя; она узнаёт этот ПК по его коду и пускает только после сопряжения.

use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use bf_agent::actions::{receive, Reply, Request, ShellRun};
use bf_agent::node::NEED_PAIRING;
use bf_core::wire::{decode, Addr, Channel, Identity, Key, BLOCK};
use bflink_core::{Machine, Snapshot};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::identity::{self, Secret};
use crate::link::Latency;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("нет связи с агентом: {0}")]
    Offline(String),
    #[error("нужно сопряжение: {0}")]
    Pairing(String),
    #[error("агент отказал: {0}")]
    Refused(String),
    #[error("непонятный ответ агента: {0}")]
    BadResponse(String),
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RpcState {
    pub running: bool,
    pub pid: u32,
    pub uptime: f64,
    pub port: u16,
    pub port_open: bool,
    pub cmd: String,
    pub external: Vec<u32>,
    pub external_cmd: String,
    /// Пояснение агента к ответу, например «Уже запущен.».
    pub note: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AgentInfo {
    pub version: String,
    pub shell_enabled: bool,
    pub admin: bool,
    pub bin_dir: String,
    pub rpc_exe: bool,
    pub ip: String,
    pub uptime: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AgentStatus {
    #[serde(flatten)]
    pub system: Snapshot,
    pub rpc: RpcState,
    pub agent: AgentInfo,
    pub firewall_rule: bool,
    pub disk_free_gb: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub total_mb: u64,
    pub free_mb: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RpcStart {
    pub rpc_bind: String,
    pub rpc_port: u16,
    pub rpc_threads: u32,
    pub rpc_device: String,
    pub rpc_cache: bool,
}

/// Самый большой ответ, который клиент примет (журнал, состояние, список моделей).
const MAX_REPLY: usize = 32 * 1024 * 1024;

pub struct AgentClient {
    /// `None` — ключ этого ПК из `device.bin`, читается при первом соединении.
    me: Option<Result<Secret, String>>,
    host: String,
    port: u16,
    key: Result<Key, String>,
}

/// Свой адрес и длина префикса сети, из которой виден `target`.
pub(crate) fn local_for(target: Ipv4Addr) -> Option<(Ipv4Addr, u8)> {
    if target.is_loopback() {
        return Some((Ipv4Addr::LOCALHOST, 32));
    }
    bf_agent::metrics::interfaces()
        .into_iter()
        .skip(1)
        .find(|&(ip, prefix)| {
            target.is_private()
                && prefix > 0
                && (u32::from(ip) ^ u32::from(target)).leading_zeros() >= u32::from(prefix)
        })
}

fn resolve(host: &str, port: u16) -> Result<Ipv4Addr, AgentError> {
    let host = host.trim();
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(ip);
    }
    (host, port)
        .to_socket_addrs()
        .map_err(|e| AgentError::Offline(format!("{host}: {e}")))?
        .find_map(|a| match a {
            SocketAddr::V4(v4) => Some(*v4.ip()),
            SocketAddr::V6(_) => None,
        })
        .ok_or_else(|| AgentError::Offline(bflink_i18n::trs(format!("{host}: нет адреса IPv4"))))
}

fn offline(e: impl std::fmt::Display) -> AgentError {
    AgentError::Offline(e.to_string())
}

impl AgentClient {
    /// Клиент с ключом этого ПК из `%APPDATA%\BlackFoxLink\device.bin`.
    pub fn for_machine(m: &Machine) -> Self {
        let mut c = Self::with_identity(Err(String::new()), &m.host, m.agent_port, &m.key);
        c.me = None;
        c
    }

    /// Клиент с явным ключом (тесты, другие программы).
    pub fn with_identity(me: Result<Secret, String>, host: &str, port: u16, key: &str) -> Self {
        let key = if key.trim().is_empty() {
            Err(bflink_i18n::tr("код машины не задан — выполните сопряжение").to_string())
        } else {
            decode(key).map_err(|e| bflink_i18n::trs(format!("неверный код машины: {e}")))
        };
        Self {
            me: Some(me),
            host: host.to_string(),
            port,
            key,
        }
    }

    fn connect(&self) -> Result<Channel, AgentError> {
        let key = self.key.clone().map_err(AgentError::Pairing)?;
        let me = match &self.me {
            Some(me) => me.clone(),
            None => identity::this_pc(),
        }
        .map_err(AgentError::Offline)?;
        let ip = resolve(&self.host, self.port)?;
        let (local, prefix) = local_for(ip)
            .ok_or_else(|| AgentError::Offline(bflink_i18n::trs(format!("{ip} не в локальной подсети этого ПК"))))?;
        let id = Identity::with_secret(Addr::new(local, 0), prefix, me).map_err(offline)?;
        id.connect(Addr::new(ip, self.port), key).map_err(|e| {
            AgentError::Offline(bflink_i18n::trs(format!(
                "{ip}:{} — {e}. Запущен ли bf-agent и тот ли код машины?",
                self.port
            )))
        })
    }

    fn get(c: &mut Channel) -> Result<Reply, AgentError> {
        match c.get::<Reply>(MAX_REPLY).map_err(offline)? {
            Reply::Error(e) if e.starts_with(NEED_PAIRING) => Err(AgentError::Pairing(
                bflink_i18n::tr("машина не знает этот ПК. Запустите на ней bf-agent --pair (pair_agent.bat)").into(),
            )),
            Reply::Error(e) => Err(AgentError::Refused(e)),
            other => Ok(other),
        }
    }

    /// Запрос с открытием канала: канал и первый ответ.
    fn open(&self, r: &Request) -> Result<(Channel, Reply), AgentError> {
        let mut c = self.connect()?;
        c.put(r).map_err(offline)?;
        let reply = Self::get(&mut c)?;
        Ok((c, reply))
    }

    fn json<T: DeserializeOwned>(&self, r: Request) -> Result<T, AgentError> {
        match self.open(&r)?.1 {
            Reply::Json(v) => {
                serde_json::from_value(v).map_err(|e| AgentError::BadResponse(e.to_string()))
            }
            other => Err(AgentError::BadResponse(format!("{other:?}"))),
        }
    }

    /// Запрос сопряжения: машина спросит у человека право. Ответ — выданное право
    /// (`Monitor`, `Full`, `Owner`). Ждёт ответа человека до ~75 с.
    pub fn pair(&self) -> Result<String, AgentError> {
        match self.open(&Request::Pair)?.1 {
            Reply::Ok(access) => Ok(access),
            other => Err(AgentError::BadResponse(format!("{other:?}"))),
        }
    }

    pub fn status(&self) -> Result<AgentStatus, AgentError> {
        self.json(Request::MachineStatus)
    }

    /// Состояние и время установки канала, мс.
    pub fn status_timed(&self) -> Result<(AgentStatus, f64), AgentError> {
        let t0 = Instant::now();
        let mut c = self.connect()?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        c.put(&Request::MachineStatus).map_err(offline)?;
        match Self::get(&mut c)? {
            Reply::Json(v) => serde_json::from_value(v)
                .map(|s| (s, ms))
                .map_err(|e| AgentError::BadResponse(e.to_string())),
            other => Err(AgentError::BadResponse(format!("{other:?}"))),
        }
    }

    pub fn devices(&self) -> Result<Vec<Device>, AgentError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct R {
            devices: Vec<Device>,
        }
        Ok(self.json::<R>(Request::Devices)?.devices)
    }

    pub fn rpc_status(&self) -> Result<RpcState, AgentError> {
        self.json(Request::RpcStatus)
    }

    pub fn rpc_start(&self, req: &RpcStart) -> Result<RpcState, AgentError> {
        let body = match serde_json::to_value(req) {
            Ok(Value::Object(m)) => m,
            _ => return Err(AgentError::BadResponse(bflink_i18n::tr("параметры RPC").into())),
        };
        self.json(Request::RpcStart(body))
    }

    pub fn rpc_stop(&self) -> Result<RpcState, AgentError> {
        self.json(Request::RpcStop)
    }

    pub fn log(&self, lines: u32) -> Result<String, AgentError> {
        let v: Value = self.json(Request::RpcLog(lines))?;
        Ok(v["text"].as_str().unwrap_or_default().to_string())
    }

    /// `plan`: `high`, `balanced` или `saver`.
    pub fn set_power(&self, plan: &str) -> Result<String, AgentError> {
        let v: Value = self.json(Request::Power(plan.into()))?;
        Ok(v["message"].as_str().unwrap_or_default().to_string())
    }

    /// Правило брандмауэра на машине: порт открывается только для адреса этого ПК.
    pub fn firewall(&self, open: bool, port: u16) -> Result<String, AgentError> {
        let v: Value = self.json(Request::Firewall {
            open,
            port: Some(port),
        })?;
        Ok(v["message"].as_str().unwrap_or_default().to_string())
    }

    pub fn config(&self) -> Result<Value, AgentError> {
        self.json(Request::GetConfig)
    }

    pub fn set_config(&self, changes: Value) -> Result<Value, AgentError> {
        let Value::Object(m) = changes else {
            return Err(AgentError::Refused(
                bflink_i18n::tr("Неверный запрос: ожидается объект JSON").into(),
            ));
        };
        self.json(Request::SetConfig(m))
    }

    pub fn models(&self) -> Result<Value, AgentError> {
        self.json(Request::Models)
    }

    /// Удалённая командная строка: только «Владелец» и только если включена на машине.
    pub fn shell(&self, run: ShellRun) -> Result<Value, AgentError> {
        self.json(Request::Shell(run))
    }

    /// Запустить программу на машине (полный путь к EXE). Право «Владелец» — без вопроса на машине,
    /// иначе машина спросит человека. Ответ — «PID n».
    pub fn run(&self, exe: &str, args: &[String]) -> Result<String, AgentError> {
        match self.open(&Request::Run(exe.to_string(), args.to_vec()))?.1 {
            Reply::Ok(s) => Ok(s),
            other => Err(AgentError::BadResponse(format!("{other:?}"))),
        }
    }

    /// Прочитать файл с машины целиком (до `limit` байт).
    pub fn read_file(&self, path: &str, limit: u64) -> Result<Vec<u8>, AgentError> {
        let (mut c, first) = self.open(&Request::Read(path.to_string()))?;
        let Reply::Size(size) = first else {
            return Err(AgentError::BadResponse(format!("{first:?}")));
        };
        if size > limit {
            return Err(AgentError::BadResponse(bflink_i18n::trs(format!(
                "файл {size} байт больше {limit}"
            ))));
        }
        let mut out = Vec::with_capacity(size as usize);
        receive(
            &mut c,
            size,
            |b| {
                out.extend_from_slice(b);
                Ok(())
            },
            || Ok(()),
        )
        .map_err(offline)?;
        Self::get(&mut c)?;
        Ok(out)
    }

    /// Записать новый файл на машину (существующий не перезаписывается).
    pub fn write_file(&self, path: &str, data: &[u8]) -> Result<(), AgentError> {
        let (mut c, first) = self.open(&Request::Write(path.to_string(), data.len() as u64))?;
        if !matches!(first, Reply::Ready) {
            return Err(AgentError::BadResponse(format!("{first:?}")));
        }
        for chunk in data.chunks(BLOCK) {
            c.send(chunk).map_err(offline)?;
        }
        c.send(&[]).map_err(offline)?;
        Self::get(&mut c)?;
        Ok(())
    }

    /// Создать папку на машине (уже существующая — не ошибка).
    pub fn make_dir(&self, path: &str) -> Result<(), AgentError> {
        match self.open(&Request::MakeDir(path.to_string())) {
            Ok(_) => Ok(()),
            Err(AgentError::Refused(e)) if e.contains("(os error 183)") => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// ПК → машина, Мбит/с.
    pub fn speed_up(&self, mb: u32) -> Result<f64, AgentError> {
        let size = u64::from(mb) * 1024 * 1024;
        let (mut c, first) = self.open(&Request::SpeedUp(size))?;
        if !matches!(first, Reply::Ready) {
            return Err(AgentError::BadResponse(format!("{first:?}")));
        }
        let started = Instant::now();
        let block = vec![0u8; BLOCK];
        let mut left = size;
        while left > 0 {
            let n = left.min(BLOCK as u64) as usize;
            c.send(&block[..n]).map_err(offline)?;
            left -= n as u64;
        }
        c.send(&[]).map_err(offline)?;
        Self::get(&mut c)?;
        Ok(mbit(size, started.elapsed()))
    }

    /// Машина → ПК, Мбит/с.
    pub fn speed_down(&self, mb: u32) -> Result<f64, AgentError> {
        let size = u64::from(mb) * 1024 * 1024;
        let started = Instant::now();
        let (mut c, first) = self.open(&Request::SpeedDown(size))?;
        if !matches!(first, Reply::Size(n) if n == size) {
            return Err(AgentError::BadResponse(format!("{first:?}")));
        }
        let mut got = 0u64;
        receive(
            &mut c,
            size,
            |b| {
                got += b.len() as u64;
                Ok(())
            },
            || Ok(()),
        )
        .map_err(offline)?;
        let dt = started.elapsed();
        Self::get(&mut c)?;
        Ok(mbit(got, dt))
    }

    /// Задержка: `n` раз установить канал и получить короткий ответ (мониторинг).
    pub fn latency(&self, n: u32) -> Latency {
        let mut samples = Vec::new();
        for _ in 0..n {
            let t0 = Instant::now();
            if self.open(&Request::Monitor).is_ok() {
                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Latency::from_samples(n, &samples)
    }
}

fn mbit(bytes: u64, dt: Duration) -> f64 {
    bytes as f64 * 8.0 / dt.as_secs_f64().max(1e-6) / 1e6
}
