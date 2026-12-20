use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Время установки TCP-соединения в мс; `None`, если порт закрыт.
pub fn tcp_probe(host: &str, port: u16, timeout: Duration) -> Option<f64> {
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let started = Instant::now();
    TcpStream::connect_timeout(&addr, timeout).ok()?;
    Some(started.elapsed().as_secs_f64() * 1000.0)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Latency {
    pub sent: u32,
    pub lost: u32,
    pub min: f64,
    pub avg: f64,
    pub max: f64,
    pub jitter: f64,
}

impl Latency {
    pub fn from_samples(sent: u32, ms: &[f64]) -> Self {
        let lost = sent.saturating_sub(ms.len() as u32);
        if ms.is_empty() {
            return Self {
                sent,
                lost,
                ..Self::default()
            };
        }
        let avg = ms.iter().sum::<f64>() / ms.len() as f64;
        Self {
            sent,
            lost,
            min: ms.iter().copied().fold(f64::INFINITY, f64::min),
            avg,
            max: ms.iter().copied().fold(0.0, f64::max),
            jitter: (ms.iter().map(|v| (v - avg).powi(2)).sum::<f64>() / ms.len() as f64).sqrt(),
        }
    }

    pub fn ok(&self) -> bool {
        self.lost < self.sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_statistics_count_losses() {
        let l = Latency::from_samples(4, &[2.0, 4.0, 6.0]);
        assert_eq!((l.sent, l.lost, l.min, l.avg, l.max), (4, 1, 2.0, 4.0, 6.0));
        assert!((l.jitter - 1.633).abs() < 0.01);
        assert!(!Latency::from_samples(3, &[]).ok());
    }

    #[test]
    fn probe_sees_open_and_closed_ports() {
        let srv = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = srv.local_addr().unwrap().port();
        assert!(tcp_probe("127.0.0.1", port, Duration::from_secs(1)).is_some());
        drop(srv);
        assert!(tcp_probe("127.0.0.1", port, Duration::from_millis(300)).is_none());
    }
}
