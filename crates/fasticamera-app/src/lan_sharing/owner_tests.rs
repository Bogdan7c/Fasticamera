//! Владелец раздачи на настоящем сервере, каталоге и сокетах: включение, выключение, пауза, сеть, занятый порт.
//! Подставлен только источник адреса Wi-Fi.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};

use super::telemetry::SharingPhase;
use super::test_support::{
    SharingRig, loopback_settings, port_accepts_connections, request_to_end, wait_for_status, wait_until,
};
use crate::scene_directory_fixtures::{add_closed_scene, fixture_scene_directory};

#[test]
fn switching_on_serves_a_scene_byte_for_byte_and_switching_off_refuses_connections() {
    let rig = SharingRig::new("owner-on-off");
    add_closed_scene(&rig.root, "20261219T064114Z");
    assert!(rig.handle.is_idle(), "выключено: ни нити, ни порта");

    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();

    let (head, body) = request_to_end(
        address,
        "GET",
        "/v1/scenes/20261219T064114Z/files/main-0000.frames.bin",
        None,
    )
    .expect("запрос выполнен");
    let on_disk = std::fs::read(fixture_scene_directory().join("main-0000.frames.bin")).expect("файл фикстуры");
    assert_eq!(head.status, 200);
    assert_eq!(body, on_disk, "файл сцены дошёл по сети байт в байт");
    assert_eq!(head.content_length(), Some(on_disk.len() as u64));
    let (_, listing) = request_to_end(address, "GET", "/v1/scenes", None).expect("список");
    let listing: serde_json::Value = serde_json::from_slice(&listing).expect("список — JSON");
    assert_eq!(listing["scenes"][0]["id"], "20261219T064114Z");
    assert_eq!(listing["scenes"][0]["state"], "closed");

    rig.handle.request(SceneSharingSwitch::Off);
    wait_until("порт закрыт и нить вышла", || {
        rig.handle.is_idle() && !port_accepts_connections(address)
    });
    assert_eq!(rig.handle.status_snapshot().1, SceneSharingStatus::Off);
}

#[test]
fn a_pin_at_launch_starts_serving_without_any_tap() {
    let settings = loopback_settings();
    let rig = SharingRig::with_settings("owner-pin", settings, Some(Ipv4Addr::LOCALHOST));
    // Стенд собран с «выкл»; закреп запуска — это намерение «вкл» при сборке владельца.
    let pinned = super::SceneSharingHandle::new(
        super::SharingParts {
            shelf: std::sync::Arc::new(rig.catalog.clone()),
            identity: lan_share::ShareIdentity {
                package: "p".to_owned(),
                device: "d".to_owned(),
            },
            settings: loopback_settings(),
            addresses: rig.addresses.clone(),
        },
        SceneSharingSwitch::On,
    );

    let status = wait_for_status(&pinned, "Ready", |status| {
        matches!(status, SceneSharingStatus::Ready { .. })
    });

    let SceneSharingStatus::Ready { address } = status else {
        unreachable!()
    };
    let address: SocketAddr = address.parse().expect("ip:порт");
    let (head, body) = request_to_end(address, "GET", "/v1/info", None).expect("info");
    assert_eq!(head.status, 200);
    let info: serde_json::Value = serde_json::from_slice(&body).expect("info — JSON");
    assert_eq!(info["service"], "fasticamera-lan-share");
    assert_eq!(info["package"], "p");
}

#[test]
fn a_pause_closes_the_port_before_it_returns_and_a_resume_opens_it_again() {
    let rig = SharingRig::new("owner-pause");
    rig.handle.request(SceneSharingSwitch::On);
    let first = rig.wait_ready();

    rig.handle.app_paused();

    assert!(
        !port_accepts_connections(first),
        "к моменту возврата из паузы порт уже закрыт: процесс можно замораживать"
    );
    assert!(rig.handle.is_idle(), "на паузе ни нити, ни порта");
    assert_eq!(rig.handle.intent(), SceneSharingSwitch::On, "намерение паузой не снято");
    assert_eq!(
        rig.handle.status_snapshot().1,
        SceneSharingStatus::Off,
        "порт закрыт — это и есть факт"
    );
    assert_eq!(rig.handle.telemetry().phase, SharingPhase::Off);

    rig.handle.app_resumed();
    let second = rig.wait_ready();
    let (head, _) = request_to_end(second, "GET", "/v1/info", None).expect("info после возврата");
    assert_eq!(head.status, 200, "после возврата раздача работает снова");
}

#[test]
fn no_wifi_reports_no_network_and_serves_once_it_appears_on_its_own() {
    let rig = SharingRig::with_settings("owner-no-wifi", loopback_settings(), None);
    rig.handle.request(SceneSharingSwitch::On);

    wait_for_status(&rig.handle, "NoNetwork", |status| {
        *status == SceneSharingStatus::NoNetwork
    });
    assert_eq!(
        rig.handle.telemetry().phase,
        SharingPhase::Off,
        "порт без сети не держим"
    );

    rig.addresses.set(Some(Ipv4Addr::LOCALHOST));
    let address = rig.wait_ready();
    assert!(
        port_accepts_connections(address),
        "Wi-Fi появился: порт открылся без касаний"
    );

    rig.addresses.set(None);
    wait_for_status(&rig.handle, "NoNetwork после потери сети", |status| {
        *status == SceneSharingStatus::NoNetwork
    });
    wait_until("порт закрыт без сети", || {
        !port_accepts_connections(address)
    });
}

#[test]
fn a_busy_port_is_failed_and_a_free_port_works_after_toggling() {
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("порт занят тестом");
    let busy_port = occupied.local_addr().expect("адрес").port();
    let mut settings = loopback_settings();
    settings.server.port = busy_port;
    let rig = SharingRig::with_settings("owner-busy", settings, Some(Ipv4Addr::LOCALHOST));

    rig.handle.request(SceneSharingSwitch::On);

    wait_for_status(&rig.handle, "Failed", |status| *status == SceneSharingStatus::Failed);
    assert!(
        rig.handle.telemetry().phase == SharingPhase::Off,
        "сервера нет, порт принадлежит тесту"
    );

    drop(occupied);
    rig.handle.request(SceneSharingSwitch::Off);
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    assert_eq!(address.port(), busy_port, "после освобождения порт занят уже нами");
}

#[test]
fn a_fast_on_off_on_ends_with_the_actual_address_of_the_last_start() {
    let rig = SharingRig::new("owner-flicker");
    for _ in 0..5 {
        rig.handle.request(SceneSharingSwitch::On);
        rig.handle.request(SceneSharingSwitch::Off);
    }
    rig.handle.request(SceneSharingSwitch::On);

    let address = rig.wait_ready();

    let (head, _) = request_to_end(address, "GET", "/v1/info", None).expect("info по последнему адресу");
    assert_eq!(head.status, 200, "показанный адрес живой, а не прежнего включения");
    assert_eq!(
        rig.handle.status_snapshot().1,
        SceneSharingStatus::Ready {
            address: address.to_string()
        }
    );
}

#[test]
fn dropping_the_last_handle_closes_the_port() {
    let rig = SharingRig::new("owner-drop");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();

    drop(rig);

    assert!(!port_accepts_connections(address), "владелец закрыт — порт закрыт");
}
