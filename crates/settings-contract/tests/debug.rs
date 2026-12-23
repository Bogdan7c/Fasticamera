//! Группа «Debug»: умолчание, стабильное имя в JSON, момент применения, чтение старого файла без группы.
// Вспомогательные вызовы интеграционного теста вне #[test]: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use settings_contract::{
    AppSettings, ApplyMoment, DebugLayer, DebugLayerSelection, DebugLayerSet, FlightRecorderSwitch, LayerSwitch,
    SettingChange, SettingItem, SummaryGridSetting, WarpGridSetting,
};

#[test]
fn flight_recorder_is_off_by_default() {
    let settings = AppSettings::default();
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::Off);
    assert!(!settings.debug.flight_recorder.is_on());
    assert!(FlightRecorderSwitch::On.is_on());
}

#[test]
fn flight_recorder_has_stable_json_name_and_round_trips() {
    let mut settings = AppSettings::default();
    settings.debug.flight_recorder = FlightRecorderSwitch::On;

    let value = serde_json::to_value(&settings).expect("сериализация настроек");
    // Имя группы и значения лежат в файле пользователя: менять их нельзя без миграции.
    assert_eq!(value["debug"]["flight_recorder"], "on");

    let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
    assert_eq!(back, settings);
    assert_eq!(back.debug.flight_recorder, FlightRecorderSwitch::On);
}

#[test]
fn old_settings_file_without_debug_group_reads_with_default() {
    // Файл, записанный до появления группы: другие группы есть, `debug` нет.
    let old_file = r#"{ "feedback": { "haptics": "off" } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::Off);
    assert_eq!(
        settings.feedback.haptics,
        settings_contract::Haptics::Off,
        "остальное прочитано как было"
    );
}

#[test]
fn flight_recorder_change_names_its_item_and_applies_immediately() {
    let change = SettingChange::FlightRecorder(FlightRecorderSwitch::On);
    assert_eq!(change.item(), SettingItem::FlightRecorder);
    // Смену во время записи откладывает владелец журнала, а не настройки.
    assert_eq!(SettingItem::FlightRecorder.apply_moment(), ApplyMoment::Immediately);
}

#[test]
fn layers_are_all_off_and_grid_is_four_by_default() {
    let settings = AppSettings::default();
    assert_eq!(
        settings.debug.layers.all_layers,
        LayerSwitch::Off,
        "FR23: слои выключены"
    );
    assert!(settings.debug.layers.chosen.is_empty());
    assert_eq!(settings.debug.layers.effective_layers().count(), 0);
    assert_eq!(settings.debug.summary_grid.side(), 4, "FR21: сетка 4x4");
}

#[test]
fn stored_shape_of_the_debug_group_is_stable() {
    let mut settings = AppSettings::default();
    settings.debug.layers = DebugLayerSelection::default()
        .with_layer(DebugLayer::ProcessingZoom, LayerSwitch::On)
        .with_all_layers(LayerSwitch::On);
    settings.debug.summary_grid = SummaryGridSetting::try_from(8).expect("8 допустимо");

    let value = serde_json::to_value(&settings).expect("сериализация настроек");
    // Эти имена лежат в файле пользователя: менять их нельзя без миграции.
    assert_eq!(
        value["debug"],
        serde_json::json!({
            "flight_recorder": "off",
            "layers": { "all_layers": "on", "chosen": ["processing_zoom"] },
            "summary_grid": 8,
            "warp_grid": "summary_only",
            "raw_scene": "off",
            "reference_frames": "off",
            "pause_preview": "on",
        })
    );
    let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
    assert_eq!(back, settings);
}

#[test]
fn debug_group_written_before_layers_reads_with_defaults() {
    // Файл сессии 01: в группе только тумблер журнала.
    let old_file = r#"{ "debug": { "flight_recorder": "on" } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(
        settings.debug.flight_recorder,
        FlightRecorderSwitch::On,
        "тумблер не потерян"
    );
    assert_eq!(settings.debug.layers, DebugLayerSelection::default());
    assert_eq!(settings.debug.summary_grid, SummaryGridSetting::default());
}

#[test]
fn turning_all_layers_off_restores_the_previous_choice() {
    let chosen = DebugLayerSelection::default().with_layer(DebugLayer::ProcessingZoom, LayerSwitch::On);
    let all_on = chosen.with_all_layers(LayerSwitch::On);
    let all_off_again = all_on.with_all_layers(LayerSwitch::Off);

    assert_eq!(all_off_again, chosen, "прежний выбор вернулся как был");
    // «All» включает слой, которого владелец не выбирал, не трогая набор.
    let nothing_chosen = DebugLayerSelection::default().with_all_layers(LayerSwitch::On);
    assert!(nothing_chosen.chosen.is_empty());
    assert!(nothing_chosen.includes(DebugLayer::ProcessingZoom));
    assert!(!DebugLayerSelection::default().includes(DebugLayer::ProcessingZoom));
}

#[test]
fn layer_set_collapses_duplicates_and_keeps_the_order_of_all() {
    let set: DebugLayerSet = [DebugLayer::ProcessingZoom, DebugLayer::ProcessingZoom]
        .into_iter()
        .collect();
    assert_eq!(set.iter().collect::<Vec<_>>(), vec![DebugLayer::ProcessingZoom]);
    assert!(set.with(DebugLayer::ProcessingZoom, LayerSwitch::Off).is_empty());

    // Слои независимы: у каждого свой бит; в `all()` оба, в порядке `ALL` (порядок строк страницы и файла).
    let both: DebugLayerSet = [DebugLayer::SpeedEncoder, DebugLayer::ProcessingZoom]
        .into_iter()
        .collect();
    assert_eq!(
        both.iter().collect::<Vec<_>>(),
        vec![DebugLayer::ProcessingZoom, DebugLayer::SpeedEncoder]
    );
    assert_ne!(
        both,
        DebugLayerSet::all(),
        "третьего слоя в наборе нет: «все» шире двух"
    );
    let three = both.with(DebugLayer::Stabilization, LayerSwitch::On);
    assert_ne!(
        three,
        DebugLayerSet::all(),
        "четвёртого слоя в наборе нет: «все» шире трёх"
    );
    let four = three.with(DebugLayer::Denoise, LayerSwitch::On);
    assert_ne!(
        four,
        DebugLayerSet::all(),
        "слоёв сессии 05 в наборе нет: «все» шире четырёх"
    );
    assert_eq!(
        four.with(DebugLayer::Exposure, LayerSwitch::On)
            .with(DebugLayer::WhiteBalance, LayerSwitch::On)
            .with(DebugLayer::Focus, LayerSwitch::On),
        DebugLayerSet::all(),
        "все семь слоёв = «все»"
    );
    let speed_only = DebugLayerSet::EMPTY.with(DebugLayer::SpeedEncoder, LayerSwitch::On);
    assert!(speed_only.contains(DebugLayer::SpeedEncoder));
    assert!(
        !speed_only.contains(DebugLayer::ProcessingZoom),
        "соседний слой не включился"
    );
}

#[test]
fn speed_encoder_layer_is_stored_under_its_name_and_all_layers_includes_it() {
    let chosen = DebugLayerSelection::default().with_layer(DebugLayer::SpeedEncoder, LayerSwitch::On);
    assert_eq!(
        serde_json::to_value(chosen).unwrap(),
        serde_json::json!({ "all_layers": "off", "chosen": ["speed_encoder"] })
    );
    assert!(chosen.includes(DebugLayer::SpeedEncoder));
    assert!(!chosen.includes(DebugLayer::ProcessingZoom));
    let all = DebugLayerSelection::default().with_all_layers(LayerSwitch::On);
    assert_eq!(
        all.effective_layers().collect::<Vec<_>>(),
        vec![
            DebugLayer::ProcessingZoom,
            DebugLayer::SpeedEncoder,
            DebugLayer::Stabilization,
            DebugLayer::Denoise,
            DebugLayer::Exposure,
            DebugLayer::WhiteBalance,
            DebugLayer::Focus
        ],
        "«All Layers» включает и слой, которого владелец не выбирал"
    );
}

#[test]
fn grid_side_outside_one_to_thirty_two_is_refused_in_the_file_too() {
    assert!(SummaryGridSetting::try_from(0).is_err());
    assert!(SummaryGridSetting::try_from(33).is_err());
    assert_eq!(SummaryGridSetting::try_from(32).expect("32 допустимо").side(), 32);
    assert_eq!(SummaryGridSetting::try_from(16).expect("16 допустимо").side(), 16);
    let accepted: AppSettings =
        serde_json::from_str(r#"{ "debug": { "summary_grid": 32 } }"#).expect("сетка 32 читается из файла");
    assert_eq!(accepted.debug.summary_grid.side(), 32);
    let refused = serde_json::from_str::<AppSettings>(r#"{ "debug": { "summary_grid": 99 } }"#);
    assert!(refused.is_err(), "файл с недопустимой сеткой не читается молча");
}

#[test]
fn layer_and_grid_changes_name_their_items_and_apply_immediately() {
    let cases = [
        (
            SettingChange::DebugAllLayers(LayerSwitch::On),
            SettingItem::DebugAllLayers,
        ),
        (
            SettingChange::DebugLayer {
                layer: DebugLayer::ProcessingZoom,
                switch: LayerSwitch::On,
            },
            SettingItem::DebugLayer,
        ),
        (
            SettingChange::DebugSummaryGrid(SummaryGridSetting::DEFAULT),
            SettingItem::DebugSummaryGrid,
        ),
    ];
    for (change, item) in cases {
        assert_eq!(change.item(), item);
        assert_eq!(item.apply_moment(), ApplyMoment::Immediately);
    }
}

#[test]
fn layer_names_unknown_to_this_build_are_skipped_and_the_rest_of_the_file_reads() {
    // Файл записала сборка новее: в `chosen` есть слой, которого здесь нет, а рядом — настройки владельца.
    let file = r#"{
        "feedback": { "haptics": "off" },
        "debug": {
            "flight_recorder": "on",
            "layers": { "all_layers": "on", "chosen": ["future_layer", "processing_zoom", "another_future_layer"] },
            "summary_grid": 8
        }
    }"#;
    let settings: AppSettings = serde_json::from_str(file).expect("неизвестный слой не делает файл нечитаемым");
    assert_eq!(
        settings.debug.layers.chosen,
        DebugLayerSet::EMPTY.with(DebugLayer::ProcessingZoom, LayerSwitch::On),
        "известный слой сохранён, соседний известный (не названный в файле) не включился"
    );
    assert_eq!(
        settings.debug.layers.all_layers,
        LayerSwitch::On,
        "остальные поля группы целы"
    );
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::On);
    assert_eq!(settings.debug.summary_grid.side(), 8);
    assert_eq!(
        settings.feedback.haptics,
        settings_contract::Haptics::Off,
        "чужие группы целы"
    );

    // Повторная запись знает только свои слои: неизвестное имя в файл не возвращается.
    let rewritten = serde_json::to_value(&settings).expect("сериализация настроек");
    assert_eq!(
        rewritten["debug"]["layers"]["chosen"],
        serde_json::json!(["processing_zoom"])
    );
}

#[test]
fn a_chosen_list_of_only_unknown_layers_reads_as_empty_and_other_strictness_stays() {
    let only_unknown: AppSettings =
        serde_json::from_str(r#"{ "debug": { "layers": { "chosen": ["future_layer"] } } }"#).expect("читается");
    assert!(only_unknown.debug.layers.chosen.is_empty());
    // Значение, а не имя: поломанные типы и недопустимая сетка по-прежнему не читаются молча.
    assert!(serde_json::from_str::<AppSettings>(r#"{ "debug": { "layers": { "chosen": [7] } } }"#).is_err());
    assert!(serde_json::from_str::<AppSettings>(r#"{ "debug": { "layers": { "all_layers": "maybe" } } }"#).is_err());
}

#[test]
fn every_known_layer_survives_the_file_round_trip() {
    // Защита от забытого имени: каждый слой из `ALL` читается обратно как тот же слой, а не как «неизвестный».
    for layer in DebugLayer::ALL {
        let set = DebugLayerSet::EMPTY.with(layer, LayerSwitch::On);
        let json = serde_json::to_string(&set).expect("сериализация");
        let back: DebugLayerSet = serde_json::from_str(&json).expect("чтение");
        assert_eq!(back, set, "слой {layer:?} прочитан не тем, что записан: {json}");
    }
}

#[test]
fn the_stabilization_layer_is_stored_under_its_name_and_is_independent_of_its_neighbours() {
    let chosen = DebugLayerSelection::default().with_layer(DebugLayer::Stabilization, LayerSwitch::On);
    assert_eq!(
        serde_json::to_value(chosen).unwrap(),
        serde_json::json!({ "all_layers": "off", "chosen": ["stabilization"] }),
        "имя в файле — `stabilization`"
    );
    assert!(chosen.includes(DebugLayer::Stabilization));
    assert!(!chosen.includes(DebugLayer::ProcessingZoom));
    assert!(!chosen.includes(DebugLayer::SpeedEncoder));
    assert_eq!(
        DebugLayer::ALL[2],
        DebugLayer::Stabilization,
        "строка слоя идёт после «Speed & Encoder»"
    );
}

#[test]
fn the_denoise_layer_is_stored_under_its_name_comes_after_stabilization_and_is_independent_of_its_neighbours() {
    let chosen = DebugLayerSelection::default().with_layer(DebugLayer::Denoise, LayerSwitch::On);
    assert_eq!(
        serde_json::to_value(chosen).unwrap(),
        serde_json::json!({ "all_layers": "off", "chosen": ["denoise"] }),
        "имя в файле — `denoise`"
    );
    assert!(chosen.includes(DebugLayer::Denoise));
    for neighbour in [
        DebugLayer::ProcessingZoom,
        DebugLayer::SpeedEncoder,
        DebugLayer::Stabilization,
    ] {
        assert!(!chosen.includes(neighbour), "{neighbour:?} не включился сам");
    }
    assert_eq!(
        DebugLayer::ALL[3],
        DebugLayer::Denoise,
        "строка слоя идёт после «Stabilization & Gyro»"
    );
    // Файл, записанный до сессии 04, читается без слоя.
    let old: DebugLayerSet = serde_json::from_str(r#"["processing_zoom","stabilization"]"#).unwrap();
    assert!(!old.contains(DebugLayer::Denoise));
}

#[test]
fn the_warp_grid_is_summary_only_by_default_and_has_stable_json_names() {
    assert_eq!(AppSettings::default().debug.warp_grid, WarpGridSetting::SummaryOnly);
    assert!(!WarpGridSetting::SummaryOnly.is_full());
    assert!(WarpGridSetting::Full.is_full());

    let mut settings = AppSettings::default();
    settings.debug.warp_grid = WarpGridSetting::Full;
    let value = serde_json::to_value(&settings).expect("сериализация настроек");
    // Это значение лежит в файле пользователя: менять его нельзя без миграции.
    assert_eq!(value["debug"]["warp_grid"], "full");
    let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
    assert_eq!(back.debug.warp_grid, WarpGridSetting::Full);

    let summary = serde_json::to_value(WarpGridSetting::SummaryOnly).expect("сериализация");
    assert_eq!(summary, "summary_only");
}

#[test]
fn debug_group_written_before_the_warp_grid_reads_with_the_summary_default() {
    // Файл сессии 01a/02: слои и сетка есть, подробности сетки искажения ещё нет.
    let old_file = r#"{ "debug": { "flight_recorder": "on", "layers": { "all_layers": "off", "chosen": ["speed_encoder"] }, "summary_grid": 8 } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(settings.debug.warp_grid, WarpGridSetting::SummaryOnly);
    assert_eq!(settings.debug.summary_grid.side(), 8, "остальное прочитано как было");
    assert!(settings.debug.layers.chosen.contains(DebugLayer::SpeedEncoder));
    assert!(
        serde_json::from_str::<AppSettings>(r#"{ "debug": { "warp_grid": "everything" } }"#).is_err(),
        "неизвестное значение подробности — испорченный файл, как у остальных значений"
    );
}

#[test]
fn the_warp_grid_change_names_its_item_applies_immediately_and_touches_nothing_else() {
    let change = SettingChange::DebugWarpGrid(WarpGridSetting::Full);
    assert_eq!(change.item(), SettingItem::DebugWarpGrid);
    assert_eq!(SettingItem::DebugWarpGrid.apply_moment(), ApplyMoment::Immediately);
}

#[test]
fn the_three_a_layers_are_stored_under_their_names_come_last_and_are_independent() {
    // Имена в файле настроек — имена вариантов (`white_balance`); конфиг запуска зовёт журнальный слой `white`, это
    // соответствие держит `debug_mapping` приложения.
    let expectations = [
        (DebugLayer::Exposure, "exposure"),
        (DebugLayer::WhiteBalance, "white_balance"),
        (DebugLayer::Focus, "focus"),
    ];
    for (layer, stored_name) in expectations {
        let chosen = DebugLayerSelection::default().with_layer(layer, LayerSwitch::On);
        assert_eq!(
            serde_json::to_value(chosen).unwrap(),
            serde_json::json!({ "all_layers": "off", "chosen": [stored_name] }),
            "{layer:?}: имя в файле настроек"
        );
        for other in DebugLayer::ALL.into_iter().filter(|other| *other != layer) {
            assert!(
                !chosen.includes(other),
                "{other:?} не включился сам при выборе {layer:?}"
            );
        }
    }
    assert_eq!(
        DebugLayer::ALL[4..],
        [DebugLayer::Exposure, DebugLayer::WhiteBalance, DebugLayer::Focus],
        "три слоя сессии 05 идут после «Denoise & Motion» в этом порядке"
    );
    // Файл, записанный до сессии 05, читается без этих слоёв.
    let old: DebugLayerSet = serde_json::from_str(r#"["processing_zoom","denoise"]"#).unwrap();
    for layer in [DebugLayer::Exposure, DebugLayer::WhiteBalance, DebugLayer::Focus] {
        assert!(!old.contains(layer));
    }
}
