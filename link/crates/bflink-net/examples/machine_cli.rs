//! Машина без окна Link: `machine_cli <адрес> <код машины> <команда>`.
//!
//! Команды: `status`, `rpc-start [устройство|auto] [потоки] [cache]`, `rpc-stop`, `log [строк]`,
//! `speed [МиБ]`, `run <exe> [аргументы]`, `cat <путь>`, `put <откуда> <куда>`.

use bflink_core::Machine;
use bflink_net::{AgentClient, RpcStart};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!(
            "machine_cli <адрес> <код машины> status|rpc-start [устройство|auto] [потоки] [cache]|rpc-stop|log [строк]|speed|run|cat|put"
        );
        std::process::exit(2);
    }
    let m = Machine {
        host: a[1].clone(),
        key: a[2].clone(),
        ..Machine::default()
    };
    let c = AgentClient::for_machine(&m);
    let res: Result<(), String> = (|| {
        match a[3].as_str() {
            "status" => {
                let (s, ms) = c.status_timed().map_err(|e| e.to_string())?;
                println!("канал: {ms:.1} мс");
                println!(
                    "агент: {} admin={} ip={} bin_dir={} rpc_exe={}",
                    s.agent.version, s.agent.admin, s.agent.ip, s.agent.bin_dir, s.agent.rpc_exe
                );
                println!(
                    "rpc: running={} port={} port_open={} pid={}",
                    s.rpc.running, s.rpc.port, s.rpc.port_open, s.rpc.pid
                );
                println!(
                    "firewall_rule={} disk_free_gb={:?}",
                    s.firewall_rule, s.disk_free_gb
                );
                println!(
                    "система: {} | ЦП {} ({:.0}%) | ОЗУ {:?}",
                    s.system.host, s.system.cpu_name, s.system.cpu_load, s.system.ram
                );
                for g in &s.system.gpus {
                    println!("gpu: {g:?}");
                }
                println!(
                    "конфиг: {}",
                    c.config()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|e| e.to_string())
                );
                for d in c.devices().map_err(|e| e.to_string())? {
                    println!(
                        "устройство: {} {} {} МБ (свободно {:?})",
                        d.id, d.name, d.total_mb, d.free_mb
                    );
                }
            }
            "rpc-start" => {
                let req = RpcStart {
                    rpc_bind: "0.0.0.0".into(),
                    rpc_port: 50052,
                    rpc_threads: a.get(5).and_then(|t| t.parse().ok()).unwrap_or(8),
                    // «auto» — без -d, как Link при пустом rpc_device в конфиге машины
                    rpc_device: match a.get(4).map(String::as_str) {
                        None => "CUDA0".into(),
                        Some("auto") => String::new(),
                        Some(d) => d.to_string(),
                    },
                    rpc_cache: a.get(6).is_some_and(|c| c == "cache"),
                };
                let s = c.rpc_start(&req).map_err(|e| e.to_string())?;
                println!(
                    "rpc: running={} pid={} port={} cmd={}",
                    s.running, s.pid, s.port, s.cmd
                );
            }
            "speed" => {
                let mb: u32 = a.get(4).and_then(|v| v.parse().ok()).unwrap_or(256);
                let l = c.latency(20);
                println!(
                    "задержка канала (20 запросов): мин {:.1} / сред {:.1} / макс {:.1} мс, разброс {:.1} мс, потеряно {}",
                    l.min, l.avg, l.max, l.jitter, l.lost
                );
                for round in 1..=3 {
                    let up = c.speed_up(mb).map_err(|e| e.to_string())?;
                    let down = c.speed_down(mb).map_err(|e| e.to_string())?;
                    println!(
                        "прогон {round}, {mb} МиБ: ПК → машина {up:.0} Мбит/с ({:.1} МБ/с), машина → ПК {down:.0} Мбит/с ({:.1} МБ/с)",
                        up / 8.0,
                        down / 8.0
                    );
                }
            }
            "run" => {
                let exe = a.get(4).ok_or("run <exe> [аргументы...]")?;
                let rest: Vec<String> = a.iter().skip(5).cloned().collect();
                println!("{}", c.run(exe, &rest).map_err(|e| e.to_string())?);
            }
            "cat" => {
                let path = a.get(4).ok_or("cat <путь>")?;
                let data = c
                    .read_file(path, 16 * 1024 * 1024)
                    .map_err(|e| e.to_string())?;
                print!("{}", String::from_utf8_lossy(&data));
            }
            "put" => {
                // put <локальная папка или файл> <путь на машине>: папки — рекурсивно, существующие файлы пропускаются
                let (from, to) = (
                    a.get(4).ok_or("put <откуда> <куда>")?,
                    a.get(5).ok_or("put <откуда> <куда>")?,
                );
                fn up(
                    c: &AgentClient,
                    from: &std::path::Path,
                    to: &str,
                    n: &mut u32,
                ) -> Result<(), String> {
                    if from.is_dir() {
                        c.make_dir(to).map_err(|e| format!("{to}: {e}"))?;
                        for e in std::fs::read_dir(from).map_err(|e| e.to_string())? {
                            let e = e.map_err(|e| e.to_string())?;
                            up(
                                c,
                                &e.path(),
                                &format!("{to}\\{}", e.file_name().to_string_lossy()),
                                n,
                            )?;
                        }
                    } else {
                        let data = std::fs::read(from).map_err(|e| e.to_string())?;
                        match c.write_file(to, &data) {
                            Ok(()) => *n += 1,
                            Err(e) if e.to_string().contains("уже существует") => {}
                            Err(e) => return Err(format!("{to}: {e}")),
                        }
                    }
                    Ok(())
                }
                let mut n = 0;
                up(&c, std::path::Path::new(from), to, &mut n)?;
                println!("записано файлов: {n}");
            }
            "log" => {
                // хвост журнала rpc-server на машине: log [строк]
                let lines: u32 = a.get(4).and_then(|v| v.parse().ok()).unwrap_or(80);
                println!("{}", c.log(lines).map_err(|e| e.to_string())?);
            }
            "rpc-stop" => {
                let s = c.rpc_stop().map_err(|e| e.to_string())?;
                println!("rpc: running={}", s.running);
            }
            other => return Err(format!("неизвестная команда {other}")),
        }
        Ok(())
    })();
    if let Err(e) = res {
        eprintln!("ОШИБКА: {e}");
        std::process::exit(1);
    }
}
