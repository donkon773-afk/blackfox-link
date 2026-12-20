//! Контур Shield (перенос части `tests/test_agent_dos.py` про порт контура и `test_agent_old_shield.py`
//! в части «агент с файлами контура обслуживает хаб»): mTLS 1.3 с сертификатом хаба от ЦС кластера,
//! MAGIC и сырой TLS, один порт (mux) и отдельный порт, отказ сертификату узла и клиенту без сертификата,
//! прокси `/llm/<порт>/…`. Сертификаты выпускаются как у хаба (`hub/crates/bf-hub/src/shield.rs`).
mod common;
use common::*;

use bf_agent::hubnode::{Config, FakeNodeHost, HubNode, shield};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
            KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

struct Pki {
    ca_pem: String,
    hub: (Vec<CertificateDer<'static>>, Vec<u8>),
    evil: (Vec<CertificateDer<'static>>, Vec<u8>),
    other_ca_hub: (Vec<CertificateDer<'static>>, Vec<u8>),
    node: (String, String),
}

fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::OrganizationName, "BlackFox");
    d.push(DnType::CommonName, cn);
    d
}

fn ca() -> (String, KeyPair) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.distinguished_name = dn("BlackFox Cluster CA test");
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    (p.self_signed(&key).unwrap().pem(), key)
}

fn leaf(ca_pem: &str, ca_key: &KeyPair, cn: &str) -> (String, KeyPair) {
    let issuer = Issuer::from_ca_cert_pem(ca_pem, ca_key).unwrap();
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.distinguished_name = dn(cn);
    p.is_ca = IsCa::ExplicitNoCa;
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth, ExtendedKeyUsagePurpose::ClientAuth];
    p.use_authority_key_identifier_extension = true;
    p.subject_alt_names.push(SanType::IpAddress("127.0.0.1".parse().unwrap()));
    (p.signed_by(&key, &issuer).unwrap().pem(), key)
}

fn client((pem, key): (String, KeyPair)) -> (Vec<CertificateDer<'static>>, Vec<u8>) {
    let der = rustls_pemfile::certs(&mut pem.as_bytes()).map(|c| c.unwrap()).collect();
    (der, key.serialize_der())
}

fn pki() -> Pki {
    let (ca_pem, ca_key) = ca();
    let (other_pem, other_key) = ca();
    let node = leaf(&ca_pem, &ca_key, "node:test");
    Pki {
        hub: client(leaf(&ca_pem, &ca_key, "hub")),
        evil: client(leaf(&ca_pem, &ca_key, "node:evil")),
        other_ca_hub: client(leaf(&other_pem, &other_key, "hub")),
        node: (node.0, node.1.serialize_pem()),
        ca_pem,
    }
}

fn shield_agent(p: &Pki, tune: impl FnOnce(&mut Config)) -> Agent {
    let dir = tempfile::tempdir().unwrap();
    let sd = dir.path().join("shield");
    std::fs::create_dir_all(&sd).unwrap();
    std::fs::write(sd.join("ca.crt"), &p.ca_pem).unwrap();
    std::fs::write(sd.join("node.crt"), &p.node.0).unwrap();
    std::fs::write(sd.join("node.key"), &p.node.1).unwrap();
    let mut cfg = Config::test(dir.path(), SECRET);
    cfg.shield_dir = Some(dir.path().to_path_buf());
    cfg.mux = true;
    tune(&mut cfg);
    let host = Arc::new(FakeNodeHost::new());
    let node = HubNode::start_with(cfg, host.clone(), None).unwrap();
    *node.ts_override.lock().unwrap() = Some(json!({"available": false}));
    Agent { node, host, dir }
}

fn cfg_for(p: &Pki, who: Option<&(Vec<CertificateDer<'static>>, Vec<u8>)>) -> Arc<rustls::ClientConfig> {
    let c = who.map(|(certs, key)| (certs.clone(), PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.clone()))));
    shield::client_config_for(Some(&p.ca_pem), c, "node:test").unwrap()
}

fn shield_get(cfg: Arc<rustls::ClientConfig>, port: u16, target: &str, headers: &[(String, String)], magic: bool) -> Result<(u16, Vec<u8>), String> {
    shield::request(cfg, magic, "GET", &format!("https://127.0.0.1:{port}{target}"), headers, b"", Duration::from_secs(10))
        .map_err(|e| format!("{}: {}", e.code, e.message))
}

#[test]
fn hub_certificate_served_on_one_port_with_magic_and_raw_tls() {
    let p = pki();
    let a = shield_agent(&p, |_| {});
    assert!(a.node.mux());
    let port = a.node.port();
    let hub = cfg_for(&p, Some(&p.hub));
    for magic in [true, false] {
        let (st, body) = shield_get(hub.clone(), port, "/telemetry", &[], magic).unwrap();
        assert_eq!(st, 200, "magic={magic}");
        assert!(serde_json::from_slice::<Value>(&body).unwrap()["halt"].is_object());
        // по контуру /sysinfo — всё равно по подписи (хаб — доверенный, но подпись проверяется)
        let (st, _) = shield_get(hub.clone(), port, "/sysinfo?light=1", &[], magic).unwrap();
        assert_eq!(st, 403);
        let h = sign_headers(Sign::V1(SECRET), "GET", "/sysinfo", b"");
        let (st, _) = shield_get(hub.clone(), port, "/sysinfo?light=1", &h, magic).unwrap();
        assert_eq!(st, 200);
    }
    // открытый HTTP на том же порту — с самой машины
    assert_eq!(get(&a, "/health", Sign::None).status, 200);
    // исполнение по контуру — по подписи
    let body = serde_json::to_vec(&json!({"action": "disk_usage", "args": {}})).unwrap();
    let mut h = sign_headers(Sign::V1(SECRET), "POST", "/exec", &body);
    h.push(("Content-Type".into(), "application/json".into()));
    let (st, out) = shield::request(hub.clone(), true, "POST", &format!("https://127.0.0.1:{port}/exec"), &h, &body, Duration::from_secs(10)).unwrap();
    assert!(st == 200 && serde_json::from_slice::<Value>(&out).unwrap()["ok"] == true);
    let (st, _) = shield::request(hub, true, "POST", &format!("https://127.0.0.1:{port}/exec"), &[], &body, Duration::from_secs(10)).unwrap();
    assert_eq!(st, 403);
}

#[test]
fn node_certificate_other_ca_and_no_certificate_refused() {
    let p = pki();
    let a = shield_agent(&p, |_| {});
    let port = a.node.port();
    // сертификат узла (в т.ч. отозванного) — не хаб: соединение рвётся сразу после рукопожатия
    let r = shield_get(cfg_for(&p, Some(&p.evil)), port, "/telemetry", &[], true);
    assert!(r.is_err() || r.as_ref().unwrap().0 != 200, "{r:?}");
    // сертификат «hub» чужого ЦС и клиент без сертификата — рукопожатие не проходит
    assert!(shield_get(cfg_for(&p, Some(&p.other_ca_hub)), port, "/telemetry", &[], true).is_err());
    assert!(shield_get(cfg_for(&p, None), port, "/telemetry", &[], true).is_err());
    // хаб после этого работает
    assert_eq!(shield_get(cfg_for(&p, Some(&p.hub)), port, "/health", &[], true).unwrap().0, 200);
}

#[test]
fn separate_shield_port_keeps_open_agent_on_loopback() {
    let p = pki();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let a = shield_agent(&p, |c| {
        c.mux = false;
        c.shield_port = Some(free);
        c.bind = "0.0.0.0".parse().unwrap();
    });
    assert!(a.node.addr.ip().is_loopback(), "открытый агент — только 127.0.0.1");
    let sp = a.node.shield_addr.lock().unwrap().expect("порт контура").port();
    assert_eq!(sp, free);
    assert_eq!(shield_get(cfg_for(&p, Some(&p.hub)), sp, "/health", &[], true).unwrap().0, 200);
    assert_eq!(get(&a, "/health", Sign::None).status, 200);
}

#[test]
fn shield_files_missing_refuse_startup() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::test(dir.path(), SECRET);
    cfg.shield_dir = Some(dir.path().to_path_buf());
    let e = HubNode::start_with(cfg, Arc::new(FakeNodeHost::new()), None).err().expect("отказ");
    assert!(e.to_string().contains("refusing unprotected agent startup"), "{e}");
}

#[test]
fn llm_proxy_through_shield_only_allowed_ports() {
    // поддельный LLM-сервер на 127.0.0.1
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let llm_port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut s = s;
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
            let body = json!({"object": "list", "path": path}).to_string();
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let p = pki();
    let a = shield_agent(&p, |c| c.llm_ports = vec![llm_port]);
    let hub = cfg_for(&p, Some(&p.hub));
    let (st, body) = shield_get(hub.clone(), a.node.port(), &format!("/llm/{llm_port}/v1/models"), &[], true).unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(st == 200 && v["path"] == "/v1/models", "{st} {v}");
    // порт, которого нет среди разрешённых и на котором не слушает LLM, — отказ
    let (st, _) = shield_get(hub, a.node.port(), "/llm/9/v1/models", &[], true).unwrap();
    assert_eq!(st, 403);
    // открытым HTTP /llm/ не проксируется
    assert_eq!(get(&a, &format!("/llm/{llm_port}/v1/models"), Sign::V1(SECRET)).status, 404);
}

/// Поддельный контур хаба: mTLS с сертификатом «hub», клиент — сертификат ЦС кластера; проверяет подпись
/// v2 узла (направление n2h) функцией bf-proto хаба и отвечает `answer`. -> (порт, принятые запросы).
fn fake_hub(p: &Pki, hub_pem: &(String, String), answer: Value) -> (u16, Arc<std::sync::Mutex<Vec<(String, Value, bool)>>>) {
    let prov = shield::provider();
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_pemfile::certs(&mut p.ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), prov.clone()).build().unwrap();
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut hub_pem.0.as_bytes()).map(|c| c.unwrap()).collect();
    let key = rustls_pemfile::private_key(&mut hub_pem.1.as_bytes()).unwrap().unwrap();
    let cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(prov)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)
            .unwrap(),
    );
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        let mut nonces = bf_proto::NonceCache::new();
        for s in l.incoming().flatten() {
            let mut s = s;
            let mut magic = [0u8; 5];
            if s.read_exact(&mut magic).is_err() || &magic != bf_proto::shield::MAGIC {
                continue;
            }
            let conn = rustls::ServerConnection::new(cfg.clone()).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, s);
            let mut buf = vec![];
            let mut b = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                if tls.read(&mut b).unwrap_or(0) == 0 {
                    break;
                }
                buf.push(b[0]);
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            let hv = |k: &str| head.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.trim().to_string())).unwrap_or_default();
            let mut body = vec![0u8; hv("Content-Length").parse().unwrap_or(0)];
            let _ = tls.read_exact(&mut body);
            let creds = bf_proto::sign_v2::NodeCreds { node_id: NODE_ID.into(), kver: 1, k_node: k_node(), prev: None };
            let h = bf_proto::sign_v2::Headers { node: hv("X-BF-Node"), kver: hv("X-BF-Kver"), ts: hv("X-BF-Ts"), nonce: hv("X-BF-Nonce"), sig: hv("X-BF-Sig2") };
            let ok = bf_proto::sign_v2::verify_signature(Some(&creds), "POST", &path, &body, &h, bf_proto::sign_v2::Direction::N2h,
                                                         bf_proto::unix_now(), Some((&mut nonces, bf_proto::unix_now()))).is_ok();
            s2.lock().unwrap().push((path, serde_json::from_slice(&body).unwrap_or(Value::Null), ok));
            let out = if ok { answer.to_string() } else { json!({"error": "bad_signature"}).to_string() };
            let _ = write!(tls, "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                           if ok { "200 OK" } else { "403 Forbidden" }, out.len());
            let _ = tls.flush();
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    (port, seen)
}

#[test]
fn hello_to_hub_signed_n2h_and_halt_synced() {
    let (ca_pem, ca_key) = ca();
    let hub = leaf(&ca_pem, &ca_key, "hub");
    let node = leaf(&ca_pem, &ca_key, "node:test");
    let p = Pki {
        hub: client(leaf(&ca_pem, &ca_key, "hub")),
        evil: client(leaf(&ca_pem, &ca_key, "node:evil")),
        other_ca_hub: client(leaf(&ca_pem, &ca_key, "hub")),
        node: (node.0, node.1.serialize_pem()),
        ca_pem: ca_pem.clone(),
    };
    let (hub_port, seen) = fake_hub(&p, &(hub.0, hub.1.serialize_pem()), json!({"ok": true, "halt": true, "halt_reason": "kill-switch"}));
    let d = tempfile::tempdir().unwrap();
    let sd = d.path().join("shield");
    std::fs::create_dir_all(&sd).unwrap();
    std::fs::write(sd.join("ca.crt"), &p.ca_pem).unwrap();
    std::fs::write(sd.join("node.crt"), &p.node.0).unwrap();
    std::fs::write(sd.join("node.key"), &p.node.1).unwrap();
    std::fs::write(sd.join("node.json"), json!({"identity": "node:test", "hub_url": format!("https://127.0.0.1:{hub_port}"), "hub_identity": "hub"}).to_string()).unwrap();
    write_creds(d.path(), false);
    // узел, зачисленный по коду: личность и контур в папке агента — один порт находится сам
    let n = HubNode::start_with(Config::test(d.path(), ""), Arc::new(FakeNodeHost::new()), None).unwrap();
    assert!(n.mux() && n.has_creds());
    let res = bf_agent::hubnode::enroll::hello_once(&n).unwrap().expect("hello отправлен");
    assert_eq!(res["halt"], true);
    let got = seen.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    let (path, body, ok) = &got[0];
    assert!(ok, "подпись n2h узла не принята хабом");
    assert_eq!((path.as_str(), body["node_id"].as_str(), body["agent_version"].as_str()), ("/api/node/hello", Some(NODE_ID), Some("2.4")));
    assert!(n.halt.lock().unwrap().active, "kill-switch хаба применён");
    n.shutdown();
}
