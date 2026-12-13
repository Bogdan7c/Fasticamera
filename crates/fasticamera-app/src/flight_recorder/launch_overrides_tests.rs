//! Переопределения слоёв и сетки конфигом запуска (E16): агент на телефоне идёт с `settings_memory none`, и это
//! единственный путь задать слои без нажатий. Проверяем путь целиком: JSON запуска → желаемое состояние журнала →
//! то, что видят системы через приёмник.

use frame_journal::{JournalDesired, JournalLayer, LayerSet, WarpGridDetail};
use settings_contract::{
    DebugLayer, DebugSettings, FlightRecorderSwitch, LayerSwitch, SummaryGridSetting, WarpGridSetting,
};

use super::launch::FlightRecorderSection;
use super::service_wiring::FlightRecorder;
use super::test_support::{IDLE_TIMEOUT, TempDirectory, test_identity};
use crate::runtime_config::RuntimeConfig;

/// Настройки владельца: журнал включён, слои и сетка — как заданы.
fn owner_settings(all_layers: LayerSwitch, zoom: LayerSwitch, grid_side: u8) -> DebugSettings {
    let mut settings = DebugSettings::default().with_recorder(FlightRecorderSwitch::On);
    settings.layers = settings
        .layers
        .with_layer(DebugLayer::ProcessingZoom, zoom)
        .with_all_layers(all_layers);
    settings.summary_grid = SummaryGridSetting::try_from(grid_side).expect("допустимая сторона");
    settings
}

fn desired_of(section_json: &str, settings: DebugSettings) -> JournalDesired {
    serde_json::from_str::<FlightRecorderSection>(section_json)
        .expect("JSON секции разобран")
        .validate()
        .expect("секция верна")
        .desired_for(settings)
}

fn zoom_set() -> LayerSet {
    LayerSet::empty().with(JournalLayer::ProcessingZoom)
}

#[test]
fn without_launch_overrides_layers_and_grid_come_from_the_settings() {
    let off = owner_settings(LayerSwitch::Off, LayerSwitch::Off, 4);
    let desired = desired_of("{}", off);
    assert!(desired.enabled);
    assert!(desired.layers.is_empty());
    assert_eq!(desired.summary_grid.columns().get(), 4);

    let chosen = owner_settings(LayerSwitch::Off, LayerSwitch::On, 8);
    let desired = desired_of("{}", chosen);
    assert_eq!(desired.layers, zoom_set());
    assert_eq!(desired.summary_grid.columns().get(), 8);
    assert_eq!(desired.summary_grid.rows().get(), 8);

    let all = owner_settings(LayerSwitch::On, LayerSwitch::Off, 16);
    assert_eq!(desired_of("{}", all).layers, LayerSet::all());
}

#[test]
fn launch_layers_beat_the_settings_in_every_form() {
    let settings = owner_settings(LayerSwitch::Off, LayerSwitch::Off, 4);
    assert_eq!(desired_of(r#"{"layers":"all"}"#, settings).layers, LayerSet::all());
    assert_eq!(
        desired_of(r#"{"layers":["processing_zoom"]}"#, settings).layers,
        zoom_set()
    );

    // Слой «Скорость и кодер» — по имени, отдельно и вместе с соседним; «all» включает оба.
    let speed_only = LayerSet::empty().with(JournalLayer::SpeedEncoder);
    assert_eq!(
        desired_of(r#"{"layers":["speed_encoder"]}"#, settings).layers,
        speed_only
    );
    assert_eq!(
        desired_of(r#"{"layers":["processing_zoom","speed_encoder"]}"#, settings).layers,
        zoom_set().with(JournalLayer::SpeedEncoder)
    );
    assert_eq!(
        desired_of(r#"{"layers":"all"}"#, settings).layers,
        zoom_set()
            .with(JournalLayer::SpeedEncoder)
            .with(JournalLayer::Stabilization)
            .with(JournalLayer::Denoise)
            .with(JournalLayer::Exposure)
            .with(JournalLayer::White)
            .with(JournalLayer::Focus),
        "«all» включает все семь продуктовых слоёв"
    );

    // «none» сильнее даже включённого владельцем «All Layers».
    let all_on = owner_settings(LayerSwitch::On, LayerSwitch::On, 4);
    assert!(desired_of(r#"{"layers":"none"}"#, all_on).layers.is_empty());
    assert!(desired_of(r#"{"layers":[]}"#, all_on).layers.is_empty());
}

#[test]
fn the_launch_grid_beats_the_settings_and_leaves_the_layers_alone() {
    let settings = owner_settings(LayerSwitch::Off, LayerSwitch::On, 4);
    let desired = desired_of(r#"{"summary_grid_side":16}"#, settings);
    assert_eq!(desired.summary_grid.columns().get(), 16);
    assert_eq!(desired.summary_grid.rows().get(), 16);
    assert_eq!(
        desired.layers,
        zoom_set(),
        "слои остались из настроек: переопределения независимы"
    );

    let layers_only = desired_of(
        r#"{"layers":"all"}"#,
        owner_settings(LayerSwitch::Off, LayerSwitch::Off, 8),
    );
    assert_eq!(
        layers_only.summary_grid.columns().get(),
        8,
        "сетка осталась из настроек"
    );
}

#[test]
fn a_disabled_journal_stays_disabled_whatever_the_launch_layers_say() {
    let off = DebugSettings::default();
    let desired = desired_of(r#"{"layers":"all","summary_grid_side":8}"#, off);
    assert_eq!(desired, JournalDesired::disabled());

    let forced_off = desired_of(
        r#"{"launch_override":"off","layers":"all"}"#,
        owner_settings(LayerSwitch::On, LayerSwitch::On, 4),
    );
    assert_eq!(forced_off, JournalDesired::disabled());
}

/// Путь агента целиком: JSON конфига запуска, как его строит Kotlin -> служба журнала -> приёмник, который видят
/// рендер и поток кадров. Настройки владельца — умолчания (`settings_memory none`), слои и сетку дал только запуск.
#[test]
fn the_launch_json_alone_turns_on_the_layers_and_the_grid_for_the_systems() {
    let directory = TempDirectory::new("launch-layers");
    let json = format!(
        r#"{{"build_type":"debug","log_filter":"info","flight_recorder":{{"directory":{},"launch_override":"on","layers":["processing_zoom"],"summary_grid_side":8}}}}"#,
        serde_json::to_string(&directory.path().to_string_lossy()).expect("путь в JSON"),
    );
    let config = RuntimeConfig::from_json(&json).expect("конфиг запуска верен");
    let recorder = FlightRecorder::start(config.flight_recorder(), test_identity());
    let link = recorder.link().clone();
    assert!(
        !link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "до первой просьбы настроек слой выключен"
    );

    // Приложение шлёт журналу настройки владельца; у него всё по умолчанию.
    link.post_debug_settings(DebugSettings::default());
    assert!(link.wait_until_idle(IDLE_TIMEOUT));

    assert!(link.sink().is_base_active(), "журнал включён запуском");
    assert!(
        link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "слой включён конфигом запуска, а не настройками"
    );
    assert_eq!(link.sink().summary_grid().columns().get(), 8);
    assert_eq!(link.sink().summary_grid().rows().get(), 8);
}

#[test]
fn the_settings_alone_turn_on_the_layers_and_the_grid_for_the_systems() {
    let directory = TempDirectory::new("settings-layers");
    let section = FlightRecorderSection {
        directory: Some(directory.path().to_string_lossy().into_owned()),
        ..FlightRecorderSection::default()
    };
    let recorder = FlightRecorder::start(&section.validate().expect("секция верна"), test_identity());
    let link = recorder.link().clone();

    link.post_debug_settings(owner_settings(LayerSwitch::On, LayerSwitch::Off, 16));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));

    assert!(link.sink().is_base_active());
    assert!(
        link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "All Layers включил слой, который владелец не выбирал"
    );
    assert_eq!(link.sink().summary_grid().columns().get(), 16);
}

/// Слой «Скорость и кодер» из конфига запуска доходит до систем через приёмник один, без соседнего слоя.
#[test]
fn the_launch_json_turns_on_only_the_speed_encoder_layer_for_the_systems() {
    let directory = TempDirectory::new("launch-speed-encoder");
    let json = format!(
        r#"{{"build_type":"debug","log_filter":"info","flight_recorder":{{"directory":{},"launch_override":"on","layers":["speed_encoder"]}}}}"#,
        serde_json::to_string(&directory.path().to_string_lossy()).expect("путь в JSON"),
    );
    let config = RuntimeConfig::from_json(&json).expect("конфиг запуска верен");
    let recorder = FlightRecorder::start(config.flight_recorder(), test_identity());
    let link = recorder.link().clone();

    link.post_debug_settings(DebugSettings::default());
    assert!(link.wait_until_idle(IDLE_TIMEOUT));

    assert!(link.sink().is_layer_active(JournalLayer::SpeedEncoder));
    assert!(
        !link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "названный в конфиге запуска слой один: соседний выключен"
    );
}

/// Настройки владельца: журнал включён, слои — по умолчанию, подробность сетки искажения — как задана.
fn owner_settings_with_warp_grid(warp_grid: WarpGridSetting) -> DebugSettings {
    let mut settings = DebugSettings::default().with_recorder(FlightRecorderSwitch::On);
    settings.warp_grid = warp_grid;
    settings
}

#[test]
fn the_warp_grid_comes_from_the_settings_and_never_turns_a_layer_on_by_itself() {
    let summary = desired_of("{}", owner_settings_with_warp_grid(WarpGridSetting::SummaryOnly));
    assert_eq!(summary.warp_grid, WarpGridDetail::SummaryOnly);

    let full = desired_of("{}", owner_settings_with_warp_grid(WarpGridSetting::Full));
    assert_eq!(full.warp_grid, WarpGridDetail::Full);
    assert!(
        full.layers.is_empty(),
        "полная сетка включена, а слоя «Stabilization & Gyro» нет: слой сам не включился"
    );
}

#[test]
fn the_launch_warp_grid_beats_the_setting_in_both_directions_and_leaves_layers_and_grid_alone() {
    let owner_full = owner_settings_with_warp_grid(WarpGridSetting::Full);
    assert_eq!(
        desired_of(r#"{"warp_grid":"summary_only"}"#, owner_full).warp_grid,
        WarpGridDetail::SummaryOnly,
        "запуск выключил то, что владелец включил"
    );
    let owner_summary = owner_settings_with_warp_grid(WarpGridSetting::SummaryOnly);
    let forced_full = desired_of(r#"{"warp_grid":"full"}"#, owner_summary);
    assert_eq!(
        forced_full.warp_grid,
        WarpGridDetail::Full,
        "запуск включил полную сетку"
    );
    assert!(forced_full.layers.is_empty(), "слои остались из настроек");
    assert_eq!(
        forced_full.summary_grid.columns().get(),
        4,
        "сетка зон осталась из настроек"
    );

    // Остальные переопределения подробность не трогают.
    let layers_only = desired_of(r#"{"layers":"all","summary_grid_side":8}"#, owner_full);
    assert_eq!(
        layers_only.warp_grid,
        WarpGridDetail::Full,
        "подробность осталась из настроек"
    );
}

#[test]
fn a_disabled_journal_stays_disabled_whatever_the_launch_warp_grid_says() {
    let desired = desired_of(r#"{"warp_grid":"full"}"#, DebugSettings::default());
    assert_eq!(desired, JournalDesired::disabled());
}

#[test]
fn the_stabilization_layer_is_named_in_the_launch_json_and_all_includes_it() {
    let settings = owner_settings(LayerSwitch::Off, LayerSwitch::Off, 4);
    assert_eq!(
        desired_of(r#"{"layers":["stabilization"]}"#, settings).layers,
        LayerSet::empty().with(JournalLayer::Stabilization),
        "имя слоя из конфига запуска разобрано, соседние слои не включились"
    );
    assert!(
        desired_of(r#"{"layers":"all"}"#, settings)
            .layers
            .contains(JournalLayer::Stabilization)
    );
}

#[test]
fn the_denoise_layer_is_named_in_the_launch_json_and_all_includes_it() {
    let settings = owner_settings(LayerSwitch::Off, LayerSwitch::Off, 4);
    assert_eq!(
        desired_of(r#"{"layers":["denoise"]}"#, settings).layers,
        LayerSet::empty().with(JournalLayer::Denoise),
        "имя слоя из конфига запуска разобрано, соседние слои не включились"
    );
    assert!(
        desired_of(r#"{"layers":"all"}"#, settings)
            .layers
            .contains(JournalLayer::Denoise)
    );
}

/// Путь агента целиком: JSON запуска (слой по имени + полная сетка) -> служба журнала -> приёмник, который видит
/// стабилизатор в потоке рендера. Настройки владельца — умолчания (`settings_memory none`).
#[test]
fn the_launch_json_alone_turns_on_the_stabilization_layer_and_the_full_warp_grid_for_the_systems() {
    let directory = TempDirectory::new("launch-stabilization");
    let json = format!(
        r#"{{"build_type":"debug","log_filter":"info","flight_recorder":{{"directory":{},"launch_override":"on","layers":["stabilization"],"warp_grid":"full"}}}}"#,
        serde_json::to_string(&directory.path().to_string_lossy()).expect("путь в JSON"),
    );
    let config = RuntimeConfig::from_json(&json).expect("конфиг запуска верен");
    let recorder = FlightRecorder::start(config.flight_recorder(), test_identity());
    let link = recorder.link().clone();
    assert!(
        !link.sink().wants_full_warp_grid(),
        "до первой просьбы настроек полной сетки не просят"
    );

    link.post_debug_settings(DebugSettings::default());
    assert!(link.wait_until_idle(IDLE_TIMEOUT));

    assert!(link.sink().is_layer_active(JournalLayer::Stabilization));
    assert!(
        !link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "названный слой один: соседний выключен"
    );
    assert!(
        link.sink().wants_full_warp_grid(),
        "полная сетка запрошена запуском и доходит до приёмника вместе со слоем"
    );
}

/// Полная сетка без слоя «Stabilization & Gyro» до продюсера не доходит: журнал сам игнорирует её (E13).
#[test]
fn the_full_warp_grid_without_the_stabilization_layer_is_not_wanted_by_the_systems() {
    let directory = TempDirectory::new("settings-warp-grid-no-layer");
    let section = FlightRecorderSection {
        directory: Some(directory.path().to_string_lossy().into_owned()),
        ..FlightRecorderSection::default()
    };
    let recorder = FlightRecorder::start(&section.validate().expect("секция верна"), test_identity());
    let link = recorder.link().clone();

    link.post_debug_settings(owner_settings_with_warp_grid(WarpGridSetting::Full));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));

    assert!(link.sink().is_base_active());
    assert!(!link.sink().is_layer_active(JournalLayer::Stabilization));
    assert!(
        !link.sink().wants_full_warp_grid(),
        "слоя нет — полная сетка продюсеру не нужна"
    );

    let mut with_layer = owner_settings_with_warp_grid(WarpGridSetting::Full);
    with_layer.layers = with_layer.layers.with_layer(DebugLayer::Stabilization, LayerSwitch::On);
    link.post_debug_settings(with_layer);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(link.sink().wants_full_warp_grid(), "слой включили — сетка нужна");
}
