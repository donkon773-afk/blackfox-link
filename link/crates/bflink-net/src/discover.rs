//! Поиск машины по её коду в своей подсети: UDP-широковещание bf-core (как поиск ПК в OnePC).
//! Отвечает только узел с этим кодом, и только ему известным ключом: чужой узел не
//! выдаст себя за машину. Ничего на машине не меняет и сопряжения не требует.

use std::net::Ipv4Addr;

use bf_core::wire::{decode, Addr, Identity};

use crate::identity::Secret;

/// Адрес машины с кодом `key` на порту `port`. Ищет во всех частных сетях этого ПК сразу.
pub fn locate(me: &Secret, key: &str, port: u16) -> Result<Ipv4Addr, String> {
    let key = decode(key).map_err(|e| bflink_i18n::trs(format!("Неверный код машины: {e}")))?;
    let nets: Vec<(Ipv4Addr, u8)> = bf_agent::metrics::interfaces()
        .into_iter()
        .filter(|&(ip, prefix)| ip.is_loopback() || prefix <= 30)
        .collect();
    let found = std::thread::scope(|s| {
        let jobs: Vec<_> = nets
            .iter()
            .map(|&(ip, prefix)| {
                let me = me.clone();
                s.spawn(move || {
                    let id = Identity::with_secret(Addr::new(ip, 0), prefix, me).ok()?;
                    id.discover(key, port).ok()
                })
            })
            .collect();
        jobs.into_iter()
            .filter_map(|j| j.join().ok().flatten())
            .next()
    });
    found.map(|a| *a.ip()).ok_or_else(|| {
        bflink_i18n::tr("Машина с этим кодом не ответила. Запущен ли на ней bf-agent, в той ли она сети, \
         открыт ли порт (UDP) в брандмауэре? Можно ввести адрес вручную.")
            .to_string()
    })
}
