//! Кому разрешено подключаться: только частные адреса.
//!
//! Безопасность раздачи держится на том, что сеть домашняя (решение владельца). Поэтому сервер
//! закрывает сразу любое соединение с адреса, который не похож на домашнюю сеть.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Правило допуска клиентов.
#[derive(Debug, Clone, Copy)]
pub enum PeerPolicy {
    /// Только частные сети: RFC 1918, loopback, link-local (и IPv6 их аналоги).
    PrivateNetworksOnly,
    /// Своё правило (например, добавить адрес VPN). Чистая функция от адреса клиента.
    Custom(fn(IpAddr) -> bool),
}

impl PeerPolicy {
    /// Разрешено ли подключение с этого адреса.
    pub fn allows(&self, address: IpAddr) -> bool {
        match self {
            Self::PrivateNetworksOnly => is_private_network_address(address),
            Self::Custom(rule) => rule(address),
        }
    }
}

/// Похож ли адрес на домашнюю сеть: частный (RFC 1918 / ULA), петля или link-local.
/// Адрес IPv4 внутри IPv6 (`::ffff:a.b.c.d`) проверяется как IPv4: двойная сеть не должна быть лазейкой.
pub fn is_private_network_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => is_private_v4(mapped),
            None => is_private_v6(v6),
        },
    }
}

fn is_private_v4(address: Ipv4Addr) -> bool {
    address.is_private() || address.is_loopback() || address.is_link_local()
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> IpAddr {
        text.parse().expect("тестовый адрес разбирается")
    }

    #[test]
    fn home_networks_are_accepted() {
        for text in [
            "10.0.0.5",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.77",
            "127.0.0.1",
            "169.254.10.20",
            "::1",
            "fe80::1",
            "fd12:3456::1",
            "fc00::9",
            "::ffff:192.168.0.2",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_private_network_address(parse(text)), "{text} должен быть принят");
        }
    }

    #[test]
    fn foreign_addresses_are_rejected() {
        for text in [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "100.64.0.1",
            "192.169.0.1",
            "0.0.0.0",
            "2001:4860:4860::8888",
            "2a00::1",
            "::ffff:8.8.8.8",
            "fec0::1",
        ] {
            assert!(!is_private_network_address(parse(text)), "{text} должен быть отвергнут");
        }
    }

    #[test]
    fn policy_applies_default_and_custom_rule() {
        let public = parse("8.8.8.8");
        assert!(!PeerPolicy::PrivateNetworksOnly.allows(public));
        assert!(PeerPolicy::PrivateNetworksOnly.allows(parse("192.168.0.9")));
        let allow_everyone = PeerPolicy::Custom(|_| true);
        let allow_nobody = PeerPolicy::Custom(|_| false);
        assert!(allow_everyone.allows(public));
        assert!(!allow_nobody.allows(parse("127.0.0.1")));
    }
}
