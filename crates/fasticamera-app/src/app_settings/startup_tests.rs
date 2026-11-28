//! Запуск настроек на настоящих файлах во временной папке и настоящем движке камеры (подменён только бэкенд):
//! наблюдаем то, что получает движок, и то, что остаётся на диске.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use camera_contract::three_a::{FlickerProtectionSetting, MainsFrequency};
use camera_core::white::WhiteResumeRule;
use settings_contract::{
    FlickerProtection, MeteringOwner, SettingChange, SettingsWarning, WhiteFollowSpeed as SettingsSpeed, WhiteOnReturn,
};

use app_config::LoadOutcome;

use super::startup::{AppSettingsStartup, open_app_settings};
use super::translate;
use crate::app_directory::AppDirectory;
use crate::auto_exposure_link::ExposureControllerKind;
use crate::camera_test_support::{FakeCameraRig, WAIT};
use crate::camera_wiring::CameraLinks;
use crate::runtime_config::RuntimeConfig;

static NEXT_DIRECTORY: AtomicU32 = AtomicU32::new(0);

/// Новая пустая папка приложения (каждый тест — своя).
fn app_directory() -> (AppDirectory, PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "fasticamera-app-settings-{}-{}",
        std::process::id(),
        NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("папка создана");
    let directory = AppDirectory::new(path.to_string_lossy().into_owned()).expect("папка годится");
    (directory, path)
}

/// Конфиг приложения с заданной секцией `camera`.
fn config_with_camera(camera: &str) -> RuntimeConfig {
    RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","camera":{camera}}}"#
    ))
    .expect("конфиг верен")
}

fn default_config() -> RuntimeConfig {
    config_with_camera("{}")
}

/// Конфиг запуска без памяти белой (как приёмка на телефоне: `-e white_memory none`).
fn config_without_white_memory() -> RuntimeConfig {
    config_with_camera(r#"{"white_memory":{"mode":"none"}}"#)
}

/// Файл прежней памяти белой: выбор человека `keep_last` и скорость 550 мс.
fn write_white_json_with_keep_last(path: &Path) {
    std::fs::write(
        path.join("white.json"),
        br#"{"schema_version":1,"resume_rule":"keep_last","follow_transition_ms":550}"#,
    )
    .expect("white.json записан");
}

fn read_settings_json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path.join("settings.json")).expect("settings.json есть")).expect("JSON")
}

/// Настоящий движок на подставном бэкенде, собранный из результатов запуска настроек; камера на переднем плане.
fn start_engine(startup: &AppSettingsStartup) -> FakeCameraRig {
    let links = CameraLinks {
        white_memory: startup.white_memory.clone(),
        ..CameraLinks::default()
    };
    let mut camera = startup.config.camera().clone();
    camera.viewfinder_autostart.enabled = true;
    let rig = FakeCameraRig::with_product_config_and_links(camera, links);
    rig.handle().enter_foreground().expect("команда принята");
    rig
}

/// Запуск + сброс принятого на диск.
fn open_and_flush(directory: &AppDirectory, config: &RuntimeConfig) -> AppSettingsStartup {
    let startup = open_app_settings(directory, config).expect("конфиг хранилища верен");
    startup.store.flush();
    startup
}

#[test]
fn keep_last_from_white_json_reaches_the_settings_file_and_the_engine_and_is_not_imported_twice() {
    let (directory, path) = app_directory();
    write_white_json_with_keep_last(&path);

    let startup = open_and_flush(&directory, &default_config());
    let settings = &startup.snapshot.settings;
    assert_eq!(
        settings.white.on_return,
        WhiteOnReturn::KeepLast,
        "перенос из white.json"
    );
    assert_eq!(
        settings.white.follow_speed,
        SettingsSpeed::Ms600,
        "550 мс → ближайшая ступень"
    );
    assert!(
        startup
            .snapshot
            .warnings
            .contains(&SettingsWarning::LegacyWhiteImported {
                on_return: Some(WhiteOnReturn::KeepLast),
                follow_speed: Some(SettingsSpeed::Ms600),
            })
    );
    let on_disk = read_settings_json(&path);
    assert_eq!(
        on_disk["settings"]["white"]["on_return"], "keep_last",
        "выбор лёг в settings.json"
    );
    assert_eq!(
        on_disk["imported"]["legacy_white"], true,
        "отметка «перенесено» закреплена"
    );

    let rig = start_engine(&startup);
    let white = rig.handle().status().three_a.white;
    assert_eq!(
        white.resume_rule,
        WhiteResumeRule::KeepLast,
        "движок стартует с правилом человека"
    );
    assert_eq!(white.follow.speed.millis(), 600, "и со скоростью человека");
    drop(rig);
    drop(startup);

    // Второй запуск: человек поменял правило в настройках, а в white.json остался прежний keep_last. Повторного
    // переноса нет: решает settings.json.
    let first = open_app_settings(&directory, &default_config()).expect("открыто");
    first
        .store
        .apply(SettingChange::WhiteOnReturn(WhiteOnReturn::TakeFromPhone));
    first.store.flush();
    drop(first);
    let second = open_and_flush(&directory, &default_config());
    assert!(second.snapshot.warnings.is_empty(), "повторно ничего не переносится");
    assert_eq!(second.snapshot.settings.white.on_return, WhiteOnReturn::TakeFromPhone);
    let rig = start_engine(&second);
    assert_eq!(
        rig.handle().status().three_a.white.resume_rule,
        WhiteResumeRule::TakeFromSource,
        "settings.json сильнее остатка в white.json"
    );
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn settings_that_say_take_from_phone_win_over_a_keep_last_left_in_white_json() {
    let (directory, path) = app_directory();
    write_white_json_with_keep_last(&path);
    std::fs::write(
        path.join("settings.json"),
        br#"{"schema_version":1,"settings":{"white":{"on_return":"take_from_phone","follow_speed":"ms100"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("settings.json записан");

    let startup = open_app_settings(&directory, &default_config()).expect("открыто");
    let rig = start_engine(&startup);
    let white = rig.handle().status().three_a.white;
    assert_eq!(white.resume_rule, WhiteResumeRule::TakeFromSource);
    assert_eq!(
        white.follow.speed.millis(),
        100,
        "скорость тоже из настроек, а не эхо из white.json"
    );
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn a_run_without_white_memory_does_not_burn_the_import_and_a_later_normal_run_imports() {
    let (directory, path) = app_directory();
    write_white_json_with_keep_last(&path);

    // Запуск приёмки: память белой выключена, настройки живут в файле.
    let smoke = open_app_settings(&directory, &config_without_white_memory()).expect("открыто");
    assert_eq!(
        smoke.snapshot.settings.white.on_return,
        WhiteOnReturn::TakeFromPhone,
        "переносить нечего"
    );
    smoke
        .store
        .apply(SettingChange::WhiteOnReturn(WhiteOnReturn::TakeFromPhone));
    smoke
        .store
        .apply(SettingChange::Haptics(settings_contract::Haptics::Off));
    smoke.store.flush();
    drop(smoke);
    assert_ne!(
        read_settings_json(&path)["imported"]["legacy_white"],
        true,
        "отметки нет: выбор владельца в white.json не сожжён"
    );

    // Обычный запуск: перенос случается, правка прошлого запуска цела.
    let normal = open_and_flush(&directory, &default_config());
    assert_eq!(normal.snapshot.settings.white.on_return, WhiteOnReturn::KeepLast);
    assert_eq!(
        normal.snapshot.settings.feedback.haptics,
        settings_contract::Haptics::Off
    );
    let rig = start_engine(&normal);
    assert_eq!(
        rig.handle().status().three_a.white.resume_rule,
        WhiteResumeRule::KeepLast
    );
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn an_unreadable_white_json_is_not_a_source_of_the_import_either() {
    let (directory, path) = app_directory();
    std::fs::write(path.join("white.json"), b"{ not json").expect("испорченный файл");
    let startup = open_and_flush(&directory, &default_config());
    // Файл настроек мог и не появиться (писать нечего); если он есть, отметки «перенесено» в нём нет.
    if path.join("settings.json").exists() {
        assert_ne!(
            read_settings_json(&path)["imported"]["legacy_white"],
            true,
            "испорченный файл белой не считается перенесённым"
        );
    }
    assert!(startup.snapshot.warnings.is_empty());
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn a_rule_chosen_in_settings_reaches_white_json_so_a_corrupt_settings_file_does_not_bring_back_the_old_one() {
    let (directory, path) = app_directory();
    write_white_json_with_keep_last(&path);
    let startup = open_and_flush(&directory, &default_config());
    assert_eq!(
        startup.snapshot.settings.white.on_return,
        WhiteOnReturn::KeepLast,
        "перенесено из white.json"
    );
    let rig = start_engine(&startup);
    // Человек в настройках выбрал другое правило: владелец значений принял, приложение шлёт его движку той же
    // командой, что и в продукте.
    startup
        .store
        .apply(SettingChange::WhiteOnReturn(WhiteOnReturn::TakeFromPhone));
    startup.store.flush();
    rig.handle()
        .set_white_resume_rule(WhiteResumeRule::TakeFromSource)
        .expect("команда принята");
    rig.handle()
        .wait_until_status(WAIT, |status| {
            status.three_a.white.resume_rule == WhiteResumeRule::TakeFromSource
        })
        .expect("правило применено");
    drop(rig);
    drop(startup);
    let text = std::fs::read_to_string(path.join("white.json")).expect("файл есть");
    assert!(
        !text.contains("keep_last"),
        "white.json идёт следом за выбором в настройках: {text}"
    );

    // Файл настроек испортился: он уходит в карантин, отметка переноса пропала, white.json читается снова.
    std::fs::write(path.join("settings.json"), b"{ not json").expect("порча файла");
    let reopened = open_and_flush(&directory, &default_config());
    assert_eq!(
        reopened.snapshot.settings.white.on_return,
        WhiteOnReturn::TakeFromPhone,
        "повторный перенос взял новый выбор, а не устаревшее keep_last"
    );
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn the_exposure_controller_comes_from_settings_unless_the_launch_extra_says_otherwise() {
    let (directory, path) = app_directory();
    std::fs::write(
        path.join("settings.json"),
        br#"{"schema_version":1,"settings":{"advanced":{"metering":"phone"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("settings.json записан");

    // Параметра запуска нет, в настройках «телефон» → вендорский AE.
    let from_settings = open_app_settings(&directory, &config_without_white_memory()).expect("открыто");
    assert_eq!(from_settings.snapshot.settings.advanced.metering, MeteringOwner::Phone);
    let rig = start_engine(&from_settings);
    assert_eq!(
        rig.services.exposure_controller().effective,
        ExposureControllerKind::Vendor
    );
    drop(rig);

    // Параметр запуска `own` сильнее настройки.
    let with_extra = config_with_camera(r#"{"white_memory":{"mode":"none"},"exposure_controller":"own"}"#);
    let overridden = open_app_settings(&directory, &with_extra).expect("открыто");
    assert_eq!(
        overridden.snapshot.settings.advanced.metering,
        MeteringOwner::Phone,
        "настройка не тронута"
    );
    let rig = start_engine(&overridden);
    assert_eq!(
        rig.services.exposure_controller().effective,
        ExposureControllerKind::Own
    );
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn the_flicker_choice_reaches_the_first_request_for_both_exposure_controllers() {
    let (directory, path) = app_directory();
    std::fs::write(
        path.join("settings.json"),
        br#"{"schema_version":1,"settings":{"exposure":{"flicker":"mains_60_hz"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("settings.json записан");

    for controller in ["own", "vendor"] {
        let config = config_with_camera(&format!(
            r#"{{"white_memory":{{"mode":"none"}},"exposure_controller":"{controller}"}}"#
        ));
        let startup = open_app_settings(&directory, &config).expect("открыто");
        assert_eq!(
            startup.snapshot.settings.exposure.flicker,
            FlickerProtection::Mains60Hz,
            "{controller}"
        );
        let rig = start_engine(&startup);
        rig.wait_streaming();
        assert_eq!(
            rig.control.flicker_protection(),
            Some(FlickerProtectionSetting::Protect(MainsFrequency::Hz60)),
            "{controller}: первый запрос построен по выбору человека"
        );
    }

    // Без выбора защита выключена у обоих исполнителей (раньше вендорский стартовал с 50 Гц по умолчанию Android).
    std::fs::remove_file(path.join("settings.json")).expect("убран");
    for controller in ["own", "vendor"] {
        let config = config_with_camera(&format!(
            r#"{{"white_memory":{{"mode":"none"}},"exposure_controller":"{controller}"}}"#
        ));
        let startup = open_app_settings(&directory, &config).expect("открыто");
        let rig = start_engine(&startup);
        rig.wait_streaming();
        assert_eq!(
            rig.control.flicker_protection(),
            Some(FlickerProtectionSetting::Off),
            "{controller}"
        );
    }
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn lens_shading_and_the_still_plan_start_from_the_settings() {
    use render_loop::config::LensShadingMode;
    let (directory, path) = app_directory();
    std::fs::write(
        path.join("settings.json"),
        br#"{"schema_version":1,"settings":{"advanced":{"lens_shading":"off"},"photo":{"mirror_front":"like_preview"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("settings.json записан");
    let startup = open_app_settings(&directory, &config_without_white_memory()).expect("открыто");
    assert_eq!(
        startup.config.render().viewfinder.lens_shading.mode,
        LensShadingMode::Disabled,
        "видоискатель стартует без коррекции"
    );
    let plan = translate::still_plan_settings_of(&startup.snapshot.settings);
    assert_eq!(
        plan.lens_shading,
        still_contract::lens_shading::PlannedLensShading::Disabled
    );
    assert_eq!(plan.mirror, still_contract::mirror::StillMirror::FrontLikePreview);
    std::fs::remove_dir_all(path).expect("уборка");
}

#[test]
fn an_in_memory_store_leaves_no_files_on_disk() {
    let (directory, path) = app_directory();
    let in_memory = RuntimeConfig::from_json(
        r#"{"build_type":"debug","log_filter":"info","camera":{"white_memory":{"mode":"none"}},"app_config":{"mode":"in_memory"}}"#,
    )
    .expect("конфиг верен");
    let startup = open_app_settings(&directory, &in_memory).expect("открыто");
    startup
        .store
        .apply(SettingChange::Haptics(settings_contract::Haptics::Off));
    startup.store.flush();
    assert!(
        !path.join("settings.json").exists(),
        "режим «только память» файла не создаёт"
    );
    assert_eq!(startup.load_outcome, LoadOutcome::InMemory);
    std::fs::remove_dir_all(path).expect("уборка");
}
