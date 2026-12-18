//! Частота замера автоматики (FR39) в хранилище: применяется, переживает перезапуск, старый файл читается как 4,
//! недопустимое значение — ошибка формы файла, закрепление запуска сильнее настройки и не попадает на диск.

use serde_json::json;
use settings_contract::{MeteringOwner, MeteringPeriod, SettingChange};
use std::fs;

use super::{FILE_NAME, applied, fast_config, open, read_json};
use crate::test_support::TempDir;
use crate::{
    CURRENT_SCHEMA_VERSION, ChangeOutcome, LaunchPins, LegacyWhiteChoices, LegacyWhiteSource, LoadOutcome,
    SettingsStore, StoreConfig, StoreMode,
};

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("значение в диапазоне 1…15")
}

#[test]
fn the_period_is_applied_persisted_and_seen_after_reopen_without_touching_the_neighbours() {
    let dir = TempDir::new("metering-period");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.advanced.metering_period,
            MeteringPeriod::DEFAULT,
            "умолчание — каждый 4-й кадр"
        );
        let before = opened.store.snapshot().settings.advanced;
        let after = applied(opened.store.apply(SettingChange::MeteringPeriod(period(1))));
        assert_eq!(after.settings.advanced.metering_period, period(1));
        assert_eq!(
            after.settings.advanced.metering, before.metering,
            "владелец замера не тронут"
        );
        assert_eq!(after.settings.advanced.jpeg_quality, before.jpeg_quality);
        assert!(
            matches!(
                opened.store.apply(SettingChange::MeteringPeriod(period(1))),
                ChangeOutcome::AlreadyInState
            ),
            "то же значение — «уже так», поколение не растёт"
        );
    } // закрытие дописывает последнее
    assert_eq!(
        read_json(dir.path())["settings"]["advanced"]["metering_period"],
        json!(1)
    );
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.advanced.metering_period,
        period(1),
        "частота пережила перезапуск"
    );
}

#[test]
fn file_written_before_the_setting_reads_as_every_fourth_frame_and_keeps_other_values() {
    let dir = TempDir::new("metering-period-old-file");
    let old_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"advanced":{{"metering":"phone"}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), old_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let advanced = opened.store.snapshot().settings.advanced;
    assert_eq!(advanced.metering_period.every_n_frames(), 4);
    assert_eq!(
        advanced.metering,
        MeteringOwner::Phone,
        "остальное из файла не потеряно"
    );
}

#[test]
fn file_with_a_period_out_of_range_is_set_aside_whole_like_any_invalid_value() {
    for bad in [0, 16] {
        let dir = TempDir::new("metering-period-out-of-range");
        let bad_file = format!(
            r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"advanced":{{"metering_period":{bad}}}}},"imported":{{"legacy_white":true}}}}"#
        );
        fs::write(dir.path().join(FILE_NAME), bad_file).expect("запись");
        let opened = open(dir.path());
        assert!(
            matches!(opened.outcome, LoadOutcome::CorruptSetAside { .. }),
            "{bad}: {:?}",
            opened.outcome
        );
        assert_eq!(
            opened.store.snapshot().settings.advanced.metering_period,
            MeteringPeriod::DEFAULT,
            "умолчание"
        );
    }
}

#[test]
fn a_launch_pin_beats_the_stored_choice_but_never_reaches_the_snapshot_or_the_file() {
    let dir = TempDir::new("metering-period-pin");
    let pinned = StoreConfig {
        launch_pins: LaunchPins {
            metering_period: Some(period(1)),
            ..LaunchPins::default()
        },
        ..fast_config()
    };
    {
        let opened = SettingsStore::open(
            dir.path(),
            &pinned,
            LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        )
        .expect("конфиг верен");
        let store = opened.store;
        let chosen = store.snapshot().settings.advanced.metering_period;
        assert_eq!(
            chosen,
            MeteringPeriod::DEFAULT,
            "снимок хранит выбор человека, а не закрепление"
        );
        assert_eq!(
            store.launch_pins().metering_period_over(chosen),
            period(1),
            "действует закреплённое запуском"
        );
        // Человек меняет настройку: файл получает ЕГО значение, закрепление остаётся сильнее на этот запуск.
        applied(store.apply(SettingChange::MeteringPeriod(period(9))));
        let chosen = store.snapshot().settings.advanced.metering_period;
        assert_eq!(chosen, period(9));
        assert_eq!(store.launch_pins().metering_period_over(chosen), period(1));
    }
    assert_eq!(
        read_json(dir.path())["settings"]["advanced"]["metering_period"],
        json!(9),
        "на диск ушёл выбор человека, закрепление запуска не записано"
    );
    let unpinned = open(dir.path());
    let chosen = unpinned.store.snapshot().settings.advanced.metering_period;
    assert_eq!(
        unpinned.store.launch_pins().metering_period_over(chosen),
        period(9),
        "следующий запуск без закрепления живёт по настройке"
    );
}

#[test]
fn launch_pins_in_memory_mode_do_not_create_files_and_read_from_config_json() {
    let dir = TempDir::new("metering-period-pin-memory");
    let config: StoreConfig =
        serde_json::from_str(r#"{"mode":"in_memory","launch_pins":{"metering_period":15}}"#).expect("конфиг читается");
    assert_eq!(config.mode, StoreMode::InMemory);
    assert_eq!(config.launch_pins.metering_period, Some(period(15)));
    let opened = SettingsStore::open(dir.path(), &config, LegacyWhiteSource::UnavailableThisRun).expect("конфиг верен");
    let chosen = opened.store.snapshot().settings.advanced.metering_period;
    assert_eq!(opened.store.launch_pins().metering_period_over(chosen), period(15));
    assert_eq!(
        fs::read_dir(dir.path()).expect("каталог").count(),
        0,
        "режим памяти файлов не создаёт"
    );

    for bad in [0, 16] {
        let json = format!(r#"{{"launch_pins":{{"metering_period":{bad}}}}}"#);
        let error = serde_json::from_str::<StoreConfig>(&json).expect_err("недопустимое закрепление");
        assert!(error.to_string().contains("период замера"), "{error}");
    }
    assert_eq!(
        serde_json::from_str::<StoreConfig>("{}")
            .expect("пустой конфиг")
            .launch_pins,
        LaunchPins::default(),
        "без закрепления решает настройка"
    );
}
