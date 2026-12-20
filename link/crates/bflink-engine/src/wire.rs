//! Кластер: слои модели на нескольких машинах (конвейер по слоям).
//!
//! Координатор держит эмбеддинги, логиты и свои слои; каждый воркер — непрерывный диапазон
//! слоёв и свой KV-кэш. Между машинами идёт только остаточный поток: `n_embd` чисел на токен.
//!
//! Протокол (TCP, одно соединение на пару координатор/воркер). Кадр: `u32` длина заголовка,
//! заголовок JSON, затем `payload` байт (активации f32, little-endian), если он объявлен.
//!
//! 1. воркер → `hello {version, engine, nonce, auth}`
//! 2. координатор → `open {version, proof, session, fingerprint, start, end}`,
//!    `proof` = HMAC-SHA256(ключ, nonce) в hex; без ключа — пусто
//! 3. воркер → `ready {start, end, device, gpu, past}` или `error`
//! 4. `forward {past, tokens, payload}` + активации → `result {tokens, payload}` + активации
//!
//! KV воркера обрезается до `past` из каждого запроса: откат координатора не требует
//! отдельной команды, а повтор шага перезаписывает те же позиции. Если у воркера меньше
//! позиций, чем `past` (перезапуск или чужая сессия), он отвечает `kv_lost` — координатор
//! пересчитывает диалог с начала.
//!
//! Содержимое не шифруется: в локальной сети активации видны. Ключ защищает от чужих
//! подключений к воркеру, а не от прослушивания.

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::ops::Range;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{EngineError, Model, Session};

pub const VERSION: u64 = 1;
const MAX_HEADER: usize = 64 * 1024;
/// Порция активаций: 64 тыс. токенов × 8192 чисел × 4 байта с запасом.
const MAX_PAYLOAD: usize = 2 << 30;
const CONNECT: Duration = Duration::from_secs(5);
/// Длинный промпт на процессоре воркера считается долго.
const REPLY: Duration = Duration::from_secs(900);

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn send(w: &mut impl Write, header: &Value, payload: &[f32]) -> io::Result<()> {
    let mut header = header.clone();
    if !payload.is_empty() {
        header["payload"] = json!(payload.len() * 4);
    }
    let text = serde_json::to_vec(&header).map_err(|e| bad(e.to_string()))?;
    w.write_all(&(text.len() as u32).to_le_bytes())?;
    w.write_all(&text)?;
    let mut bytes = Vec::with_capacity(payload.len() * 4);
    for v in payload {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    w.write_all(&bytes)?;
    w.flush()
}

fn receive(r: &mut impl Read) -> io::Result<(Value, Vec<f32>)> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_HEADER {
        return Err(bad(bflink_i18n::tr("заголовок слишком длинный")));
    }
    let mut text = vec![0; len];
    r.read_exact(&mut text)?;
    let header: Value = serde_json::from_slice(&text).map_err(|e| bad(e.to_string()))?;
    let bytes = match header.get("payload") {
        None => 0,
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n <= MAX_PAYLOAD && n % 4 == 0)
            .ok_or_else(|| bad(bflink_i18n::tr("неверный размер данных")))?,
    };
    let mut raw = vec![0; bytes];
    r.read_exact(&mut raw)?;
    let payload = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    Ok((header, payload))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// HMAC-SHA256 (RFC 2104).
fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |x: u8| block.map(|b| b ^ x);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// Сравнение без раннего выхода: время не выдаёт, сколько символов совпало.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut out = [0; N];
    getrandom::fill(&mut out).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(out)
}

/// Новый ключ кластера: 32 случайных байта системного генератора в hex.
pub fn new_key() -> io::Result<String> {
    random::<32>().map(|b| hex(&b))
}

/// Номер сессии координатора: воркер по нему отличает свой KV от чужого.
pub(crate) fn session_id() -> io::Result<String> {
    random::<8>().map(|b| hex(&b))
}

/// Ошибка, которую прислал воркер или сеть.
#[derive(Debug)]
pub struct WireError {
    /// `kv_lost`, `bad_request`, `engine`, `auth`, `network`.
    pub code: String,
    pub message: String,
}

impl From<WireError> for EngineError {
    fn from(e: WireError) -> Self {
        EngineError::Network(format!("{} ({})", e.message, e.code))
    }
}

fn network(e: io::Error) -> WireError {
    WireError {
        code: "network".into(),
        message: e.to_string(),
    }
}

/// Соединение координатора с одним воркером.
pub struct Client {
    pub addr: String,
    pub range: Range<usize>,
    key: Option<Vec<u8>>,
    session: String,
    fingerprint: String,
    link: Option<(BufReader<TcpStream>, BufWriter<TcpStream>)>,
    /// Что воркер сообщил о себе при подключении.
    pub device: String,
}

impl Client {
    pub(crate) fn new(
        addr: &str,
        range: Range<usize>,
        key: Option<Vec<u8>>,
        session: &str,
        model: &Model,
    ) -> Self {
        Self {
            addr: addr.to_string(),
            range,
            key,
            session: session.to_string(),
            fingerprint: model.fingerprint(),
            link: None,
            device: String::new(),
        }
    }

    /// Подключается, если ещё нет соединения; возвращает `past` воркера для этой сессии.
    pub(crate) fn connect(&mut self) -> Result<usize, WireError> {
        let addrs: Vec<SocketAddr> = self.addr.to_socket_addrs().map_err(network)?.collect();
        let stream = addrs
            .iter()
            .find_map(|a| TcpStream::connect_timeout(a, CONNECT).ok())
            .ok_or_else(|| WireError {
                code: "network".into(),
                message: bflink_i18n::trs(format!("воркер {} не отвечает", self.addr)),
            })?;
        stream.set_nodelay(true).map_err(network)?;
        stream.set_read_timeout(Some(REPLY)).map_err(network)?;
        let mut r = BufReader::new(stream.try_clone().map_err(network)?);
        let mut w = BufWriter::new(stream);
        let (hello, _) = receive(&mut r).map_err(network)?;
        if hello["type"] != "hello" || hello["version"].as_u64() != Some(VERSION) {
            return Err(WireError {
                code: "bad_request".into(),
                message: bflink_i18n::trs(format!("{} — не воркер bfmoe версии {VERSION}", self.addr)),
            });
        }
        let nonce = hello["nonce"].as_str().unwrap_or_default();
        let proof = self
            .key
            .as_ref()
            .map(|k| hex(&hmac(k, nonce.as_bytes())))
            .unwrap_or_default();
        let open = json!({
            "type": "open", "version": VERSION, "proof": proof, "session": self.session,
            "fingerprint": self.fingerprint, "start": self.range.start, "end": self.range.end,
        });
        send(&mut w, &open, &[]).map_err(network)?;
        let (ready, _) = receive(&mut r).map_err(network)?;
        check(&ready)?;
        self.device = ready["device"].as_str().unwrap_or("?").to_string();
        if let Some(gpu) = ready["gpu"].as_str() {
            self.device = format!("{} ({gpu})", self.device);
        }
        self.link = Some((r, w));
        Ok(ready["past"].as_u64().unwrap_or(0) as usize)
    }

    /// Прогоняет активации `x` через слои воркера; `past` — позиций уже в диалоге.
    pub(crate) fn forward(&mut self, past: usize, x: &mut [f32]) -> Result<(), WireError> {
        if self.link.is_none() {
            self.connect()?;
        }
        let result = self.exchange(past, x);
        if result.as_ref().is_err_and(|e| e.code == "network") {
            self.link = None; // следующий запрос подключится заново
        }
        result
    }

    fn exchange(&mut self, past: usize, x: &mut [f32]) -> Result<(), WireError> {
        let (r, w) = self.link.as_mut().expect(bflink_i18n::tr("подключено"));
        let ask = json!({ "type": "forward", "past": past });
        send(w, &ask, x).map_err(network)?;
        let (reply, data) = receive(r).map_err(network)?;
        check(&reply)?;
        if data.len() != x.len() {
            return Err(WireError {
                code: "bad_request".into(),
                message: bflink_i18n::tr("воркер вернул активации другого размера").into(),
            });
        }
        x.copy_from_slice(&data);
        Ok(())
    }
}

fn check(reply: &Value) -> Result<(), WireError> {
    if reply["type"] == "error" {
        return Err(WireError {
            code: reply["code"].as_str().unwrap_or("engine").into(),
            message: reply["message"].as_str().unwrap_or(bflink_i18n::tr("ошибка воркера")).into(),
        });
    }
    Ok(())
}

/// Как запускать участки на воркере.
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    pub threads: usize,
    /// `Some((позиций KV, слоёв экспертов на карте))` — считать на видеокарте.
    pub gpu: Option<(usize, usize)>,
    /// Общий ключ; `None` допустим только на loopback.
    pub key: Option<Vec<u8>>,
}

/// Состояние воркера между подключениями: KV переживает обрыв связи.
struct Held<'m> {
    range: Range<usize>,
    session: String,
    work: Session<'m>,
}

type Shared<'m> = std::sync::Mutex<Option<Held<'m>>>;

/// Принимает координаторов; каждое подключение — свой поток, участок модели общий.
/// Новый координатор перехватывает воркер: старое соединение получит `kv_lost`.
/// Возвращается только при ошибке слушающего сокета.
pub fn serve(listener: &TcpListener, model: &Model, o: &WorkerOptions) -> io::Result<()> {
    let held: Shared = std::sync::Mutex::new(None);
    std::thread::scope(|scope| loop {
        let (stream, peer) = listener.accept()?;
        let held = &held;
        scope.spawn(move || {
            match handle(stream, model, o, held) {
                Ok(()) => {}
                // координатор закрыл соединение или его процесс остановлен — обычное дело
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::UnexpectedEof
                    ) => {}
                Err(e) => eprintln!("bfmoe worker: {peer}: {e}"),
            }
        });
    })
}

/// Захватывает воркер для сессии `session` и слоёв `range`: при другом участке грузит
/// его заново, при другой сессии очищает KV.
fn claim<'a, 'm>(
    held: &'a mut Option<Held<'m>>,
    model: &'m Model,
    o: &WorkerOptions,
    range: &Range<usize>,
    session: &str,
) -> Result<&'a mut Held<'m>, String> {
    if held.as_ref().is_none_or(|h| h.range != *range) {
        *held = None; // освобождаем видеопамять прежнего участка
        let work =
            Session::range(model, range.clone(), o.threads, o.gpu).map_err(|e| e.to_string())?;
        eprintln!(
            "bfmoe worker: слои {}..{} на {}",
            range.start,
            range.end,
            work.gpu_name().unwrap_or("процессоре")
        );
        *held = Some(Held {
            range: range.clone(),
            session: String::new(),
            work,
        });
    }
    let h = held.as_mut().expect(bflink_i18n::tr("создан выше"));
    if h.session != session {
        h.session = session.to_string();
        h.work.truncate(0);
    }
    Ok(h)
}

fn handle<'m>(
    stream: TcpStream,
    model: &'m Model,
    o: &WorkerOptions,
    held: &Shared<'m>,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // открытие ждём недолго; дальше координатор может молчать между ответами
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut r = BufReader::new(stream.try_clone()?);
    let mut w = BufWriter::new(stream);
    let nonce = hex(&random::<16>()?);
    let hello = json!({
        "type": "hello", "version": VERSION, "engine": "bfmoe", "nonce": nonce,
        "auth": o.key.is_some(),
    });
    send(&mut w, &hello, &[])?;
    let (open, _) = receive(&mut r)?;
    let refuse = |w: &mut BufWriter<TcpStream>, code: &str, message: String| {
        send(
            w,
            &json!({"type": "error", "code": code, "message": message}),
            &[],
        )?;
        Err(bad(message))
    };
    if open["type"] != "open" || open["version"].as_u64() != Some(VERSION) {
        return refuse(&mut w, "bad_request", bflink_i18n::tr("ожидалось open версии 1").into());
    }
    if let Some(key) = &o.key {
        let expected = hex(&hmac(key, nonce.as_bytes()));
        if !same(
            open["proof"].as_str().unwrap_or("").as_bytes(),
            expected.as_bytes(),
        ) {
            return refuse(&mut w, "auth", bflink_i18n::tr("неверный ключ кластера").into());
        }
    }
    if open["fingerprint"].as_str() != Some(&model.fingerprint()) {
        return refuse(
            &mut w,
            "bad_request",
            bflink_i18n::tr("у воркера другой файл модели (отпечаток не совпал)").into(),
        );
    }
    let layers = model.layers.len();
    let range = match open["start"].as_u64().zip(open["end"].as_u64()) {
        Some((s, e)) if s < e && e as usize <= layers => s as usize..e as usize,
        _ => {
            return refuse(
                &mut w,
                "bad_request",
                bflink_i18n::trs(format!("неверный диапазон слоёв (их {layers})")),
            )
        }
    };
    let session = open["session"].as_str().unwrap_or("").to_string();
    let ready = {
        let mut guard = held.lock().unwrap_or_else(|p| p.into_inner());
        match claim(&mut guard, model, o, &range, &session) {
            Ok(h) => json!({
                "type": "ready", "start": range.start, "end": range.end, "past": h.work.len(),
                "device": if h.work.gpu_name().is_some() { "cuda" } else { "cpu" },
                "gpu": h.work.gpu_name(),
            }),
            Err(e) => return refuse(&mut w, "engine", e),
        }
    };
    send(&mut w, &ready, &[])?;
    r.get_ref().set_read_timeout(None)?;
    let width = model.config.n_embd;
    loop {
        let (ask, mut x) = match receive(&mut r) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let reply = match (ask["type"].as_str(), ask["past"].as_u64()) {
            (Some("forward"), Some(past)) if !x.is_empty() && x.len() % width == 0 => {
                let mut guard = held.lock().unwrap_or_else(|p| p.into_inner());
                step(
                    &mut guard,
                    model,
                    o,
                    &range,
                    &session,
                    past as usize,
                    &mut x,
                )
            }
            _ => json!({"type": "error", "code": "bad_request", "message": "неверный запрос"}),
        };
        let ok = reply["type"] == "result";
        send(&mut w, &reply, if ok { &x } else { &[] })?;
    }
}

/// Один шаг `forward`. Чужая сессия или чужой участок: с нуля — захват, иначе `kv_lost`.
fn step<'m>(
    held: &mut Option<Held<'m>>,
    model: &'m Model,
    o: &WorkerOptions,
    range: &Range<usize>,
    session: &str,
    past: usize,
    x: &mut [f32],
) -> Value {
    let error =
        |code: &str, message: String| json!({"type": "error", "code": code, "message": message});
    let ours = held
        .as_ref()
        .is_some_and(|h| h.range == *range && h.session == session);
    let h = match (ours, past) {
        (true, _) | (false, 0) => match claim(held, model, o, range, session) {
            Ok(h) => h,
            Err(e) => return error("engine", e),
        },
        (false, _) => return error("kv_lost", bflink_i18n::tr("воркер перехватил другой координатор").into()),
    };
    if past > h.work.len() {
        return error(
            "kv_lost",
            bflink_i18n::trs(format!("у воркера {} позиций, запрошено {past}", h.work.len())),
        );
    }
    match h.work.forward(past, x) {
        Ok(()) => json!({"type": "result"}),
        Err(e) => error("engine", e.to_string()),
    }
}

/// Ключ кластера: содержимое файла (без пробелов по краям) или переменная `BFMOE_KEY`.
pub fn load_key(file: Option<&std::path::Path>) -> Result<Option<Vec<u8>>, String> {
    let text = match file {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| bflink_i18n::trs(format!("ключ кластера {}: {e}", path.display())))?,
        None => match std::env::var("BFMOE_KEY") {
            Ok(v) => v,
            Err(_) => return Ok(None),
        },
    };
    let key = text.trim();
    if key.len() < 16 {
        return Err(bflink_i18n::tr("ключ кластера короче 16 символов").into());
    }
    Ok(Some(key.as_bytes().to_vec()))
}

/// `адрес=начало..конец` → (адрес, диапазон).
pub fn parse_remote(text: &str) -> Result<(String, Range<usize>), String> {
    let (addr, range) = text.rsplit_once('=').ok_or_else(|| {
        bflink_i18n::trs(format!("{text}: нужно адрес=начало..конец, например 192.168.1.5:7070=12..24"))
    })?;
    let (a, b) = range
        .split_once("..")
        .ok_or_else(|| bflink_i18n::trs(format!("{text}: диапазон пишется как начало..конец")))?;
    let num = |s: &str| {
        s.trim()
            .parse::<usize>()
            .map_err(|e| format!("{text}: {e}"))
    };
    let (a, b) = (num(a)?, num(b)?);
    if a >= b {
        return Err(bflink_i18n::trs(format!("{text}: пустой диапазон")));
    }
    Ok((addr.to_string(), a..b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        let mac = hmac(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn frames_round_trip() {
        let mut buf = Vec::new();
        send(
            &mut buf,
            &json!({"type": "forward", "past": 3}),
            &[1.5, -2.0],
        )
        .unwrap();
        let (h, p) = receive(&mut buf.as_slice()).unwrap();
        assert_eq!(h["past"], 3);
        assert_eq!(p, [1.5, -2.0]);
    }

    #[test]
    fn remote_spec() {
        assert_eq!(
            parse_remote("10.0.0.2:7070=12..24").unwrap(),
            ("10.0.0.2:7070".into(), 12..24)
        );
        assert!(parse_remote("10.0.0.2:7070=5..5").is_err());
        assert!(parse_remote("10.0.0.2:7070").is_err());
    }
}
