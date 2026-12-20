//! Адрес телефона в домашней сети: какой IPv4 показать на экране и по какому компьютер подключится.
//!
//! Берётся из `getifaddrs` (список интерфейсов системы): частный IPv4 (RFC 1918), сначала `wlan*`. Мобильные
//! интерфейсы (`rmnet*`), туннели (`tun*`) и петля не предлагаются: компьютер в домашней сети до них не дотянется.
//! Выбор — чистая функция над списком ([`choose_address`]), чтение системы — отдельный тонкий слой
//! ([`SystemNetworkAddresses`]); так выбор проверяется на любых списках, а чтение — на настоящей системе.

use std::ffi::CStr;
use std::io;
use std::net::Ipv4Addr;

/// Откуда владелец раздачи узнаёт адрес. Порт нужен, чтобы тесты подставляли «Wi-Fi нет» и «Wi-Fi появился».
pub trait NetworkAddresses: Send + Sync {
    /// Адрес, по которому компьютер может подключиться, или `None` — подходящей сети нет.
    fn current(&self) -> Option<Ipv4Addr>;
}

/// Один IPv4-адрес интерфейса системы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceAddress {
    /// Имя интерфейса (`wlan0`, `rmnet_data1`, `lo`).
    pub name: String,
    /// Адрес интерфейса.
    pub address: Ipv4Addr,
    /// Интерфейс поднят и работает (`IFF_UP` и `IFF_RUNNING`).
    pub is_running: bool,
}

/// Имена интерфейсов, которые не предлагаются: петля, мобильная сеть оператора, туннели.
const EXCLUDED_PREFIXES: [&str; 3] = ["lo", "rmnet", "tun"];
/// Имена интерфейсов Wi-Fi: предлагаются первыми.
const WIFI_PREFIX: &str = "wlan";

fn is_excluded(name: &str) -> bool {
    EXCLUDED_PREFIXES.iter().any(|prefix| {
        // `lo` — ровно петля (`lo`), а не любое имя, которое с этого начинается.
        if *prefix == "lo" {
            name == "lo"
        } else {
            name.starts_with(prefix)
        }
    })
}

/// Лучший адрес из списка интерфейсов: поднятый, частный, не из исключённых; `wlan*` раньше прочих, внутри группы —
/// по имени и адресу (одинаковый список всегда даёт один и тот же ответ).
pub fn choose_address(interfaces: &[InterfaceAddress]) -> Option<Ipv4Addr> {
    interfaces
        .iter()
        .filter(|interface| interface.is_running)
        .filter(|interface| !is_excluded(&interface.name))
        .filter(|interface| interface.address.is_private())
        .min_by_key(|interface| {
            let rank = u8::from(!interface.name.starts_with(WIFI_PREFIX));
            (rank, interface.name.clone(), interface.address)
        })
        .map(|interface| interface.address)
}

/// Чтение адресов настоящей системы.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemNetworkAddresses;

impl NetworkAddresses for SystemNetworkAddresses {
    fn current(&self) -> Option<Ipv4Addr> {
        match read_interfaces() {
            Ok(interfaces) => choose_address(&interfaces),
            Err(error) => {
                tracing::warn!(target: "fasticamera::lan_sharing", %error, "список сетевых интерфейсов не прочитан");
                None
            }
        }
    }
}

/// Все IPv4-адреса всех интерфейсов системы.
pub fn read_interfaces() -> io::Result<Vec<InterfaceAddress>> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` записывает в `head` указатель на список, которым владеем до `freeifaddrs` ниже.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut interfaces = Vec::new();
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` — непустой элемент списка, живого до `freeifaddrs`.
        let entry = unsafe { &*cursor };
        if let Some(interface) = interface_of(entry) {
            interfaces.push(interface);
        }
        cursor = entry.ifa_next;
    }
    // SAFETY: `head` получен из `getifaddrs` и освобождается ровно один раз; ссылок на элементы списка не осталось.
    unsafe { libc::freeifaddrs(head) };
    Ok(interfaces)
}

/// IPv4-адрес одной записи списка; запись без адреса или не IPv4 пропускается.
fn interface_of(entry: &libc::ifaddrs) -> Option<InterfaceAddress> {
    if entry.ifa_addr.is_null() || entry.ifa_name.is_null() {
        return None;
    }
    // SAFETY: `ifa_addr` непустой и указывает на `sockaddr`, чьё семейство читаем первым.
    let family = i32::from(unsafe { (*entry.ifa_addr).sa_family });
    if family != libc::AF_INET {
        return None;
    }
    // SAFETY: семейство `AF_INET` гарантирует, что за `sockaddr` лежит `sockaddr_in`.
    let socket_address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
    let address = Ipv4Addr::from(u32::from_be(socket_address.sin_addr.s_addr));
    // SAFETY: `ifa_name` непустой и оканчивается нулём (контракт `getifaddrs`).
    let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_string_lossy().into_owned();
    let required = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
    Some(InterfaceAddress {
        name,
        address,
        is_running: entry.ifa_flags & required == required,
    })
}

#[cfg(test)]
#[path = "addresses_tests.rs"]
mod tests;
