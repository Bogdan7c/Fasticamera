//! Тесты группы «Debug»: тумблер журнала меняет снимок, переживает перезапуск, старый файл без группы читается.

use serde_json::json;
use settings_contract::{
    DebugLayer, FlightRecorderSwitch, LayerSwitch, RawSceneSwitch, ReferenceFramesSwitch, SettingChange,
    SummaryGridSetting, WarpGridSetting,
};
use std::fs;

use super::{FILE_NAME, applied, open, read_json};
use crate::CURRENT_SCHEMA_VERSION;
use crate::LoadOutcome;
use crate::test_support::TempDir;

#[test]
fn flight_recorder_switch_is_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("flight-recorder-switch");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.debug.flight_recorder,
            FlightRecorderSwitch::Off,
            "по умолчанию журнал выключен"
        );
        let after = applied(
            opened
                .store
                .apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On)),
        );
        assert_eq!(after.settings.debug.flight_recorder, FlightRecorderSwitch::On);
        assert_eq!(
            opened.store.snapshot().settings.debug.flight_recorder,
            FlightRecorderSwitch::On,
            "снимок хранилища тоже поменялся"
        );
    } // закрытие дописывает последнее
    assert_eq!(
        read_json(dir.path())["settings"]["debug"]["flight_recorder"],
        json!("on")
    );
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.debug.flight_recorder,
        FlightRecorderSwitch::On,
        "тумблер пережил перезапуск (FR18)"
    );
}

#[test]
fn file_written_before_the_debug_group_reads_with_recorder_off() {
    let dir = TempDir::new("debug-old-file");
    // Файл текущей схемы без группы `debug`: схему не повышали, хватает `serde(default)`.
    let old_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"photo":{{"format":"jpeg"}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), old_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::Off);
    assert_eq!(
        settings.debug.layers.all_layers,
        LayerSwitch::Off,
        "слои выключены (FR23)"
    );
    assert!(settings.debug.layers.chosen.is_empty());
    assert_eq!(
        settings.debug.summary_grid,
        SummaryGridSetting::default(),
        "сетка 4x4 (FR21)"
    );
    assert_eq!(
        settings.photo.format,
        settings_contract::PhotoFormat::Jpeg,
        "остальное из файла не потеряно"
    );
}

#[test]
fn file_of_session_01_with_only_the_recorder_switch_reads_with_default_layers_and_grid() {
    let dir = TempDir::new("debug-old-recorder-only");
    // Файл из сессии 01: в группе `debug` один тумблер, слоёв и сетки ещё нет.
    let old_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"debug":{{"flight_recorder":"on"}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), old_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let debug = opened.store.snapshot().settings.debug;
    assert_eq!(debug.flight_recorder, FlightRecorderSwitch::On, "тумблер не потерян");
    assert_eq!(debug.layers.all_layers, LayerSwitch::Off);
    assert_eq!(debug.summary_grid.side(), 4);
}

#[test]
fn layer_selection_and_grid_are_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("debug-layers-grid");
    {
        let opened = open(dir.path());
        let chosen = applied(opened.store.apply(SettingChange::DebugLayer {
            layer: DebugLayer::ProcessingZoom,
            switch: LayerSwitch::On,
        }));
        assert!(chosen.settings.debug.layers.chosen.contains(DebugLayer::ProcessingZoom));
        assert_eq!(
            chosen.settings.debug.layers.all_layers,
            LayerSwitch::Off,
            "All не тронут"
        );
        let all_on = applied(opened.store.apply(SettingChange::DebugAllLayers(LayerSwitch::On)));
        assert_eq!(all_on.settings.debug.layers.all_layers, LayerSwitch::On);
        assert!(
            all_on.settings.debug.layers.chosen.contains(DebugLayer::ProcessingZoom),
            "выбор сохранён"
        );
        let grid = SummaryGridSetting::try_from(16).expect("16 допустимо");
        let after = applied(opened.store.apply(SettingChange::DebugSummaryGrid(grid)));
        assert_eq!(after.settings.debug.summary_grid, grid);
    }
    assert_eq!(
        read_json(dir.path())["settings"]["debug"]["layers"],
        json!({ "all_layers": "on", "chosen": ["processing_zoom"] })
    );
    assert_eq!(read_json(dir.path())["settings"]["debug"]["summary_grid"], json!(16));
    let reopened = open(dir.path());
    let debug = reopened.store.snapshot().settings.debug;
    assert_eq!(debug.layers.all_layers, LayerSwitch::On);
    assert!(debug.layers.chosen.contains(DebugLayer::ProcessingZoom));
    assert_eq!(debug.summary_grid.side(), 16);
}

/// Слой «Speed & Encoder» выбирается и переживает перезапуск отдельно от соседнего слоя.
#[test]
fn speed_encoder_layer_is_persisted_by_name_without_touching_the_other_layer() {
    let dir = TempDir::new("debug-speed-encoder");
    {
        let opened = open(dir.path());
        applied(opened.store.apply(SettingChange::DebugLayer {
            layer: DebugLayer::SpeedEncoder,
            switch: LayerSwitch::On,
        }));
    }
    assert_eq!(
        read_json(dir.path())["settings"]["debug"]["layers"],
        json!({ "all_layers": "off", "chosen": ["speed_encoder"] })
    );
    let reopened = open(dir.path());
    let layers = reopened.store.snapshot().settings.debug.layers;
    assert!(layers.includes(DebugLayer::SpeedEncoder));
    assert!(!layers.includes(DebugLayer::ProcessingZoom));
}

#[test]
fn turning_all_layers_off_after_reopen_restores_the_chosen_set() {
    let dir = TempDir::new("debug-all-off-restores");
    {
        let opened = open(dir.path());
        applied(opened.store.apply(SettingChange::DebugLayer {
            layer: DebugLayer::ProcessingZoom,
            switch: LayerSwitch::On,
        }));
        applied(opened.store.apply(SettingChange::DebugAllLayers(LayerSwitch::On)));
    }
    let reopened = open(dir.path());
    let after = applied(reopened.store.apply(SettingChange::DebugAllLayers(LayerSwitch::Off)));
    assert_eq!(after.settings.debug.layers.all_layers, LayerSwitch::Off);
    assert!(
        after.settings.debug.layers.includes(DebugLayer::ProcessingZoom),
        "прежний выбор вернулся"
    );
}

#[test]
fn file_with_a_layer_unknown_to_this_build_loads_without_losing_other_settings() {
    let dir = TempDir::new("debug-unknown-layer");
    // Файл записала сборка новее (в ней есть слой, которого здесь нет), схема файла та же: без терпимости к имени
    // слоя весь файл ушёл бы в карантин, а настройки владельца сбросились бы на умолчания.
    let newer_build_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"photo":{{"format":"jpeg"}},"debug":{{"flight_recorder":"on","layers":{{"all_layers":"off","chosen":["future_layer","processing_zoom"]}},"summary_grid":16}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), newer_build_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(
        opened.outcome,
        LoadOutcome::Loaded { migrated_from: None },
        "файл прочитан, а не отложен в карантин"
    );
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(
        settings.photo.format,
        settings_contract::PhotoFormat::Jpeg,
        "настройки владельца целы"
    );
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::On);
    assert_eq!(settings.debug.summary_grid.side(), 16);
    assert!(settings.debug.layers.chosen.contains(DebugLayer::ProcessingZoom));
    let quarantined = fs::read_dir(dir.path())
        .expect("каталог")
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"));
    assert!(!quarantined, "карантинного файла нет");
}

#[test]
fn file_with_a_grid_out_of_range_is_still_set_aside_whole_like_any_invalid_value() {
    let dir = TempDir::new("debug-grid-out-of-range");
    // Недопустимое ЗНАЧЕНИЕ (в отличие от неизвестного имени слоя) остаётся ошибкой формы файла, как у всех настроек.
    let bad_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"debug":{{"summary_grid":99}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), bad_file).expect("запись");
    let opened = open(dir.path());
    assert!(
        matches!(opened.outcome, LoadOutcome::CorruptSetAside { .. }),
        "{:?}",
        opened.outcome
    );
    assert_eq!(
        opened.store.snapshot().settings.debug.summary_grid.side(),
        4,
        "умолчание"
    );
}

/// «Full Warp Grid» меняет только своё поле, пишется в файл под своим именем и переживает перезапуск; слои, сетка зон и
/// тумблер журнала остаются как были.
#[test]
fn warp_grid_is_applied_persisted_and_leaves_the_neighbouring_debug_fields_alone() {
    let dir = TempDir::new("debug-warp-grid");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.debug.warp_grid,
            WarpGridSetting::SummaryOnly,
            "по умолчанию — сводка"
        );
        applied(
            opened
                .store
                .apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On)),
        );
        applied(opened.store.apply(SettingChange::DebugLayer {
            layer: DebugLayer::Stabilization,
            switch: LayerSwitch::On,
        }));
        let before = opened.store.snapshot().settings.debug;
        let after = applied(opened.store.apply(SettingChange::DebugWarpGrid(WarpGridSetting::Full)))
            .settings
            .debug;
        assert_eq!(after.warp_grid, WarpGridSetting::Full);
        assert_eq!(after.flight_recorder, before.flight_recorder);
        assert_eq!(after.layers, before.layers, "слои не тронуты");
        assert_eq!(after.summary_grid, before.summary_grid, "сетка зон не тронута");
    }
    let file = read_json(dir.path());
    assert_eq!(file["settings"]["debug"]["warp_grid"], json!("full"));
    assert_eq!(
        file["settings"]["debug"]["layers"],
        json!({ "all_layers": "off", "chosen": ["stabilization"] })
    );
    let reopened = open(dir.path());
    let debug = reopened.store.snapshot().settings.debug;
    assert_eq!(debug.warp_grid, WarpGridSetting::Full, "тумблер пережил перезапуск");
    assert!(debug.layers.chosen.contains(DebugLayer::Stabilization));
}

#[test]
fn file_of_session_02_without_the_warp_grid_reads_with_the_summary_default() {
    let dir = TempDir::new("debug-old-without-warp-grid");
    let old_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"debug":{{"flight_recorder":"on","layers":{{"all_layers":"off","chosen":["speed_encoder"]}},"summary_grid":8}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), old_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let debug = opened.store.snapshot().settings.debug;
    assert_eq!(debug.warp_grid, WarpGridSetting::SummaryOnly);
    assert_eq!(debug.summary_grid.side(), 8, "остальное из файла не потеряно");
}

#[test]
fn the_denoise_layer_and_the_32_grid_are_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("debug-denoise-grid-32");
    {
        let opened = open(dir.path());
        let chosen = applied(opened.store.apply(SettingChange::DebugLayer {
            layer: DebugLayer::Denoise,
            switch: LayerSwitch::On,
        }));
        assert!(chosen.settings.debug.layers.chosen.contains(DebugLayer::Denoise));
        assert!(
            !chosen.settings.debug.layers.chosen.contains(DebugLayer::Stabilization),
            "соседний слой не включился"
        );
        let grid = SummaryGridSetting::try_from(32).expect("32 допустимо");
        let after = applied(opened.store.apply(SettingChange::DebugSummaryGrid(grid)));
        assert_eq!(after.settings.debug.summary_grid, grid);
    }
    let file = read_json(dir.path());
    assert_eq!(
        file["settings"]["debug"]["layers"],
        json!({ "all_layers": "off", "chosen": ["denoise"] })
    );
    assert_eq!(file["settings"]["debug"]["summary_grid"], json!(32));
    let debug = open(dir.path()).store.snapshot().settings.debug;
    assert!(debug.layers.chosen.contains(DebugLayer::Denoise));
    assert_eq!(debug.summary_grid.side(), 32);
}

#[test]
fn raw_scene_switch_is_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("raw-scene-switch");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.debug.raw_scene,
            RawSceneSwitch::Off,
            "по умолчанию видео пишется как обычно"
        );
        let after = applied(opened.store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On)));
        assert_eq!(after.settings.debug.raw_scene, RawSceneSwitch::On);
        assert_eq!(
            after.settings.debug.flight_recorder,
            FlightRecorderSwitch::Off,
            "тумблер сцены не переключает тумблер журнала: журнал поднимает приложение"
        );
    } // закрытие дописывает последнее
    assert_eq!(read_json(dir.path())["settings"]["debug"]["raw_scene"], json!("on"));
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.debug.raw_scene,
        RawSceneSwitch::On,
        "тумблер пережил перезапуск"
    );
}

#[test]
fn file_written_before_the_raw_scene_field_reads_with_it_off_and_keeps_the_journal_switch() {
    let dir = TempDir::new("raw-scene-old-file");
    // Схему не повышали: `debug` в файле есть, поля `raw_scene` ещё нет.
    let old_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"debug":{{"flight_recorder":"on"}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), old_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(settings.debug.raw_scene, RawSceneSwitch::Off);
    assert_eq!(
        settings.debug.flight_recorder,
        FlightRecorderSwitch::On,
        "остальное прочитано как было"
    );
}

#[test]
fn reference_frames_switch_is_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("reference-frames-switch");
    {
        let opened = open(dir.path());
        let after = applied(
            opened
                .store
                .apply(SettingChange::DebugReferenceFrames(ReferenceFramesSwitch::On)),
        );
        assert_eq!(after.settings.debug.reference_frames, ReferenceFramesSwitch::On);
        assert_eq!(
            after.settings.debug.raw_scene,
            RawSceneSwitch::Off,
            "тумблер эталонов сцену сам не включает"
        );
    } // закрытие дописывает последнее
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.debug.reference_frames,
        ReferenceFramesSwitch::On,
        "тумблер пережил перезапуск"
    );
}
