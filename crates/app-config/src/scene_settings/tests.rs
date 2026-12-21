//! Сквозные тесты снимка настроек сцены: запись → развёртывание, терпимость к изменившемуся набору
//! настроек, миграции «голых» документов, разница и её применение. Каждый тест проверяет итог
//! (настройки, список расхождений, текст ошибки), а не факт вызова.

use std::fs;

use serde_json::{Value, json};
use settings_contract::{
    Aid, AppSettings, LensShadingSetting, PhotoFormat, ShadingStrength, TimerSeconds, TimerSlots, TimerSlotsDraft,
    VideoCodec, VideoFps,
};

use super::{
    EnvelopeError, SETTINGS_SNAPSHOT_FORMAT, SettingsDrift, SettingsLeafChange, SettingsUnfoldError, SnapshotOrigin,
    apply_settings_changes, diff_settings, settings_snapshot_text, unfold_settings_snapshot,
};
use crate::CURRENT_SCHEMA_VERSION;
use crate::test_support::TempDir;
use crate::tests::{FILE_NAME, open};

/// Настройки, где изменено по одному полю в нескольких группах, включая связанные слоты таймера
/// и перечисление с данными (`LensShadingSetting::Off`).
fn customised_settings() -> AppSettings {
    let mut settings = AppSettings::default();
    settings.photo.format = PhotoFormat::Jpeg;
    settings.aids.grid = Aid::On;
    settings.video.fps = VideoFps::Fps24;
    settings.video.codec = VideoCodec::H264;
    settings.advanced.lens_shading = LensShadingSetting::Off;
    settings.timer = slots(2, 3, 5);
    settings
}

fn slots(short: u8, medium: u8, long: u8) -> TimerSlots {
    let seconds = |value: u8| TimerSeconds::try_from(value).expect("допустимые секунды таймера");
    TimerSlots::try_from(TimerSlotsDraft {
        short: seconds(short),
        medium: seconds(medium),
        long: seconds(long),
    })
    .expect("слоты возрастают")
}

/// Текст снимка → JSON, чтобы испортить его и скормить читателю обратно.
fn snapshot_json(settings: &AppSettings, pinned: &[&str]) -> Value {
    let pinned: Vec<String> = pinned.iter().map(|name| (*name).to_owned()).collect();
    let text = settings_snapshot_text(settings, &pinned).expect("снимок пишется");
    serde_json::from_str(&text).expect("снимок — JSON")
}

fn unfold(value: &Value) -> super::SettingsUnfolding {
    unfold_settings_snapshot(&value.to_string()).expect("снимок разворачивается")
}

fn has_drift(unfolding: &super::SettingsUnfolding, expected: &SettingsDrift) -> bool {
    unfolding.drift.contains(expected)
}

// ---------- круг «настройки → снимок → настройки» ----------

#[test]
fn settings_roundtrip_through_snapshot_without_any_drift() {
    for settings in [AppSettings::default(), customised_settings()] {
        let text = settings_snapshot_text(&settings, &["metering_period".to_owned(), "raw_scene".to_owned()])
            .expect("снимок пишется");
        let unfolding = unfold_settings_snapshot(&text).expect("снимок разворачивается");
        assert_eq!(unfolding.settings, settings);
        assert_eq!(unfolding.document_schema, CURRENT_SCHEMA_VERSION);
        assert_eq!(unfolding.pinned, ["metering_period", "raw_scene"]);
        assert_eq!(unfolding.drift, Vec::<SettingsDrift>::new());
        assert_eq!(unfolding.origin, SnapshotOrigin::Envelope);
    }
}

#[test]
fn snapshot_text_is_a_tagged_envelope_with_current_schema_document() {
    let json = snapshot_json(&customised_settings(), &["raw_scene"]);
    assert_eq!(json["format"], json!(SETTINGS_SNAPSHOT_FORMAT));
    assert_eq!(json["document"]["schema_version"], json!(CURRENT_SCHEMA_VERSION));
    assert_eq!(json["document"]["settings"]["photo"]["format"], json!("jpeg"));
    assert_eq!(json["pinned"], json!(["raw_scene"]));
}

// ---------- терпимость ----------

#[test]
fn unknown_keys_are_named_and_skipped_while_everything_else_is_kept() {
    let expected = customised_settings();
    let mut json = snapshot_json(&expected, &[]);
    json["document"]["settings"]["photo"]["ghost_field"] = json!(1);
    json["document"]["settings"]["future_group"] = json!({ "x": true });
    json["document"]["extra_top_level"] = json!("?");

    let unfolding = unfold(&json);
    assert_eq!(unfolding.settings, expected);
    assert_eq!(
        unfolding.drift,
        [
            SettingsDrift::UnknownSkipped {
                path: "<document>.extra_top_level".to_owned()
            },
            SettingsDrift::UnknownSkipped {
                path: "future_group".to_owned()
            },
            SettingsDrift::UnknownSkipped {
                path: "photo.ghost_field".to_owned()
            },
        ]
    );
}

#[test]
fn missing_keys_are_named_and_take_defaults() {
    let mut json = snapshot_json(&customised_settings(), &[]);
    let settings_json = json["document"]["settings"].as_object_mut().expect("settings — объект");
    settings_json.remove("denoise");
    settings_json["video"]
        .as_object_mut()
        .expect("video — объект")
        .remove("fps");

    let unfolding = unfold(&json);
    let mut expected = customised_settings();
    expected.denoise = Default::default();
    expected.video.fps = Default::default();
    assert_eq!(unfolding.settings, expected);
    assert_eq!(
        unfolding.drift,
        [
            // Сначала то, что нашлось внутри присутствующих групп, затем недостающие группы корня.
            SettingsDrift::MissingDefaulted {
                path: "video.fps".to_owned()
            },
            SettingsDrift::MissingDefaulted {
                path: "denoise".to_owned()
            },
        ]
    );
}

#[test]
fn vanished_enum_word_resets_only_that_leaf_and_keeps_its_neighbours() {
    let expected = customised_settings();
    let mut json = snapshot_json(&expected, &[]);
    // Слово перечисления, которого больше нет, рядом с живыми изменёнными значениями той же группы.
    json["document"]["settings"]["video"]["fps"] = json!("fps_removed_long_ago");

    let unfolding = unfold(&json);
    let mut with_default_fps = expected.clone();
    with_default_fps.video.fps = VideoFps::default();
    assert_eq!(unfolding.settings, with_default_fps);
    // Соседи по группе и по документу сохранены.
    assert_eq!(unfolding.settings.video.codec, VideoCodec::H264);
    assert_eq!(unfolding.settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(unfolding.drift.len(), 1);
    assert!(
        matches!(&unfolding.drift[0], SettingsDrift::ValueRejected { path, reason }
            if path == "video.fps" && reason.contains("fps_removed_long_ago")),
        "ожидали отказ с именем пути и словом из ответа разбора, получили {:?}",
        unfolding.drift
    );
}

#[test]
fn enum_with_data_and_linked_slots_are_accepted_or_rejected_as_a_whole() {
    let mut json = snapshot_json(&AppSettings::default(), &[]);
    // Перечисление с данными: слово-вариант вместо объекта и новый объект вместо слова.
    json["document"]["settings"]["advanced"]["lens_shading"] = json!({ "on": "half" });
    // Слоты таймера не возрастают: группа отвергается целиком, но не ломает остальное.
    json["document"]["settings"]["timer"] = json!({ "short": 10, "medium": 5, "long": 3 });
    json["document"]["settings"]["aids"]["grid"] = json!("on");

    let unfolding = unfold(&json);
    assert_eq!(
        unfolding.settings.advanced.lens_shading,
        LensShadingSetting::On(ShadingStrength::Half)
    );
    assert_eq!(unfolding.settings.aids.grid, Aid::On);
    // Слоты вернулись к умолчанию (3/5/10), а не остались «наполовину».
    assert_eq!(unfolding.settings.timer, TimerSlots::default());
    assert!(
        unfolding
            .drift
            .iter()
            .any(|drift| matches!(drift, SettingsDrift::ValueRejected { path, .. } if path.starts_with("timer"))),
        "отказ по слотам таймера должен быть назван: {:?}",
        unfolding.drift
    );
}

#[test]
fn newer_schema_is_unfolded_tolerantly_and_named() {
    let expected = customised_settings();
    let mut json = snapshot_json(&expected, &[]);
    json["document"]["schema_version"] = json!(CURRENT_SCHEMA_VERSION + 4);
    json["document"]["settings"]["brand_new_group"] = json!({});

    let unfolding = unfold(&json);
    assert_eq!(unfolding.settings, expected);
    assert_eq!(unfolding.document_schema, CURRENT_SCHEMA_VERSION + 4);
    assert_eq!(
        unfolding.drift[0],
        SettingsDrift::NewerSchema {
            found: CURRENT_SCHEMA_VERSION + 4,
            supported: CURRENT_SCHEMA_VERSION,
        }
    );
    assert!(has_drift(
        &unfolding,
        &SettingsDrift::UnknownSkipped {
            path: "brand_new_group".to_owned()
        }
    ));
}

// ---------- «голые» документы старых схем ----------

const V1_DOCUMENT: &str = r#"{
    "schema_version": 1,
    "settings": {
        "photo": { "format": "jpeg", "dng_mode": "cleaned" },
        "preserve": { "raw": "keep" },
        "aids": { "grid": "on" }
    },
    "shooting": { "raw": "on" },
    "imported": { "legacy_white": true }
}"#;

const V2_DOCUMENT: &str = r#"{
    "schema_version": 2,
    "settings": {
        "preserve": { "video_format": "reset", "video_color": "keep", "video_audio": "keep" },
        "video": {
            "resolution": "p1080",
            "fps": "fps24",
            "color": "hdr10_pq",
            "stabilization": { "mode": "action" },
            "audio": { "format": { "wav_lpcm": { "bits": "bits16" } } }
        }
    },
    "video_shooting": {
        "format": { "resolution": "p1080", "fps": "fps24" },
        "audio_pipeline": "vendor"
    },
    "imported": { "legacy_white": true }
}"#;

/// Что прочитал бы строгий путь телефона из того же текста: эталон «теми же миграциями, что и файл».
fn settings_read_by_strict_file_path(document: &str) -> AppSettings {
    let directory = TempDir::new("scene-settings-strict-reference");
    fs::write(directory.path().join(FILE_NAME), document).expect("запись файла");
    let opened = open(directory.path());
    let snapshot = opened.store.snapshot();
    snapshot.settings.clone()
}

fn assert_only_missing_drift(unfolding: &super::SettingsUnfolding) {
    let unexpected: Vec<_> = unfolding
        .drift
        .iter()
        .filter(|drift| !matches!(drift, SettingsDrift::MissingDefaulted { .. }))
        .collect();
    assert!(
        unexpected.is_empty(),
        "кроме недостающих ключей расхождений быть не должно: {unexpected:?}"
    );
}

#[test]
fn bare_v1_document_is_migrated_like_the_file_and_unfolds() {
    let unfolding = unfold_settings_snapshot(V1_DOCUMENT).expect("v1 разворачивается");
    assert_eq!(unfolding.document_schema, 1);
    assert!(unfolding.pinned.is_empty());
    assert_eq!(unfolding.origin, SnapshotOrigin::BareDocument);
    assert_eq!(unfolding.settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(unfolding.settings.aids.grid, Aid::On);
    assert_eq!(unfolding.settings.preserve.raw, settings_contract::Preserve::Keep);
    // Миграция v1 → v3 дала видео-умолчания; результат совпадает с тем, что прочитал бы файл на телефоне.
    assert_eq!(unfolding.settings, settings_read_by_strict_file_path(V1_DOCUMENT));
    assert_only_missing_drift(&unfolding);
}

#[test]
fn bare_v2_document_is_migrated_like_the_file_and_unfolds() {
    let unfolding = unfold_settings_snapshot(V2_DOCUMENT).expect("v2 разворачивается");
    assert_eq!(unfolding.document_schema, 2);
    // Выбор из v2 стал умолчанием быстрых видео-переключателей (результат миграции v2 → v3).
    assert_eq!(unfolding.settings.video_defaults.fps, VideoFps::Fps24);
    assert_eq!(unfolding.settings.video.fps, VideoFps::Fps24);
    assert_eq!(unfolding.settings, settings_read_by_strict_file_path(V2_DOCUMENT));
    // Поля, которые миграция убрала (`video_shooting`, `video_audio`), не называются неизвестными.
    assert_only_missing_drift(&unfolding);
}

#[test]
fn bare_document_with_removed_group_and_legacy_dual_cam_layout_unfolds_without_unknown_drift() {
    let document = json!({
        "schema_version": 3,
        "settings": {
            "recorder": { "series_length": "five_seconds" },
            "photo": { "format": "jpeg" },
            "video": { "dual_cam": { "layout": "two_separate_files" } },
        },
    });
    let unfolding = unfold(&document);
    assert_eq!(unfolding.settings.photo.format, PhotoFormat::Jpeg);
    assert_only_missing_drift(&unfolding);
}

// ---------- ошибки ----------

#[test]
fn not_a_json_object_is_an_error() {
    assert_eq!(
        unfold_settings_snapshot("[1, 2, 3]").expect_err("массив — не снимок"),
        SettingsUnfoldError::NotAnObject
    );
    assert_eq!(
        unfold_settings_snapshot("42").expect_err("число — не снимок"),
        SettingsUnfoldError::NotAnObject
    );
    assert!(matches!(
        unfold_settings_snapshot("не json").expect_err("мусор — не снимок"),
        SettingsUnfoldError::NotJson(_)
    ));
    // Документ внутри конверта тоже обязан быть объектом.
    let envelope = json!({ "format": SETTINGS_SNAPSHOT_FORMAT, "document": [1], "pinned": [] });
    assert_eq!(
        unfold_settings_snapshot(&envelope.to_string()).expect_err("документ-массив — не снимок"),
        SettingsUnfoldError::NotAnObject
    );
}

#[test]
fn unknown_or_broken_envelope_is_an_error() {
    let future_envelope = json!({ "format": "fasticamera.settings-snapshot/2", "document": {}, "pinned": [] });
    assert_eq!(
        unfold_settings_snapshot(&future_envelope.to_string()).expect_err("чужой формат"),
        SettingsUnfoldError::Envelope(EnvelopeError::UnknownFormat {
            found: "\"fasticamera.settings-snapshot/2\"".to_owned()
        })
    );
    let no_document = json!({ "format": SETTINGS_SNAPSHOT_FORMAT, "pinned": [] });
    assert!(matches!(
        unfold_settings_snapshot(&no_document.to_string()).expect_err("нет документа"),
        SettingsUnfoldError::Envelope(EnvelopeError::Malformed { .. })
    ));
    let bad_pinned = json!({
        "format": SETTINGS_SNAPSHOT_FORMAT,
        "document": { "schema_version": CURRENT_SCHEMA_VERSION },
        "pinned": [1],
    });
    assert!(matches!(
        unfold_settings_snapshot(&bad_pinned.to_string()).expect_err("закреп не строка"),
        SettingsUnfoldError::Envelope(EnvelopeError::Malformed { .. })
    ));
}

#[test]
fn document_without_schema_version_is_an_error() {
    assert_eq!(
        unfold_settings_snapshot(r#"{ "settings": {} }"#).expect_err("без версии схемы"),
        SettingsUnfoldError::MissingSchemaVersion
    );
}

// ---------- разница и её применение ----------

#[test]
fn diff_lists_only_changed_leaves_in_stable_order() {
    let before = AppSettings::default();
    let after = customised_settings();
    let changes = diff_settings(&before, &after).expect("разница считается");
    let paths: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "advanced.lens_shading",
            "aids.grid",
            "photo.format",
            "timer.long",
            "timer.medium",
            "timer.short",
            "video.codec",
            "video.fps",
        ]
    );
    assert_eq!(changes[0].value, json!("off"));
    assert_eq!(changes[2].value, json!("jpeg"));
    assert_eq!(diff_settings(&after, &after).expect("разница считается"), []);
    // Порядок не зависит от того, в какой раз считаем.
    assert_eq!(changes, diff_settings(&before, &after).expect("разница считается"));
}

#[test]
fn applying_the_diff_to_before_gives_after_for_many_kinds_of_changes() {
    let cases = [
        (AppSettings::default(), customised_settings()),
        (customised_settings(), AppSettings::default()),
        // Вариант перечисления с данными меняется «внутри»: `{on: full}` → `{on: quarter}`.
        (AppSettings::default(), {
            let mut after = AppSettings::default();
            after.advanced.lens_shading = LensShadingSetting::On(ShadingStrength::Quarter);
            after
        }),
        // Слоты таймера меняются так, что по одному листу промежуточное состояние неверно.
        (
            AppSettings {
                timer: slots(2, 3, 5),
                ..AppSettings::default()
            },
            AppSettings {
                timer: slots(15, 20, 30),
                ..AppSettings::default()
            },
        ),
    ];
    for (before, after) in cases {
        let changes = diff_settings(&before, &after).expect("разница считается");
        let applied = apply_settings_changes(&before, &changes).expect("применение");
        assert_eq!(applied.settings, after);
        assert_eq!(applied.drift, Vec::<SettingsDrift>::new());
    }
}

#[test]
fn apply_names_unknown_paths_and_rejected_values_but_keeps_the_good_changes() {
    let before = AppSettings::default();
    let changes = [
        SettingsLeafChange {
            path: "photo.format".to_owned(),
            value: json!("jpeg"),
        },
        SettingsLeafChange {
            path: "photo.removed_field".to_owned(),
            value: json!(1),
        },
        SettingsLeafChange {
            path: "video.fps".to_owned(),
            value: json!("fps_removed_long_ago"),
        },
        SettingsLeafChange {
            path: "aids.grid".to_owned(),
            value: json!("on"),
        },
    ];
    let applied = apply_settings_changes(&before, &changes).expect("применение");
    let mut expected = before.clone();
    expected.photo.format = PhotoFormat::Jpeg;
    expected.aids.grid = Aid::On;
    assert_eq!(applied.settings, expected);
    assert_eq!(applied.drift.len(), 2);
    assert!(has_unknown(&applied.drift, "photo.removed_field"));
    assert!(
        applied
            .drift
            .iter()
            .any(|drift| matches!(drift, SettingsDrift::ValueRejected { path, .. } if path == "video.fps")),
        "отказ по video.fps должен быть назван: {:?}",
        applied.drift
    );
}

fn has_unknown(drift: &[SettingsDrift], expected_path: &str) -> bool {
    drift
        .iter()
        .any(|item| matches!(item, SettingsDrift::UnknownSkipped { path } if path == expected_path))
}
