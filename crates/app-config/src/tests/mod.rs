//! Сквозные тесты хранилища настроек: открытие, запись на диск, повторное открытие, порча, миграции.
//! Каждый тест проверяет наблюдаемый итог: значения в снимке, байты и имена файлов на диске, исходы записи.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use settings_contract::{
    Aid, EncoderQuality, FrontMirror, Haptics, PersistenceState, PhotoFormat, RejectionReason, SaveRefusal,
    SettingChange, SettingsGeneration, SettingsWarning, TimerSeconds, TimerSlotsDraft,
};

mod exposure;
mod legacy_and_shooting;
mod recorder;

use crate::schema::{Migration, MigrationError, SchemaPlan};
use crate::test_support::TempDir;
use crate::{
    ChangeOutcome, ConfigError, FlushOutcome, LegacyWhiteChoices, LegacyWhiteSource, LoadOutcome, OpenedSettings,
    PersistenceOutcome, SaveFailure, SettingsStore, StoreConfig, StoreMode,
};

pub(super) const FILE_NAME: &str = "settings.json";

/// Конфиг тестов: без паузы между записями, чтобы тесты не ждали.
pub(super) fn fast_config() -> StoreConfig {
    StoreConfig {
        min_write_interval_ms: 0,
        ..StoreConfig::default()
    }
}

pub(super) fn open(dir: &Path) -> OpenedSettings {
    SettingsStore::open(
        dir,
        &fast_config(),
        LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
    )
    .expect("конфиг верен")
}

pub(super) fn open_legacy(dir: &Path, legacy: LegacyWhiteChoices) -> OpenedSettings {
    SettingsStore::open(dir, &fast_config(), LegacyWhiteSource::Available(legacy)).expect("конфиг верен")
}

pub(super) fn read_json(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join(FILE_NAME)).expect("файл есть")).expect("в файле JSON")
}

pub(super) fn files_with(dir: &Path, marker: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("каталог читается")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(marker))
        .collect();
    names.sort();
    names
}

pub(super) fn applied(outcome: ChangeOutcome) -> Arc<settings_contract::SettingsSnapshot> {
    match outcome {
        ChangeOutcome::Applied(snapshot) => snapshot,
        other => panic!("ожидали Applied, получили {other:?}"),
    }
}

pub(super) fn quality(value: u8) -> EncoderQuality {
    EncoderQuality::try_from(value).expect("допустимое качество")
}

#[test]
fn store_is_shareable_between_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SettingsStore>();
}

#[test]
fn fresh_open_gives_defaults_and_persists_import_marker() {
    let dir = TempDir::new("fresh");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Fresh);
    let snapshot = opened.store.snapshot();
    assert_eq!(snapshot.settings, settings_contract::AppSettings::default());
    assert_eq!(snapshot.generation, SettingsGeneration::INITIAL);
    assert_eq!(snapshot.persistence, PersistenceState::Saved);
    assert!(snapshot.warnings.is_empty());
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    let file = read_json(dir.path());
    assert_eq!(file["schema_version"], json!(1));
    assert_eq!(
        file["imported"]["legacy_white"],
        json!(true),
        "отметка переноса закреплена на диске"
    );
}

#[test]
fn apply_bumps_generation_by_one_and_value_is_visible_and_persisted() {
    let dir = TempDir::new("apply");
    let opened = open(dir.path());
    let before = opened.store.snapshot();
    let after = applied(opened.store.apply(SettingChange::PhotoFormat(PhotoFormat::Jpeg)));
    assert_eq!(after.generation.value(), before.generation.value() + 1);
    assert_eq!(after.settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(opened.store.snapshot().settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(
        before.settings.photo.format,
        PhotoFormat::Heif,
        "прежний снимок неизменяем"
    );
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    assert_eq!(read_json(dir.path())["settings"]["photo"]["format"], json!("jpeg"));
}

#[test]
fn dng_mode_defaults_to_untouched_on_legacy_json_and_persists_cleaned() {
    let legacy: settings_contract::AppSettings = serde_json::from_str("{}").expect("пустой JSON валиден");
    assert_eq!(legacy.photo.dng_mode, settings_contract::DngModeSetting::Untouched);

    let dir = TempDir::new("dng_mode");
    let opened = open(dir.path());
    let after = applied(
        opened
            .store
            .apply(SettingChange::DngMode(settings_contract::DngModeSetting::Cleaned)),
    );
    assert_eq!(
        after.settings.photo.dng_mode,
        settings_contract::DngModeSetting::Cleaned
    );
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    assert_eq!(read_json(dir.path())["settings"]["photo"]["dng_mode"], json!("cleaned"));
}

#[test]
fn reopen_in_same_directory_sees_applied_values() {
    let dir = TempDir::new("reopen");
    {
        let opened = open(dir.path());
        applied(opened.store.apply(SettingChange::HeifQuality(quality(80))));
        applied(opened.store.apply(SettingChange::Grid(Aid::On)));
        applied(opened.store.apply(SettingChange::MirrorFront(FrontMirror::LikePreview)));
    } // закрытие дописывает последнее
    let reopened = open(dir.path());
    assert_eq!(reopened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let settings = reopened.store.snapshot().settings.clone();
    assert_eq!(settings.photo.heif_quality.value(), 80);
    assert_eq!(settings.aids.grid, Aid::On);
    assert_eq!(settings.photo.mirror_front, FrontMirror::LikePreview);
    assert_eq!(settings.aids.level, Aid::Off, "нетронутое осталось умолчанием");
}

#[test]
fn already_in_state_keeps_generation_and_does_not_write() {
    let dir = TempDir::new("same");
    let opened = open(dir.path());
    opened.store.flush();
    let initial_writes = opened.store.drain_persistence_outcomes();
    assert_eq!(
        initial_writes,
        vec![PersistenceOutcome::Saved],
        "одна запись — отметка переноса"
    );
    assert!(matches!(
        opened.store.apply(SettingChange::Haptics(Haptics::On)),
        ChangeOutcome::AlreadyInState
    ));
    opened.store.flush();
    assert!(
        opened.store.drain_persistence_outcomes().is_empty(),
        "запись не запрашивалась"
    );
    assert_eq!(opened.store.snapshot().generation, SettingsGeneration::INITIAL);
}

#[test]
fn non_increasing_timer_slots_are_rejected_without_side_effects() {
    let dir = TempDir::new("timer");
    let opened = open(dir.path());
    opened.store.flush();
    opened.store.drain_persistence_outcomes();
    let slot = |seconds: u8| TimerSeconds::try_from(seconds).expect("из ряда");
    let outcome = opened.store.apply(SettingChange::TimerSlots(TimerSlotsDraft {
        short: slot(10),
        medium: slot(5),
        long: slot(3),
    }));
    match outcome {
        ChangeOutcome::Rejected(rejected) => assert_eq!(rejected.reason, RejectionReason::TimerSlotsNotIncreasing),
        other => panic!("ожидали Rejected, получили {other:?}"),
    }
    assert_eq!(opened.store.snapshot().generation, SettingsGeneration::INITIAL);
    assert_eq!(
        opened.store.snapshot().settings.timer,
        settings_contract::TimerSlots::default()
    );
    opened.store.flush();
    assert!(opened.store.drain_persistence_outcomes().is_empty());
    let valid = applied(opened.store.apply(SettingChange::TimerSlots(TimerSlotsDraft {
        short: slot(2),
        medium: slot(15),
        long: slot(30),
    })));
    assert_eq!(valid.settings.timer.medium().seconds(), 15);
}

#[test]
fn snapshot_is_cheap_shared_pointer() {
    let dir = TempDir::new("arc");
    let opened = open(dir.path());
    assert!(Arc::ptr_eq(&opened.store.snapshot(), &opened.store.snapshot()));
}

#[test]
fn corrupt_files_are_quarantined_once_and_defaults_are_used() {
    let broken: [(&str, &[u8]); 5] = [
        ("не JSON", b"{ not json"),
        (
            "качество 0",
            br#"{"schema_version":1,"settings":{"photo":{"heif_quality":0}}}"#,
        ),
        ("лишнее поле", br#"{"schema_version":1,"settings":{},"surprise":1}"#),
        ("схема 0", br#"{"schema_version":0,"settings":{}}"#),
        ("нет версии", br#"{"settings":{}}"#),
    ];
    for (label, bytes) in broken {
        let dir = TempDir::new("corrupt");
        fs::write(dir.path().join(FILE_NAME), bytes).expect("запись");
        let opened = open(dir.path());
        let quarantined = files_with(dir.path(), ".corrupt-");
        assert_eq!(quarantined.len(), 1, "{label}: ровно один карантинный файл");
        assert_eq!(
            opened.outcome,
            LoadOutcome::CorruptSetAside {
                quarantined_as: quarantined[0].clone()
            },
            "{label}"
        );
        assert_eq!(
            fs::read(dir.path().join(&quarantined[0])).expect("чтение"),
            bytes,
            "{label}: содержимое цело"
        );
        let snapshot = opened.store.snapshot();
        assert_eq!(snapshot.settings, settings_contract::AppSettings::default(), "{label}");
        assert!(
            snapshot.warnings.contains(&SettingsWarning::CorruptFileSetAside {
                quarantined_as: quarantined[0].clone()
            }),
            "{label}"
        );
        assert_eq!(
            snapshot.persistence,
            PersistenceState::Saved,
            "{label}: после карантина пишем дальше"
        );
        drop(opened);
        let second = open(dir.path());
        assert_eq!(
            second.outcome,
            LoadOutcome::Loaded { migrated_from: None },
            "{label}: второй запуск читает новый файл"
        );
        assert_eq!(
            files_with(dir.path(), ".corrupt-").len(),
            1,
            "{label}: второй копии нет"
        );
    }
}

#[test]
fn newer_schema_file_is_never_touched_and_session_keeps_working_in_memory() {
    let dir = TempDir::new("newer");
    let bytes = br#"{"schema_version":7,"settings":{"photo":{"format":"future_format"}},"extra":true}"#;
    fs::write(dir.path().join(FILE_NAME), bytes).expect("запись");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.outcome,
            LoadOutcome::NewerSchemaKeptUntouched { found: 7, supported: 1 }
        );
        let snapshot = opened.store.snapshot();
        assert_eq!(
            snapshot.persistence,
            PersistenceState::SavesRefused(SaveRefusal::NewerSchema { found: 7, supported: 1 })
        );
        assert!(
            snapshot
                .warnings
                .contains(&SettingsWarning::NewerSchemaKeptUntouched { found: 7, supported: 1 })
        );
        let after = applied(opened.store.apply(SettingChange::Grid(Aid::On)));
        assert_eq!(after.settings.aids.grid, Aid::On, "в памяти сессии изменение работает");
        assert_eq!(opened.store.flush(), FlushOutcome::NoWriter);
    }
    assert_eq!(
        fs::read(dir.path().join(FILE_NAME)).expect("чтение"),
        bytes,
        "файл не изменён ни на байт"
    );
    let again = open(dir.path());
    assert_eq!(
        again.outcome,
        LoadOutcome::NewerSchemaKeptUntouched { found: 7, supported: 1 }
    );
    assert_eq!(fs::read(dir.path().join(FILE_NAME)).expect("чтение"), bytes);
    assert!(files_with(dir.path(), ".corrupt-").is_empty(), "в карантин не уходит");
    assert!(files_with(dir.path(), ".tmp").is_empty());
}

#[test]
fn unreadable_file_refuses_saves_and_stays_in_place() {
    let dir = TempDir::new("unreadable");
    // Каталог на месте файла: чтение даёт ошибку, отличную от «нет файла».
    fs::create_dir(dir.path().join(FILE_NAME)).expect("каталог");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::ReadFailed);
    assert_eq!(
        opened.store.snapshot().persistence,
        PersistenceState::SavesRefused(SaveRefusal::ReadFailed)
    );
    assert!(
        dir.path().join(FILE_NAME).is_dir(),
        "то, что не смогли прочитать, не трогаем"
    );
}

#[cfg(unix)]
#[test]
fn quarantine_failure_refuses_saves_and_leaves_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("quarantine-fail");
    let target = dir.path().join(FILE_NAME);
    fs::write(&target, b"{ broken").expect("запись");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).expect("права");
    let can_still_write = fs::File::create(dir.path().join("probe")).is_ok();
    let opened = open(dir.path());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("права");
    if can_still_write {
        return; // права каталога не действуют (запуск от администратора): случай не воспроизвести
    }
    assert_eq!(opened.outcome, LoadOutcome::QuarantineFailed);
    assert_eq!(
        opened.store.snapshot().persistence,
        PersistenceState::SavesRefused(SaveRefusal::QuarantineFailed)
    );
    assert_eq!(fs::read(&target).expect("чтение"), b"{ broken", "файл не тронут");
}

#[test]
fn stray_temp_file_does_not_hide_valid_settings_and_is_replaced_by_next_save() {
    let dir = TempDir::new("stray-tmp");
    fs::write(
        dir.path().join(FILE_NAME),
        br#"{"schema_version":1,"settings":{"aids":{"level":"on"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("запись");
    // Остаток прерванной записи: мусор рядом с настоящим файлом.
    fs::write(dir.path().join("settings.json.tmp"), b"{ half-writ").expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    assert_eq!(opened.store.snapshot().settings.aids.level, Aid::On);
    assert!(files_with(dir.path(), ".corrupt-").is_empty());
    applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    opened.store.flush();
    assert!(
        !dir.path().join("settings.json.tmp").exists(),
        "временный файл ушёл переименованием"
    );
    assert_eq!(read_json(dir.path())["settings"]["aids"]["grid"], json!("on"));
    assert_eq!(read_json(dir.path())["settings"]["aids"]["level"], json!("on"));
}

/// Тестовый шаг v1 → v2: поле `feedback.haptic` переименовано в `feedback.haptics`.
fn rename_haptic_field(mut document: Value) -> Result<Value, MigrationError> {
    let feedback = document
        .pointer_mut("/settings/feedback")
        .and_then(Value::as_object_mut)
        .ok_or(MigrationError::StepFailed {
            from_version: 1,
            reason: "нет feedback".into(),
        })?;
    if let Some(old) = feedback.remove("haptic") {
        feedback.insert("haptics".into(), old);
    }
    Ok(document)
}

const TEST_MIGRATIONS: &[Migration] = &[Migration {
    from_version: 1,
    step: rename_haptic_field,
}];
const TEST_SCHEMA_V2: SchemaPlan = SchemaPlan {
    current_version: 2,
    migrations: TEST_MIGRATIONS,
};

#[test]
fn migration_chain_keeps_values_and_backs_up_old_file_exactly_once() {
    let dir = TempDir::new("migrate");
    let old_bytes = br#"{"schema_version":1,"settings":{"feedback":{"haptic":"off"},"photo":{"format":"jpeg"}},"imported":{"legacy_white":true}}"#;
    fs::write(dir.path().join(FILE_NAME), old_bytes).expect("запись");
    let opened = SettingsStore::open_with_schema(
        dir.path(),
        &fast_config(),
        LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        TEST_SCHEMA_V2,
    )
    .expect("конфиг верен");
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(1) });
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(settings.feedback.haptics, Haptics::Off, "значение пережило миграцию");
    assert_eq!(settings.photo.format, PhotoFormat::Jpeg);
    assert!(
        files_with(dir.path(), ".pre-v").is_empty(),
        "до первой записи файл старой схемы не трогаем"
    );
    applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    opened.store.flush();
    let backups = files_with(dir.path(), ".pre-v");
    assert_eq!(backups, vec!["settings.json.pre-v1".to_owned()]);
    assert_eq!(
        fs::read(dir.path().join(&backups[0])).expect("чтение"),
        old_bytes,
        "копия — исходные байты"
    );
    assert_eq!(read_json(dir.path())["schema_version"], json!(2));
    assert_eq!(read_json(dir.path())["settings"]["feedback"]["haptics"], json!("off"));
    applied(opened.store.apply(SettingChange::Level(Aid::On)));
    opened.store.flush();
    assert_eq!(
        files_with(dir.path(), ".pre-v").len(),
        1,
        "вторая запись копию не плодит"
    );
}

#[test]
fn file_without_migration_step_is_quarantined() {
    let dir = TempDir::new("no-step");
    fs::write(dir.path().join(FILE_NAME), br#"{"schema_version":1,"settings":{}}"#).expect("запись");
    let schema = SchemaPlan {
        current_version: 3,
        migrations: TEST_MIGRATIONS,
    };
    let opened = SettingsStore::open_with_schema(
        dir.path(),
        &fast_config(),
        LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        schema,
    )
    .expect("конфиг верен");
    assert!(
        matches!(opened.outcome, LoadOutcome::CorruptSetAside { .. }),
        "нет шага 2 → 3: {:?}",
        opened.outcome
    );
}

#[test]
fn in_memory_mode_never_touches_the_disk() {
    let dir = TempDir::new("memory");
    let config = StoreConfig {
        mode: StoreMode::InMemory,
        ..fast_config()
    };
    let opened = SettingsStore::open(
        dir.path(),
        &config,
        LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
    )
    .expect("конфиг верен");
    assert_eq!(opened.outcome, LoadOutcome::InMemory);
    assert_eq!(opened.store.snapshot().persistence, PersistenceState::InMemoryOnly);
    let after = applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    assert_eq!(after.settings.aids.grid, Aid::On);
    assert_eq!(opened.store.flush(), FlushOutcome::NoWriter);
    drop(opened);
    assert_eq!(fs::read_dir(dir.path()).expect("каталог").count(), 0, "ни одного файла");
}

#[test]
fn failed_save_is_reported_and_app_keeps_working_then_recovers() {
    let dir = TempDir::new("save-fail");
    let opened = open(dir.path());
    opened.store.flush();
    opened.store.drain_persistence_outcomes();
    // Каталог на месте временного файла: запись обязана упасть, при этом основной файл цел.
    fs::create_dir(dir.path().join("settings.json.tmp")).expect("каталог");
    let after = applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    assert_eq!(after.settings.aids.grid, Aid::On, "в памяти изменение принято");
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    let outcomes = opened.store.drain_persistence_outcomes();
    assert!(
        matches!(
            outcomes.as_slice(),
            [PersistenceOutcome::Failed(SaveFailure::CreateTemp(_))]
        ),
        "{outcomes:?}"
    );
    let snapshot = opened.store.snapshot();
    assert!(
        snapshot
            .warnings
            .iter()
            .any(|warning| matches!(warning, SettingsWarning::SaveFailed { .. }))
    );
    assert_eq!(
        snapshot.generation, after.generation,
        "предупреждение поколение не двигает"
    );
    assert_eq!(
        read_json(dir.path())["settings"]["aids"]["grid"],
        json!("off"),
        "прежний файл цел"
    );

    fs::remove_dir(dir.path().join("settings.json.tmp")).expect("убрали препятствие");
    applied(opened.store.apply(SettingChange::Level(Aid::On)));
    opened.store.flush();
    assert_eq!(
        opened.store.drain_persistence_outcomes(),
        vec![PersistenceOutcome::Saved]
    );
    assert!(
        !opened
            .store
            .snapshot()
            .warnings
            .iter()
            .any(|warning| matches!(warning, SettingsWarning::SaveFailed { .. }))
    );
    let file = read_json(dir.path());
    assert_eq!(
        file["settings"]["aids"]["grid"],
        json!("on"),
        "последняя запись несёт всё состояние"
    );
    assert_eq!(file["settings"]["aids"]["level"], json!("on"));
}

#[test]
fn burst_of_changes_is_coalesced_and_last_value_wins() {
    let dir = TempDir::new("burst");
    let config = StoreConfig {
        min_write_interval_ms: 150,
        ..StoreConfig::default()
    };
    {
        let opened = SettingsStore::open(
            dir.path(),
            &config,
            LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        )
        .expect("конфиг верен");
        for value in 1..=40_u8 {
            applied(opened.store.apply(SettingChange::HeifQuality(quality(value))));
        }
        assert_eq!(opened.store.flush(), FlushOutcome::Completed);
        let outcomes = opened.store.drain_persistence_outcomes();
        assert!(outcomes.len() < 10, "40 правок склеились, записей: {}", outcomes.len());
        assert!(outcomes.iter().all(|outcome| *outcome == PersistenceOutcome::Saved));
    }
    assert_eq!(
        open(dir.path()).store.snapshot().settings.photo.heif_quality.value(),
        40
    );
}

#[test]
fn dropping_store_flushes_pending_change_without_waiting_for_the_pause() {
    let dir = TempDir::new("drop-flush");
    let config = StoreConfig {
        min_write_interval_ms: 5_000,
        ..StoreConfig::default()
    };
    let started = std::time::Instant::now();
    {
        let opened = SettingsStore::open(
            dir.path(),
            &config,
            LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        )
        .expect("конфиг верен");
        opened.store.flush();
        applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "закрытие не ждёт паузу между записями"
    );
    assert_eq!(read_json(dir.path())["settings"]["aids"]["grid"], json!("on"));
}

#[test]
fn write_pending_now_puts_the_change_on_disk_long_before_the_pause_ends_and_does_not_wait() {
    let dir = TempDir::new("write-now");
    let config = StoreConfig {
        min_write_interval_ms: 5_000,
        ..StoreConfig::default()
    };
    let opened = SettingsStore::open(
        dir.path(),
        &config,
        LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
    )
    .expect("конфиг верен");
    // Первая запись открывает окно паузы; дожидаемся её, чтобы вторая правка попала в паузу.
    applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    applied(opened.store.apply(SettingChange::Grid(Aid::Off)));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        read_json(dir.path())["settings"]["aids"]["grid"],
        json!("on"),
        "пауза держит запись"
    );

    let started = std::time::Instant::now();
    opened.store.write_pending_now();
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "вызов не ждёт диск и паузу"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while read_json(dir.path())["settings"]["aids"]["grid"] != json!("off") {
        assert!(
            std::time::Instant::now() < deadline,
            "запись не появилась задолго до конца паузы"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn write_pending_now_without_pending_change_does_not_skip_the_pause_of_later_changes() {
    let dir = TempDir::new("write-now-idle");
    let config = StoreConfig {
        min_write_interval_ms: 5_000,
        ..StoreConfig::default()
    };
    let opened = SettingsStore::open(
        dir.path(),
        &config,
        LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
    )
    .expect("конфиг верен");
    applied(opened.store.apply(SettingChange::Grid(Aid::On)));
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    opened.store.write_pending_now();
    applied(opened.store.apply(SettingChange::Grid(Aid::Off)));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(
        read_json(dir.path())["settings"]["aids"]["grid"],
        json!("on"),
        "пауза не снята заранее"
    );
}

#[test]
fn invalid_config_is_rejected_with_field_name() {
    let dir = TempDir::new("config");
    let open_with = |config: StoreConfig| {
        SettingsStore::open(
            dir.path(),
            &config,
            LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        )
        .map(|_| ())
    };
    let default = StoreConfig::default;
    assert!(matches!(
        open_with(StoreConfig {
            file_name: "../x.json".into(),
            ..default()
        }),
        Err(ConfigError::InvalidFileName { .. })
    ));
    assert!(matches!(
        open_with(StoreConfig {
            file_name: String::new(),
            ..default()
        }),
        Err(ConfigError::InvalidFileName { .. })
    ));
    assert_eq!(
        open_with(StoreConfig {
            temp_file_suffix: String::new(),
            ..default()
        }),
        Err(ConfigError::EmptyTempSuffix)
    );
    assert!(matches!(
        open_with(StoreConfig {
            min_write_interval_ms: 3_600_000,
            ..default()
        }),
        Err(ConfigError::WriteIntervalTooLong { .. })
    ));
    assert!(matches!(
        open_with(StoreConfig {
            flush_timeout_ms: 0,
            ..default()
        }),
        Err(ConfigError::FlushTimeoutOutOfRange { .. })
    ));
    assert_eq!(
        fs::read_dir(dir.path()).expect("каталог").count(),
        0,
        "при ошибке конфига файлов нет"
    );
}

#[test]
fn denoise_settings_roundtrip_and_legacy_v1_without_denoise_defaults_cleanly() {
    use settings_contract::{DenoiseModeSetting, ImageAlignmentSetting};

    let dir = TempDir::new("denoise-legacy");
    // Старый settings.json схемы v1 без поля `denoise` внутри `settings`.
    let legacy = json!({
        "schema_version": 1,
        "settings": {
            "photo": { "format": "jpeg" }
        },
        "imported": { "legacy_white": true }
    });
    fs::write(dir.path().join(FILE_NAME), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let snap = opened.store.snapshot();
    assert_eq!(snap.settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(snap.settings.denoise.preview_mode, DenoiseModeSetting::ChromaOnly3x3);
    assert_eq!(snap.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral3x3);
    assert_eq!(snap.settings.denoise.image_alignment, ImageAlignmentSetting::On);

    let snap2 = applied(
        opened
            .store
            .apply(SettingChange::DenoisePreviewMode(DenoiseModeSetting::ChromaOnly5x5)),
    );
    assert_eq!(snap2.settings.denoise.preview_mode, DenoiseModeSetting::ChromaOnly5x5);
    let snap2b = applied(
        opened
            .store
            .apply(SettingChange::DenoisePhotoMode(DenoiseModeSetting::Bilateral5x5)),
    );
    assert_eq!(snap2b.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral5x5);
    let snap3 = applied(
        opened
            .store
            .apply(SettingChange::DenoiseImageAlignment(ImageAlignmentSetting::Off)),
    );
    assert_eq!(snap3.settings.denoise.image_alignment, ImageAlignmentSetting::Off);
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);

    let reopened = open(dir.path());
    let snap4 = reopened.store.snapshot();
    assert_eq!(snap4.settings.denoise.preview_mode, DenoiseModeSetting::ChromaOnly5x5);
    assert_eq!(snap4.settings.denoise.photo_mode, DenoiseModeSetting::Bilateral5x5);
    assert_eq!(snap4.settings.denoise.image_alignment, ImageAlignmentSetting::Off);
}
