//! Модель страницы `Debug` и входа на неё (FR16–FR19): что показывается по снимку и что уходит по нажатию.

use settings_contract::{
    AppSettings, DebugLayer, FlightRecorderSwitch, LayerSwitch, PersistenceState, SettingChange, SettingItem,
    SummaryGridSetting, WarpGridSetting,
};
use ui_kit::list::{CheckState, RowAccessory, SwitchState};

use super::content_tests::{checked_labels, row, rows, simple};
use super::{
    PageContent, PageInputs, RowIntent, SettingsPageConfig, SettingsPageConfigError, ToggleTarget, build_page,
};
use crate::settings_view::SettingsPage;

/// Страница `page` по снимку `settings` и заданному конфигу (общий помощник берёт конфиг по умолчанию).
fn page_with_config(page: SettingsPage, settings: &AppSettings, config: &SettingsPageConfig) -> PageContent {
    build_page(
        page,
        Some(SettingsPage::Debug),
        &PageInputs {
            settings,
            persistence: &PersistenceState::Saved,
            warnings: &[],
            presets: &[],
            video_facts: &crate::video::VideoFacts::default(),
            saf_notice: None,
            numeric_notice: None,
            config,
        },
    )
}

fn grid(side: u8) -> SummaryGridSetting {
    SummaryGridSetting::try_from(side).expect("допустимая сторона сетки")
}

#[test]
fn debug_is_the_last_group_of_the_main_page_after_advanced() {
    let content = simple(SettingsPage::Main, &AppSettings::default());

    let last = content.groups.last().expect("группы есть");
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].label, "Debug");
    assert_eq!(last.rows[0].intent, RowIntent::Open(SettingsPage::Debug));
    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let advanced = labels
        .iter()
        .position(|label| *label == "Advanced")
        .expect("Advanced есть");
    assert_eq!(labels.iter().position(|label| *label == "Debug"), Some(advanced + 1));
}

#[test]
fn the_debug_page_has_the_switch_with_an_honest_footnote_and_the_clear_row() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    assert_eq!(content.title, "Debug");
    assert_eq!(content.back_label, "Settings");
    let switch = row(&content, "Flight Recorder");
    assert_eq!(
        switch.accessory,
        RowAccessory::Switch(SwitchState::Off),
        "по умолчанию журнал выключен"
    );
    assert_eq!(switch.intent, RowIntent::Toggle(ToggleTarget::FlightRecorder));
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "Flight Recorder"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под тумблером есть сноска");
    assert!(
        footnote.contains("Applies from the next recording"),
        "сноска честно говорит про следующую запись: {footnote}"
    );
    assert!(
        footnote.contains("app folder"),
        "сноска говорит, где лежат журналы: {footnote}"
    );
    assert_eq!(row(&content, "Clear Journals").intent, RowIntent::ClearJournals);
}

#[test]
fn the_switch_follows_the_snapshot_and_sends_the_matching_change() {
    let mut settings = AppSettings::default();
    settings.debug.flight_recorder = FlightRecorderSwitch::On;
    let content = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&content, "Flight Recorder").accessory,
        RowAccessory::Switch(SwitchState::On)
    );

    assert_eq!(
        ToggleTarget::FlightRecorder.change_for(SwitchState::On),
        SettingChange::FlightRecorder(FlightRecorderSwitch::On)
    );
    assert_eq!(
        ToggleTarget::FlightRecorder.change_for(SwitchState::Off),
        SettingChange::FlightRecorder(FlightRecorderSwitch::Off)
    );
}

#[test]
fn the_confirmation_window_comes_from_config_data_and_zero_is_refused() {
    assert_eq!(SettingsPageConfig::default().clear_journals_confirm_ms, 3_000);
    let from_data: SettingsPageConfig =
        serde_json::from_str(r#"{"clear_journals_confirm_ms":1500}"#).expect("конфиг с другим сроком");
    assert_eq!(from_data.clear_journals_confirm_ms, 1_500);
    assert_eq!(from_data.validate(), Ok(()));

    let zero = SettingsPageConfig {
        clear_journals_confirm_ms: 0,
        ..SettingsPageConfig::default()
    };
    assert_eq!(
        zero.validate(),
        Err(SettingsPageConfigError::ZeroClearJournalsConfirmWindow)
    );
}

#[test]
fn the_debug_page_rows_come_in_the_decided_order() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Flight Recorder",
            "RAW Scene",
            "Reference Frames",
            "Share Scenes",
            "Pause Preview",
            "All Layers",
            "Processing & Zoom",
            "Speed & Encoder",
            "Stabilization & Gyro",
            "Denoise & Motion",
            "Exposure",
            "White Balance",
            "Focus",
            "Full Warp Grid",
            "Summary Grid",
            "Clear Journals",
            "Clear Scenes"
        ]
    );
}

#[test]
fn by_default_all_layers_and_every_layer_are_off_and_toggleable() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    let all = row(&content, "All Layers");
    assert_eq!(all.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(all.intent, RowIntent::Toggle(ToggleTarget::DebugAllLayers));
    let layer = row(&content, "Processing & Zoom");
    assert_eq!(layer.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(
        layer.intent,
        RowIntent::Toggle(ToggleTarget::DebugLayer(DebugLayer::ProcessingZoom))
    );
}

#[test]
fn the_speed_encoder_row_toggles_its_own_layer_and_shows_its_own_state() {
    let off = simple(SettingsPage::Debug, &AppSettings::default());
    let layer = row(&off, "Speed & Encoder");
    assert_eq!(layer.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(
        layer.intent,
        RowIntent::Toggle(ToggleTarget::DebugLayer(DebugLayer::SpeedEncoder))
    );
    assert_eq!(
        ToggleTarget::DebugLayer(DebugLayer::SpeedEncoder).change_for(SwitchState::On),
        SettingChange::DebugLayer {
            layer: DebugLayer::SpeedEncoder,
            switch: LayerSwitch::On
        }
    );

    // Выбран только этот слой: соседний остаётся выключенным.
    let mut settings = AppSettings::default();
    settings.debug.layers = settings
        .debug
        .layers
        .with_layer(DebugLayer::SpeedEncoder, LayerSwitch::On);
    let chosen = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&chosen, "Speed & Encoder").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&chosen, "Processing & Zoom").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
}

#[test]
fn the_denoise_row_toggles_its_own_layer_and_shows_its_own_state() {
    let off = simple(SettingsPage::Debug, &AppSettings::default());
    let layer = row(&off, "Denoise & Motion");
    assert_eq!(layer.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(
        layer.intent,
        RowIntent::Toggle(ToggleTarget::DebugLayer(DebugLayer::Denoise))
    );
    assert_eq!(
        ToggleTarget::DebugLayer(DebugLayer::Denoise).change_for(SwitchState::On),
        SettingChange::DebugLayer {
            layer: DebugLayer::Denoise,
            switch: LayerSwitch::On
        }
    );

    // Выбран только этот слой: соседи остаются выключенными.
    let mut settings = AppSettings::default();
    settings.debug.layers = settings.debug.layers.with_layer(DebugLayer::Denoise, LayerSwitch::On);
    let chosen = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&chosen, "Denoise & Motion").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    for neighbour in ["Processing & Zoom", "Speed & Encoder", "Stabilization & Gyro"] {
        assert_eq!(
            row(&chosen, neighbour).accessory,
            RowAccessory::Switch(SwitchState::Off),
            "{neighbour}"
        );
    }
}

#[test]
fn layer_toggles_send_the_matching_changes() {
    assert_eq!(
        ToggleTarget::DebugAllLayers.change_for(SwitchState::On),
        SettingChange::DebugAllLayers(LayerSwitch::On)
    );
    assert_eq!(
        ToggleTarget::DebugLayer(DebugLayer::ProcessingZoom).change_for(SwitchState::Off),
        SettingChange::DebugLayer {
            layer: DebugLayer::ProcessingZoom,
            switch: LayerSwitch::Off
        }
    );
}

#[test]
fn a_chosen_layer_shows_on_while_all_layers_is_off() {
    let mut settings = AppSettings::default();
    settings.debug.layers = settings
        .debug
        .layers
        .with_layer(DebugLayer::ProcessingZoom, LayerSwitch::On);
    let content = simple(SettingsPage::Debug, &settings);

    assert_eq!(
        row(&content, "All Layers").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
    let layer = row(&content, "Processing & Zoom");
    assert_eq!(layer.accessory, RowAccessory::Switch(SwitchState::On));
    assert!(
        matches!(layer.intent, RowIntent::Toggle(_)),
        "при выключенном All слой нажимается"
    );
}

#[test]
fn with_all_layers_on_the_layer_rows_show_on_and_a_tap_does_nothing() {
    let mut settings = AppSettings::default();
    settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::On);
    let content = simple(SettingsPage::Debug, &settings);

    assert_eq!(
        row(&content, "All Layers").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    let layer = row(&content, "Processing & Zoom");
    assert_eq!(
        layer.accessory,
        RowAccessory::Switch(SwitchState::On),
        "выбор слоёв пуст, но All включает любой слой"
    );
    assert_eq!(
        layer.intent,
        RowIntent::Inert,
        "нажатие по слою при включённом All ничего не шлёт"
    );
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "All Layers"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под слоями есть сноска");
    assert!(
        footnote.contains("Turn it off"),
        "сноска объясняет, почему слои не нажимаются: {footnote}"
    );
}

#[test]
fn turning_all_off_brings_back_the_previous_layer_rows() {
    let mut settings = AppSettings::default();
    settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::On);
    let all_on = simple(SettingsPage::Debug, &settings);
    settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::Off);
    let all_off = simple(SettingsPage::Debug, &settings);

    assert_eq!(
        row(&all_on, "Processing & Zoom").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&all_off, "Processing & Zoom").accessory,
        RowAccessory::Switch(SwitchState::Off),
        "ничего не выбирали — после выключения All слой снова выключен"
    );
}

#[test]
fn the_summary_grid_row_shows_the_value_and_opens_the_choice_page() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());
    let grid_row = row(&content, "Summary Grid");

    assert_eq!(grid_row.value.as_deref(), Some("4×4"));
    assert_eq!(grid_row.accessory, RowAccessory::Chevron);
    assert_eq!(
        grid_row.intent,
        RowIntent::Open(SettingsPage::Choice(SettingItem::DebugSummaryGrid))
    );
    assert!(SettingsPage::Choice(SettingItem::DebugSummaryGrid).exists());
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "Summary Grid"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под сеткой есть сноска");
    assert!(footnote.contains("GPU"), "сноска называет цену сетки: {footnote}");
    assert!(footnote.contains("larger"), "сноска называет рост журнала: {footnote}");
}

#[test]
fn the_grid_page_lists_the_configured_options_checks_the_current_one_and_a_tap_requests_it() {
    let mut settings = AppSettings::default();
    settings.debug.summary_grid = grid(8);
    let content = simple(SettingsPage::Choice(SettingItem::DebugSummaryGrid), &settings);

    assert_eq!(content.title, "Summary Grid");
    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["4×4", "8×8", "16×16", "32×32"]);
    assert_eq!(checked_labels(&content), ["8×8"]);
    assert_eq!(
        row(&content, "16×16").intent,
        RowIntent::Choose(SettingChange::DebugSummaryGrid(grid(16)))
    );
    assert_eq!(
        row(&content, "4×4").accessory,
        RowAccessory::Check(CheckState::Unchecked)
    );
}

#[test]
fn the_grid_options_come_from_config_data_and_an_unlisted_current_value_still_shows() {
    let config: SettingsPageConfig =
        serde_json::from_str(r#"{"summary_grid_choices":[2,4]}"#).expect("конфиг с другим списком сеток");
    assert_eq!(config.validate(), Ok(()));
    let mut settings = AppSettings::default();
    settings.debug.summary_grid = grid(16);
    let content = page_with_config(SettingsPage::Choice(SettingItem::DebugSummaryGrid), &settings, &config);

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["2×2", "4×4", "16×16"], "значение из файла не пропало с экрана");
    assert_eq!(checked_labels(&content), ["16×16"]);
}

#[test]
fn a_bad_grid_list_in_config_is_refused_with_its_reason() {
    let with = |choices: Vec<u8>| SettingsPageConfig {
        summary_grid_choices: choices,
        ..SettingsPageConfig::default()
    };
    assert_eq!(SettingsPageConfig::default().validate(), Ok(()));
    assert_eq!(
        with(vec![4, 32]).validate(),
        Ok(()),
        "32 — наибольшая допустимая сторона"
    );
    assert_eq!(
        with(vec![]).validate(),
        Err(SettingsPageConfigError::EmptySummaryGridChoices)
    );
    assert!(matches!(
        with(vec![4, 33]).validate(),
        Err(SettingsPageConfigError::SummaryGridChoice(_))
    ));
    assert!(matches!(
        with(vec![0, 4]).validate(),
        Err(SettingsPageConfigError::SummaryGridChoice(_))
    ));
    assert_eq!(
        with(vec![8, 4, 16]).validate(),
        Err(SettingsPageConfigError::SummaryGridChoicesNotIncreasing { previous: 8, next: 4 })
    );
    assert_eq!(
        with(vec![4, 4, 8]).validate(),
        Err(SettingsPageConfigError::SummaryGridChoicesNotIncreasing { previous: 4, next: 4 })
    );
    assert_eq!(
        with(vec![8, 16]).validate(),
        Err(SettingsPageConfigError::SummaryGridDefaultNotChoosable { default: 4 })
    );
}

#[test]
fn the_stabilization_row_toggles_its_own_layer_and_shows_its_own_state() {
    let off = simple(SettingsPage::Debug, &AppSettings::default());
    let layer = row(&off, "Stabilization & Gyro");
    assert_eq!(layer.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(
        layer.intent,
        RowIntent::Toggle(ToggleTarget::DebugLayer(DebugLayer::Stabilization))
    );
    assert_eq!(
        ToggleTarget::DebugLayer(DebugLayer::Stabilization).change_for(SwitchState::On),
        SettingChange::DebugLayer {
            layer: DebugLayer::Stabilization,
            switch: LayerSwitch::On
        }
    );

    // Выбран только этот слой: соседние остаются выключенными.
    let mut settings = AppSettings::default();
    settings.debug.layers = settings
        .debug
        .layers
        .with_layer(DebugLayer::Stabilization, LayerSwitch::On);
    let chosen = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&chosen, "Stabilization & Gyro").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&chosen, "Speed & Encoder").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
}

#[test]
fn the_full_warp_grid_row_sits_below_the_layers_follows_the_snapshot_and_toggles_its_own_setting() {
    let off = simple(SettingsPage::Debug, &AppSettings::default());
    let toggle = row(&off, "Full Warp Grid");
    assert_eq!(
        toggle.accessory,
        RowAccessory::Switch(SwitchState::Off),
        "по умолчанию — сводка"
    );
    assert_eq!(toggle.intent, RowIntent::Toggle(ToggleTarget::DebugWarpGrid));

    let mut settings = AppSettings::default();
    settings.debug.warp_grid = WarpGridSetting::Full;
    let on = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&on, "Full Warp Grid").accessory,
        RowAccessory::Switch(SwitchState::On)
    );

    assert_eq!(
        ToggleTarget::DebugWarpGrid.change_for(SwitchState::On),
        SettingChange::DebugWarpGrid(WarpGridSetting::Full)
    );
    assert_eq!(
        ToggleTarget::DebugWarpGrid.change_for(SwitchState::Off),
        SettingChange::DebugWarpGrid(WarpGridSetting::SummaryOnly)
    );
}

#[test]
fn the_full_warp_grid_row_stays_tappable_with_all_layers_on_and_its_footnote_names_the_layer_and_the_cost() {
    // «All Layers» делает неактивными строки слоёв, но не эту: подробность сетки от слоёв не зависит.
    let mut settings = AppSettings::default();
    settings.debug.layers = settings.debug.layers.with_all_layers(LayerSwitch::On);
    let content = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&content, "Full Warp Grid").intent,
        RowIntent::Toggle(ToggleTarget::DebugWarpGrid)
    );
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "Full Warp Grid"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под тумблером есть сноска");
    assert!(
        footnote.contains("Stabilization & Gyro"),
        "сноска говорит, что нужен слой: {footnote}"
    );
    assert!(footnote.contains("larger"), "сноска называет рост журнала: {footnote}");
    assert!(
        footnote.contains("Applies from the next recording"),
        "сноска честно говорит про следующую запись: {footnote}"
    );
}
