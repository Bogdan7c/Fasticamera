//! Уход приложения в фон и настройки: правка, ещё ждущая паузу записи, должна оказаться на диске сразу.

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig};
use settings_contract::{PhotoFormat, SettingChange};

use super::*;
use crate::app_settings::SettingsWiring;
use crate::still_plan_settings::StillPlanSettingsSource;

/// Формат фото из файла настроек (то, что увидит следующий запуск).
fn photo_format_on_disk(file: &std::path::Path) -> String {
    let text = std::fs::read_to_string(file).expect("файл настроек есть");
    let json: serde_json::Value = serde_json::from_str(&text).expect("в файле JSON");
    json["settings"]["photo"]["format"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn pausing_the_app_writes_a_setting_that_still_waits_for_the_write_interval() {
    let directory = std::env::temp_dir().join(format!("fasticamera-router-paused-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("папка создана");
    // Длинная пауза между записями: без снятия паузы вторая правка дошла бы до диска только через 5 с.
    let config = StoreConfig {
        min_write_interval_ms: 5_000,
        ..StoreConfig::default()
    };
    let store = SettingsStore::open(&directory, &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store;
    let file = directory.join(config.file_name.as_str());
    store.apply(SettingChange::PhotoFormat(PhotoFormat::Jpeg));
    store.flush();
    store.apply(SettingChange::PhotoFormat(PhotoFormat::Heif));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(photo_format_on_disk(&file), "jpeg", "правка ждёт паузу записи");

    let rig = FakeCameraRig::new();
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: None,
    };
    let mut harness = build_harness_with_settings(
        ScenarioConfig::default(),
        Box::new(RecordingRoute::new(ReceiptPolicy::Confirm)),
        FakeRenderStatus::live(presenting_status(), ValidationState::Enabled),
        FakeGpuDiagnostics::new(Vec::new(), None),
        RenderLoopConfig::default(),
        rig.services.clone(),
        Some(wiring),
    );
    harness.deliver(ShellEvent::Paused);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while photo_format_on_disk(&file) != "heif" {
        assert!(
            std::time::Instant::now() < deadline,
            "уход в фон не записал правку задолго до конца паузы"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::remove_dir_all(directory).expect("уборка");
}
