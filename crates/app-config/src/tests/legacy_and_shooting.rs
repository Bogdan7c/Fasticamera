//! Тесты переноса выбора белого из `white.json` и памяти съёмки (решения 347, 348).

use serde_json::json;
use settings_contract::{
    Aid, ExposureBiasEv, Preserve, RememberedAspect, RememberedRaw, RestoredShooting, SettingChange,
    SettingsGeneration, SettingsWarning, ShootingMemory, WhiteFollowSpeed, WhiteOnReturn,
};
use std::fs;

use super::{FILE_NAME, applied, fast_config, open, open_legacy, read_json};
use crate::test_support::TempDir;
use crate::{LegacyWhiteChoices, LegacyWhiteSource, LoadOutcome, RememberOutcome, SettingsStore};

#[test]
fn legacy_white_is_imported_once_on_first_run_and_survives_reopen() {
    let dir = TempDir::new("legacy");
    let legacy = LegacyWhiteChoices {
        on_return: Some(WhiteOnReturn::KeepLast),
        follow_transition_ms: Some(550),
    };
    {
        let opened = open_legacy(dir.path(), legacy);
        assert_eq!(opened.outcome, LoadOutcome::Fresh, "импорт идёт и на первом запуске");
        let snapshot = opened.store.snapshot();
        assert_eq!(snapshot.settings.white.on_return, WhiteOnReturn::KeepLast);
        assert_eq!(
            snapshot.settings.white.follow_speed,
            WhiteFollowSpeed::Ms600,
            "550 мс → ближайшие 600"
        );
        assert_eq!(
            snapshot.generation,
            SettingsGeneration::INITIAL,
            "импорт поколение не двигает"
        );
        assert!(snapshot.warnings.contains(&SettingsWarning::LegacyWhiteImported {
            on_return: Some(WhiteOnReturn::KeepLast),
            follow_speed: Some(WhiteFollowSpeed::Ms600),
        }));
    }
    let other = LegacyWhiteChoices {
        on_return: Some(WhiteOnReturn::TakeFromPhone),
        follow_transition_ms: Some(100),
    };
    let reopened = open_legacy(dir.path(), other);
    let snapshot = reopened.store.snapshot();
    assert_eq!(
        snapshot.settings.white.on_return,
        WhiteOnReturn::KeepLast,
        "повторно не переносится"
    );
    assert_eq!(snapshot.settings.white.follow_speed, WhiteFollowSpeed::Ms600);
    assert!(snapshot.warnings.is_empty());
}

#[test]
fn legacy_import_with_no_choices_keeps_defaults_but_still_sets_marker() {
    let dir = TempDir::new("legacy-none");
    {
        let opened = open_legacy(dir.path(), LegacyWhiteChoices::default());
        assert!(opened.store.snapshot().warnings.is_empty(), "переносить было нечего");
    }
    assert_eq!(read_json(dir.path())["imported"]["legacy_white"], json!(true));
    let later = LegacyWhiteChoices {
        on_return: Some(WhiteOnReturn::KeepLast),
        follow_transition_ms: None,
    };
    let reopened = open_legacy(dir.path(), later);
    assert_eq!(
        reopened.store.snapshot().settings.white.on_return,
        WhiteOnReturn::TakeFromPhone
    );
}

#[test]
fn legacy_import_applies_to_existing_file_without_marker_and_keeps_its_other_values() {
    let dir = TempDir::new("legacy-existing");
    fs::write(
        dir.path().join(FILE_NAME),
        br#"{"schema_version":1,"settings":{"aids":{"grid":"on"}}}"#,
    )
    .expect("запись");
    let legacy = LegacyWhiteChoices {
        on_return: Some(WhiteOnReturn::KeepLast),
        follow_transition_ms: None,
    };
    let opened = open_legacy(dir.path(), legacy);
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(settings.white.on_return, WhiteOnReturn::KeepLast);
    assert_eq!(settings.aids.grid, Aid::On);
    assert_eq!(
        settings.white.follow_speed,
        WhiteFollowSpeed::Ms300,
        "незаданное осталось умолчанием"
    );
}

#[test]
fn shooting_memory_with_reset_flags_stores_nothing() {
    let dir = TempDir::new("shoot-reset");
    let opened = open(dir.path());
    let memory = ShootingMemory {
        aspect: RememberedAspect::Square,
        raw: RememberedRaw::On,
        exposure_bias: ExposureBiasEv::try_from(-1.0).expect("в диапазоне"),
    };
    assert_eq!(opened.store.remember_shooting(memory), RememberOutcome::NotPreserved);
    assert_eq!(opened.store.restored_shooting(), RestoredShooting::default());
    assert_eq!(opened.store.snapshot().generation, SettingsGeneration::INITIAL);
}

#[test]
fn shooting_memory_with_keep_flags_survives_restart_only_for_kept_fields() {
    let dir = TempDir::new("shoot-keep");
    let memory = ShootingMemory {
        aspect: RememberedAspect::SixteenByNine,
        raw: RememberedRaw::On,
        exposure_bias: ExposureBiasEv::try_from(-0.67).expect("в диапазоне"),
    };
    {
        let opened = open(dir.path());
        applied(opened.store.apply(SettingChange::PreserveRaw(Preserve::Keep)));
        applied(opened.store.apply(SettingChange::PreserveExposure(Preserve::Keep)));
        let generation = opened.store.snapshot().generation;
        assert_eq!(opened.store.remember_shooting(memory), RememberOutcome::Stored);
        assert_eq!(opened.store.remember_shooting(memory), RememberOutcome::Unchanged);
        assert_eq!(
            opened.store.snapshot().generation,
            generation,
            "память съёмки поколение не двигает"
        );
    }
    let reopened = open(dir.path());
    let restored = reopened.store.restored_shooting();
    assert_eq!(restored.aspect, None, "aspect не просили помнить");
    assert_eq!(restored.raw, Some(RememberedRaw::On));
    assert_eq!(restored.exposure_bias.map(ExposureBiasEv::value), Some(-0.67));
}

#[test]
fn turning_preserve_off_forgets_the_stored_value_for_good() {
    let dir = TempDir::new("shoot-forget");
    let memory = ShootingMemory {
        raw: RememberedRaw::On,
        ..ShootingMemory::default()
    };
    {
        let opened = open(dir.path());
        applied(opened.store.apply(SettingChange::PreserveRaw(Preserve::Keep)));
        assert_eq!(opened.store.remember_shooting(memory), RememberOutcome::Stored);
        applied(opened.store.apply(SettingChange::PreserveRaw(Preserve::Reset)));
        assert_eq!(opened.store.restored_shooting().raw, None);
        applied(opened.store.apply(SettingChange::PreserveRaw(Preserve::Keep)));
        assert_eq!(
            opened.store.restored_shooting().raw,
            None,
            "включили снова — старое не воскресает"
        );
    }
    assert_eq!(open(dir.path()).store.restored_shooting().raw, None);
}

#[test]
fn unavailable_legacy_source_leaves_no_marker_and_a_later_run_still_imports() {
    let dir = TempDir::new("legacy-unavailable");
    {
        // Запуск без памяти белой (smoke): файл настроек создаётся/используется, но переноса нет.
        let opened = SettingsStore::open(dir.path(), &fast_config(), LegacyWhiteSource::UnavailableThisRun)
            .expect("конфиг верен");
        let snapshot = opened.store.snapshot();
        assert_eq!(snapshot.settings.white.on_return, WhiteOnReturn::TakeFromPhone);
        assert!(snapshot.warnings.is_empty());
        // Любая правка заставляет записать файл: отметки в нём всё равно быть не должно.
        applied(
            opened
                .store
                .apply(SettingChange::Haptics(settings_contract::Haptics::Off)),
        );
        opened.store.flush();
    }
    assert_ne!(
        read_json(dir.path())["imported"]["legacy_white"],
        json!(true),
        "отметка «перенесено» не ставится без памяти белой"
    );
    let legacy = LegacyWhiteChoices {
        on_return: Some(WhiteOnReturn::KeepLast),
        follow_transition_ms: Some(600),
    };
    let later = open_legacy(dir.path(), legacy);
    let snapshot = later.store.snapshot();
    assert_eq!(
        snapshot.settings.white.on_return,
        WhiteOnReturn::KeepLast,
        "следующий запуск переносит"
    );
    assert_eq!(
        snapshot.settings.feedback.haptics,
        settings_contract::Haptics::Off,
        "правка прошлого запуска не потеряна"
    );
}
