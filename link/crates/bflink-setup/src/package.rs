//! Сборка zip для новой Windows-машины: `bf-agent.exe`, настройки rpc-server и батники.
//!
//! `bf-agent.exe` берётся рядом с `bflink.exe` (его кладёт туда `scripts\release.ps1`; при
//! разработке — тот же `target`). Секретов в пакете нет: доступ даёт сопряжение, а ключ
//! машины `bf-agent` создаёт сам при первом запуске.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use bflink_core::{Machine, AGENT_PORT};
use serde_json::json;
use zip::write::SimpleFileOptions;

/// Папка в архиве.
pub const ROOT: &str = "BlackFoxAgent";

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("не удалось записать пакет: {0}")]
    Io(#[from] io::Error),
    #[error("ошибка архива: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("не найден {0}: он должен лежать рядом с bflink.exe (соберите выпуск scripts\\release.ps1)")]
    NoAgent(String),
}

#[derive(Debug, Clone)]
pub struct PackageParams {
    pub agent_port: u16,
    pub rpc_port: u16,
    pub rpc_bind: String,
    pub rpc_threads: u32,
    pub rpc_device: String,
    pub rpc_cache: bool,
}

impl PackageParams {
    pub fn for_machine(m: &Machine) -> Self {
        // слушать именно на адресе машины; имя вместо IP rpc-server не примет
        let rpc_bind = if m.host.parse::<std::net::Ipv4Addr>().is_ok() {
            m.host.clone()
        } else {
            "0.0.0.0".into()
        };
        Self {
            agent_port: m.agent_port,
            rpc_port: m.rpc_port,
            rpc_bind,
            rpc_threads: 8,
            rpc_device: "Vulkan0".into(),
            rpc_cache: true,
        }
    }
}

/// `bf-agent.exe` рядом с этой программой.
pub fn agent_exe() -> PathBuf {
    std::env::current_exe()
        .map(|p| p.with_file_name("bf-agent.exe"))
        .unwrap_or_else(|_| PathBuf::from("bf-agent.exe"))
}

/// Батник, который при необходимости перезапускает себя от имени администратора:
/// без этого узел не слушает локальную сеть и не открывает порт в брандмауэре.
/// Только ASCII: cmd неверно читает строки UTF-8 с кириллицей и пропускает команды;
/// пояснения на русском печатает сам bf-agent и README.txt.
fn elevated(body: &str) -> String {
    format!(
        "@echo off\nchcp 65001 >nul\n\
         net session >nul 2>&1 || (powershell -NoProfile -Command \"Start-Process -FilePath '%~f0' -Verb RunAs\" & exit /b)\n\
         cd /d \"%~dp0\"\n{body}\npause\n"
    )
}

/// Батники пакета: (имя, текст с переводами строк `\n`). Что делает каждый — в README.txt.
pub fn bats(agent_port: u16) -> Vec<(&'static str, String)> {
    let port = if agent_port == AGENT_PORT {
        String::new()
    } else {
        format!(" --port {agent_port}")
    };
    vec![
        // узел в окне консоли: окно должно оставаться открытым
        ("start_agent.bat", elevated(&format!("bf-agent.exe{port}"))),
        // сопряжение: код машины, затем код ПК и выбор права
        ("pair_agent.bat", elevated(&format!("bf-agent.exe --pair{port}"))),
        ("install_autostart.bat", elevated("bf-agent.exe --autostart on")),
        ("remove_autostart.bat", elevated("bf-agent.exe --autostart off")),
        // включение спрашивает подтверждение у человека
        ("enable_shell.bat", elevated("bf-agent.exe --shell on")),
        ("disable_shell.bat", elevated("bf-agent.exe --shell off")),
    ]
}

pub const README: &str = r"BlackFox Agent — узел машины для BlackFox Link

Что это
  bf-agent.exe — программа, через которую BlackFox Link на ПК управляет этой машиной:
  запускает и останавливает RPC-сервер llama.cpp, меняет схему питания, открывает порт
  в брандмауэре только для вашего ПК, показывает загрузку и журналы. Python не нужен.

Как запустить
  1. Распакуйте эту папку куда угодно (например, C:\BlackFoxAgent).
  2. Запустите pair_agent.bat. Он попросит права администратора, покажет адрес и КОД
     ЭТОЙ МАШИНЫ и будет ждать запрос.
  3. В BlackFox Link на ПК: «Машины» → машина → «Сопряжение»: введите адрес и код
     машины, нажмите «Отправить запрос».
  4. Здесь появится код ПК. Сверьте его с «Кодом этого ПК» в Link и выберите право:
     3 — «владелец» (Link сможет запускать RPC, менять питание и брандмауэр).
  5. Запустите start_agent.bat (окно должно оставаться открытым) или один раз
     install_autostart.bat — тогда узел будет запускаться сам при входе в Windows.

Безопасность
  * Связь шифруется (Noise), машина пускает только сопряжённые ПК и только из своей
    локальной подсети. Без окна новые запросы и действия «полного доступа» отклоняются
    и пишутся в profiles\default\audit.log.
  * Ключ машины и разрешения — в profiles\default\state.bin, зашифрованы для этой
    учётной записи Windows. Скопированный на другой ПК файл не откроется.
  * RPC-сервер llama.cpp сам по себе без пароля: откройте его порт только для вашего ПК
    (кнопка «Открыть порт для этого ПК» в Link).

Удалённая командная строка (только для права «владелец») по умолчанию ВЫКЛЮЧЕНА.
  Включить: enable_shell.bat, выключить: disable_shell.bat. Команды пишутся в
  profiles\default\shell.log.
Автозапуск: install_autostart.bat. Убрать: remove_autostart.bat.
";

pub fn build_package(out: &Path, p: &PackageParams, agent: &Path) -> Result<(), PackageError> {
    if !agent.is_file() {
        return Err(PackageError::NoAgent(agent.display().to_string()));
    }
    let exe = std::fs::read(agent)?;
    let agent_json = json!({
        "bin_dir": "",
        "rpc_bind": p.rpc_bind,
        "rpc_port": p.rpc_port,
        "rpc_threads": p.rpc_threads,
        "rpc_device": p.rpc_device,
        "rpc_cache": p.rpc_cache,
        "model_dir": "",
        "shell_enabled": false,
        "allowed_clients": [],
    });
    let crlf = |s: &str| s.replace('\n', "\r\n").into_bytes();
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (format!("{ROOT}/bf-agent.exe"), exe),
        (
            format!("{ROOT}/profiles/default/agent.json"),
            format!("{agent_json:#}").into_bytes(),
        ),
    ];
    for (name, text) in bats(p.agent_port) {
        files.push((format!("{ROOT}/{name}"), crlf(&text)));
    }
    files.push((format!("{ROOT}/README.txt"), crlf(README)));

    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = out.with_extension("zip.tmp");
    let mut z = zip::ZipWriter::new(std::fs::File::create(&tmp)?);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        z.start_file(name, options)?;
        z.write_all(&data)?;
    }
    z.finish()?;
    std::fs::rename(&tmp, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn package_has_agent_settings_and_bats_but_no_python() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("bf-agent.exe");
        let out = dir.path().join("out").join("agent.zip");
        let m = Machine {
            host: "192.168.0.84".into(),
            agent_port: 45400,
            ..Machine::default()
        };
        let p = PackageParams::for_machine(&m);
        assert!(matches!(
            build_package(&out, &p, &exe),
            Err(PackageError::NoAgent(_))
        ));
        std::fs::write(&exe, b"MZ fake").unwrap();
        build_package(&out, &p, &exe).unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
        let mut names: Vec<String> = z
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        names.sort();
        assert!(names.iter().all(|n| n.starts_with("BlackFoxAgent/")));
        assert!(!names.iter().any(|n| n.ends_with(".py")), "{names:?}");
        for need in [
            "BlackFoxAgent/bf-agent.exe",
            "BlackFoxAgent/profiles/default/agent.json",
            "BlackFoxAgent/start_agent.bat",
            "BlackFoxAgent/pair_agent.bat",
            "BlackFoxAgent/install_autostart.bat",
            "BlackFoxAgent/remove_autostart.bat",
            "BlackFoxAgent/README.txt",
        ] {
            assert!(names.iter().any(|n| n == need), "{need}: {names:?}");
        }
        let text = |z: &mut zip::ZipArchive<std::fs::File>, n: &str| {
            let mut s = String::new();
            z.by_name(n).unwrap().read_to_string(&mut s).unwrap();
            s
        };
        let cfg: serde_json::Value =
            serde_json::from_str(&text(&mut z, "BlackFoxAgent/profiles/default/agent.json"))
                .unwrap();
        assert_eq!(cfg["rpc_bind"], "192.168.0.84");
        assert_eq!(cfg["shell_enabled"], false);
        assert!(cfg.get("token").is_none());
        let pair = text(&mut z, "BlackFoxAgent/pair_agent.bat");
        assert!(pair.contains("bf-agent.exe --pair --port 45400\r\n"), "{pair}");
        assert!(pair.contains("-Verb RunAs"));
        let auto = text(&mut z, "BlackFoxAgent/install_autostart.bat");
        assert!(auto.contains("bf-agent.exe --autostart on"));
        let mut exe_back = vec![];
        z.by_name("BlackFoxAgent/bf-agent.exe")
            .unwrap()
            .read_to_end(&mut exe_back)
            .unwrap();
        assert_eq!(exe_back, b"MZ fake");
    }

    #[test]
    fn default_port_is_not_repeated_in_bats() {
        let b = bats(AGENT_PORT);
        assert!(b.iter().all(|(_, t)| t.is_ascii()), "батники только ASCII");
        assert!(b.iter().any(|(n, t)| *n == "start_agent.bat" && t.contains("bf-agent.exe\npause")));
        assert!(b.iter().all(|(_, t)| !t.contains("--port")));
    }
}
