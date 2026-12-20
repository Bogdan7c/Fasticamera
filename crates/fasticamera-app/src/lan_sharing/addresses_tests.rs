//! Выбор адреса: частный, поднятый, сначала `wlan*`, без `rmnet*`, `tun*` и петли; и чтение настоящей системы.

use super::*;

fn interface(name: &str, address: [u8; 4], is_running: bool) -> InterfaceAddress {
    InterfaceAddress {
        name: name.to_owned(),
        address: Ipv4Addr::from(address),
        is_running,
    }
}

#[test]
fn wifi_wins_over_other_private_interfaces_whatever_the_list_order() {
    let list = [
        interface("eth0", [192, 168, 1, 5], true),
        interface("wlan0", [192, 168, 88, 10], true),
        interface("rndis0", [10, 0, 0, 2], true),
    ];
    assert_eq!(choose_address(&list), Some(Ipv4Addr::new(192, 168, 88, 10)));
    let mut reversed = list.to_vec();
    reversed.reverse();
    assert_eq!(choose_address(&reversed), Some(Ipv4Addr::new(192, 168, 88, 10)));
}

#[test]
fn mobile_tunnel_loopback_public_and_down_interfaces_are_never_offered() {
    let list = [
        interface("lo", [127, 0, 0, 1], true),
        interface("rmnet_data1", [10, 20, 30, 40], true),
        interface("tun0", [10, 8, 0, 2], true),
        interface("wlan0", [8, 8, 4, 4], true),
        interface("wlan1", [192, 168, 1, 7], false),
        interface("wlan2", [169, 254, 3, 3], true),
    ];
    assert_eq!(choose_address(&list), None);
}

#[test]
fn the_name_lo_is_excluded_exactly_and_not_by_prefix() {
    let list = [interface("lowpan0", [10, 1, 1, 1], true)];
    assert_eq!(choose_address(&list), Some(Ipv4Addr::new(10, 1, 1, 1)));
}

#[test]
fn private_ranges_are_accepted() {
    for address in [[10, 1, 2, 3], [172, 16, 0, 9], [172, 31, 255, 1], [192, 168, 0, 1]] {
        assert_eq!(
            choose_address(&[interface("wlan0", address, true)]),
            Some(Ipv4Addr::from(address)),
            "{address:?}"
        );
    }
    assert_eq!(choose_address(&[interface("wlan0", [172, 32, 0, 1], true)]), None);
}

#[test]
fn ties_are_broken_by_name_then_address() {
    let list = [
        interface("wlan1", [192, 168, 2, 2], true),
        interface("wlan0", [192, 168, 1, 9], true),
        interface("wlan0", [192, 168, 1, 3], true),
    ];
    assert_eq!(choose_address(&list), Some(Ipv4Addr::new(192, 168, 1, 3)));
}

#[test]
fn the_real_system_lists_the_loopback_interface_that_is_never_offered() {
    let interfaces = read_interfaces().expect("список интерфейсов читается");
    let loopback = interfaces
        .iter()
        .find(|interface| interface.address == Ipv4Addr::LOCALHOST)
        .expect("петля 127.0.0.1 есть в любой системе");
    assert!(loopback.is_running, "петля поднята");
    assert!(
        choose_address(&interfaces).is_none_or(|chosen| chosen != Ipv4Addr::LOCALHOST),
        "петля никогда не предлагается"
    );
}
