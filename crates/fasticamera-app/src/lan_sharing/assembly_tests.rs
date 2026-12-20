//! Сборка владельца из конфига запуска: закреп включает раздачу без касаний, паспорт и пакет попадают в `/v1/info`.

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};

use super::*;
use crate::lan_sharing::test_support::{request_to_end, wait_for_status};
use crate::scene_directory_fixtures::ScratchRoot;

fn section(json: &str) -> LanShareSection {
    serde_json::from_str(json).expect("секция разбирается")
}

fn phone() -> DeviceConfig {
    DeviceConfig {
        make: Some(" OnePlus ".to_owned()),
        model: Some("CPH2449".to_owned()),
    }
}

#[test]
fn the_start_pin_decides_the_initial_intent_and_off_is_the_default() {
    let root = ScratchRoot::new("assembly-pin");
    let catalog = SceneCatalog::new(root.path().to_path_buf());
    for (json, expected) in [
        (r#"{"port":0,"gate_poll_ms":20}"#, SceneSharingSwitch::Off),
        (r#"{"start":"off"}"#, SceneSharingSwitch::Off),
    ] {
        let handle = assemble_scene_sharing(
            &section(json),
            &phone(),
            &catalog,
            frame_journal::JournalSink::disabled(),
        )
        .expect("собран");
        assert_eq!(handle.intent(), expected, "{json}");
        assert!(handle.is_idle(), "без закрепа ни нити, ни порта");
    }
}

#[test]
fn a_pinned_start_serves_info_with_the_package_and_the_phone_name_from_the_config() {
    let root = ScratchRoot::new("assembly-serve");
    let catalog = SceneCatalog::new(root.path().to_path_buf());
    // Порт 0 — выбирает система; сервер на всех интерфейсах, а адрес берётся из системы: на машине без частной сети
    // факт будет NoNetwork, и тест об этом скажет, а не зависнет.
    let handle = assemble_scene_sharing(
        &section(r#"{"start":"on","package":"dev.fasticamera.debug","port":0,"network_check_ms":50}"#),
        &phone(),
        &catalog,
        frame_journal::JournalSink::disabled(),
    )
    .expect("собран");
    assert_eq!(
        handle.intent(),
        SceneSharingSwitch::On,
        "закреп включил раздачу без касания"
    );

    let status = wait_for_status(&handle, "Ready или NoNetwork", |status| {
        matches!(status, SceneSharingStatus::Ready { .. } | SceneSharingStatus::NoNetwork)
    });

    let SceneSharingStatus::Ready { address } = status else {
        // Нет частной сети (машина без Wi-Fi и локальной сети): остальное проверяют тесты владельца на петле.
        return;
    };
    let port = address.rsplit(':').next().expect("порт").parse::<u16>().expect("число");
    let (head, body) = request_to_end(
        std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        "GET",
        "/v1/info",
        None,
    )
    .expect("info");
    assert_eq!(head.status, 200);
    let info: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
    assert_eq!(info["package"], "dev.fasticamera.debug");
    assert_eq!(info["device"], "OnePlus CPH2449");
}

#[test]
fn identity_falls_back_to_named_defaults_when_the_config_says_nothing() {
    let identity = identity_of(&LanShareSection::default(), &DeviceConfig::default());
    assert_eq!(identity.package, "dev.fasticamera");
    assert_eq!(identity.device, "unknown device");
}
