//! Настройки материала на прогон: тексты сцены пишутся настоящими писателями приложения, а результат читается так
//! же, как его прочтёт приложение при запуске.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use app_config::settings_snapshot_text;
use camera_contract::white::{HeldWhite, WhiteOrigin, WhiteSourceId};
use camera_core::white::{WhiteFollowState, WhiteMemoryLoad};
use fasticamera::scene_platform::look_snapshot_text;
use fasticamera::scene_recording::SceneWhite;
use look_contract::{GlobalKnob, LookKnob, LookRecipe, LookSettings, ToneBaseModel};
use render_loop::config::RevealExposureCheck;
use settings_contract::{DebugSettings, FlightRecorderSwitch, Preserve, StabilizationMode, VideoColorProfile};

use super::*;
use crate::app::config::{SourceExposure, desktop_config_from_text};

const BASE: &str = r#"{"build_type":"release","log_filter":"info","device":{"make":"PC","model":"desktop"},
    "app_config":{"mode":"file"}}"#;

/// Своя пустая папка приложения; удаляется в конце теста.
struct AppDir(PathBuf);

impl AppDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-source-settings-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("папка теста");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for AppDir {
    fn drop(&mut self) {
        // Остаток во временной папке не мешает: имя уникально.
        let _cleanup = std::fs::remove_dir_all(&self.0);
    }
}

fn pc_config(app_dir: &Path) -> RuntimeConfig {
    desktop_config_from_text(BASE, app_dir, &ConfigOverrides::default())
        .expect("конфиг ПК")
        .runtime
}

fn material(app_settings: Option<String>, look: Option<String>, white: Option<String>) -> SourceSettings {
    SourceSettings {
        app_settings,
        look,
        white,
    }
}

/// Настройки «телефона»: стабилизация и цвет видео не по умолчанию, «чёрный ящик» включён (на ПК по умолчанию выкл).
fn phone_settings() -> AppSettings {
    let mut settings = AppSettings::default();
    settings.video.stabilization.mode = StabilizationMode::Action;
    settings.video.color = VideoColorProfile::LogAcescct;
    settings.debug = DebugSettings {
        flight_recorder: FlightRecorderSwitch::On,
        ..settings.debug
    };
    settings
}

fn read_settings(path: &Path) -> AppSettings {
    let text = std::fs::read_to_string(path).expect("файл настроек");
    let mut settings = unfold_settings_snapshot(&text).expect("разбирается").settings;
    // То, что приложение делает при каждой загрузке файла.
    settings.prepare_video_for_launch();
    settings
}

#[test]
fn material_settings_go_to_their_own_file_and_every_difference_is_named() {
    let app = AppDir::new();
    let pc_file = r#"{"schema_version":0,"settings":{}}"#.replace('0', &CURRENT_SCHEMA_VERSION.to_string());
    std::fs::write(app.path().join("settings.json"), &pc_file).expect("настройки ПК");
    let phone = phone_settings();
    assert_eq!(phone.preserve.video_stabilization, Preserve::Reset, "предпосылка теста");
    let snapshot = settings_snapshot_text(&phone, &[]).expect("снимок");

    let profile = prepare_source_profile(
        &pc_config(app.path()),
        app.path(),
        None,
        Some(&material(Some(snapshot), None, None)),
    )
    .expect("настройки готовы");

    assert_eq!(profile.overrides.settings_file, Some(SOURCE_SETTINGS_FILE));
    let applied = read_settings(&app.path().join(SOURCE_SETTINGS_FILE));
    // Запуск сбрасывает «не сохраняемые» ручки видео, а значения материала всё равно действуют.
    assert_eq!(applied.video.stabilization.mode, StabilizationMode::Action);
    assert_eq!(applied.video.color, VideoColorProfile::LogAcescct);
    // Инструменты прогона остаются настройками ПК.
    assert_eq!(applied.debug, AppSettings::default().debug);
    assert_eq!(
        std::fs::read_to_string(app.path().join("settings.json")).expect("настройки ПК"),
        pc_file,
        "настройки ПК не переписаны"
    );
    let keys: Vec<&str> = profile.notices.iter().map(|notice| notice.key.as_str()).collect();
    assert!(keys.contains(&"settings.video.stabilization.mode"), "{keys:?}");
    assert!(keys.contains(&"settings.video.color"), "{keys:?}");
    assert!(
        keys.iter()
            .all(|key| !key.starts_with("settings.debug") && !key.starts_with("settings.video_defaults")),
        "не действующее из материала не называется: {keys:?}"
    );
    let stabilization = profile
        .notices
        .iter()
        .find(|notice| notice.key.as_str() == "settings.video.stabilization.mode")
        .expect("пометка о стабилизации");
    assert_eq!(stabilization.kind, NoticeKind::Mismatch);
    assert_eq!(
        stabilization.text,
        "video.stabilization.mode: у источника action, на ПК standard (действует источник)"
    );
}

#[test]
fn unreadable_pc_settings_leave_the_debug_group_at_its_default() {
    let app = AppDir::new();
    std::fs::write(app.path().join("settings.json"), "не настройки").expect("испорченный файл ПК");
    let phone = phone_settings();
    assert_ne!(phone.debug, AppSettings::default().debug, "предпосылка теста");
    let snapshot = settings_snapshot_text(&phone, &[]).expect("снимок");

    let profile = prepare_source_profile(
        &pc_config(app.path()),
        app.path(),
        None,
        Some(&material(Some(snapshot), None, None)),
    )
    .expect("настройки готовы");

    let applied = read_settings(&app.path().join(SOURCE_SETTINGS_FILE));
    assert_eq!(applied.debug, AppSettings::default().debug);
    // Остальное по-прежнему берётся у источника.
    assert_eq!(applied.video.color, VideoColorProfile::LogAcescct);
    let keys: Vec<&str> = profile.notices.iter().map(|notice| notice.key.as_str()).collect();
    assert_eq!(keys, ["settings_pc"]);
}

#[test]
fn a_setting_value_is_shown_without_json_quotes_and_with_two_decimals_at_most() {
    for (value, shown) in [
        (json!("jpeg"), "jpeg"),
        (json!(0.333_333), "0.33"),
        (json!(2.5), "2.5"),
        (json!(4.0), "4"),
        (json!(-0.001), "0"),
        (json!(100), "100"),
        (json!(true), "вкл"),
        (json!([1.999, 3]), "2, 3"),
        (Value::Null, "нет"),
    ] {
        assert_eq!(plain_value(&value), shown, "{value}");
    }
}

#[test]
fn material_white_lands_in_its_own_memory_and_a_stale_one_is_dropped() {
    let app = AppDir::new();
    let pc = pc_config(app.path());
    let white = SceneWhite {
        held: HeldWhite {
            setting: WhiteBalanceSetting {
                temperature: ColorTemperature::from_kelvin(3_200.0).expect("кельвины"),
                tint: Tint::from_duv(0.003).expect("оттенок"),
            },
            origin: WhiteOrigin::Source(WhiteSourceId::PHONE),
        },
        follow_state: WhiteFollowState::Following {
            source: WhiteSourceId::PHONE,
        },
        follow_speed: WhiteFollowSpeed::from_millis(700).expect("скорость"),
        resume_rule: WhiteResumeRule::KeepLast,
    };
    let text = white.to_snapshot().expect("белое сцены").json_text;
    let config = WhiteMemoryConfig {
        file_name: SOURCE_WHITE_FILE.to_owned(),
        ..WhiteMemoryConfig::default()
    };

    let profile =
        prepare_source_profile(&pc, app.path(), None, Some(&material(None, None, Some(text)))).expect("белое записано");

    assert_eq!(profile.overrides.white_file, Some(SOURCE_WHITE_FILE));
    assert_eq!(
        profile.overrides.settings_file, None,
        "настроек приложения в материале нет"
    );
    let opened = WhiteMemoryFile::open(app.path(), &config);
    let WhiteMemoryLoad::Remembered(record) = opened.load else {
        panic!("белое не запомнено: {:?}", opened.load);
    };
    assert_eq!(record.setting.temperature.kelvin(), 3_200.0);
    assert_eq!(record.setting.tint.duv(), 0.003);
    assert_eq!(record.origin, RememberedOrigin::Source);
    assert_eq!(opened.resume_rule, Some(WhiteResumeRule::KeepLast));
    assert_eq!(opened.follow.keeping, WhiteKeeping::FollowSource);
    assert_eq!(opened.follow.speed.map(WhiteFollowSpeed::millis), Some(700));
    assert!(!app.path().join("white.json").exists(), "память белой ПК не тронута");

    // Следующий материал без белого не наследует белое прошлого.
    prepare_source_profile(&pc, app.path(), None, Some(&material(None, None, None))).expect("без белого");
    assert!(!app.path().join(SOURCE_WHITE_FILE).exists());
}

#[test]
fn material_look_is_shown_for_the_run_and_a_broken_one_is_named() {
    let app = AppDir::new();
    let pc = pc_config(app.path());
    let recipe = LookRecipe {
        base: ToneBaseModel::Aces,
        settings: LookSettings::NEUTRAL.with_knob(GlobalKnob::ALL[0], LookKnob::new(0.25).expect("ручка")),
    };
    let text = look_snapshot_text(&recipe, &app.path().join("look-presets.json")).expect("вид сцены");

    let profile =
        prepare_source_profile(&pc, app.path(), None, Some(&material(None, Some(text), None))).expect("вид принят");
    assert_eq!(profile.look, LaunchLook::ThisRunOnly(recipe));
    assert!(profile.notices.is_empty(), "{:?}", profile.notices);

    let broken = material(None, Some("{}".to_owned()), None);
    let profile = prepare_source_profile(&pc, app.path(), None, Some(&broken)).expect("не срывает запуск");
    assert_eq!(profile.look, LaunchLook::FromLibrary);
    assert_eq!(profile.notices.len(), 1);
    assert_eq!(profile.notices[0].key.as_str(), "look_source");
}

#[test]
fn a_live_camera_changes_only_the_device_and_unreadable_settings_keep_the_pc_ones() {
    let app = AppDir::new();
    let pc = pc_config(app.path());
    let device = SourceDevice {
        make: "OnePlus".to_owned(),
        model: "CPH2447".to_owned(),
    };

    let profile = prepare_source_profile(&pc, app.path(), Some(device.clone()), None).expect("живая камера");
    assert_eq!(
        profile.overrides,
        ConfigOverrides {
            device: Some(device),
            ..ConfigOverrides::default()
        }
    );
    assert_eq!(
        std::fs::read_dir(app.path()).expect("папка").count(),
        0,
        "файлов не появилось"
    );

    let broken = material(Some("не JSON".to_owned()), None, None);
    let profile = prepare_source_profile(&pc, app.path(), None, Some(&broken)).expect("не срывает запуск");
    assert_eq!(profile.overrides.settings_file, None);
    assert_eq!(profile.notices.len(), 1);
    assert_eq!(profile.notices[0].kind, NoticeKind::Unavailable);
}

#[test]
fn overrides_reach_the_launch_config() {
    let app = AppDir::new();
    let overrides = ConfigOverrides {
        device: Some(SourceDevice {
            make: "OnePlus".to_owned(),
            model: "CPH2447".to_owned(),
        }),
        settings_file: Some(SOURCE_SETTINGS_FILE),
        white_file: Some(SOURCE_WHITE_FILE),
        exposure: SourceExposure::Recorded,
    };

    let config = desktop_config_from_text(BASE, app.path(), &overrides)
        .expect("конфиг")
        .runtime;

    assert_eq!(config.app_config().file_name, SOURCE_SETTINGS_FILE);
    assert_eq!(config.camera().white_memory.file_name, SOURCE_WHITE_FILE);
    let identity = config.device().identity().expect("паспорт задан");
    assert_eq!((identity.make(), identity.model()), ("OnePlus", "CPH2447"));
    // Запись: новый поток не ждёт, пока автоэкспозиция выведет уровень, — вывести его нечем.
    assert_eq!(
        config.render().viewfinder.continuity.reveal_exposure,
        RevealExposureCheck::Ignore
    );
    let live = desktop_config_from_text(BASE, app.path(), &ConfigOverrides::default())
        .expect("конфиг")
        .runtime;
    assert_eq!(
        live.render().viewfinder.continuity.reveal_exposure,
        RevealExposureCheck::MeasuredAndPlausible
    );
}
