//! Тумблер Flight Recorder в исполнителе настроек: желаемое состояние доходит до журнала через управляющий поток,
//! а запрос очистки не ждёт диск на потоке экрана.

use std::sync::Arc;

use camera_screen::CameraActivityWish;
use frame_journal::JournalLayer;
use settings_contract::{DebugLayer, FlightRecorderSwitch, LayerSwitch, SettingChange, SummaryGridSetting};

use super::runtime_video_tests::{AcceptingRender, RecordingEngine, SharedEngine, TempDirectory, open_store};
use super::{SettingsRuntime, SettingsWiring};
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, start_recorder};
use crate::flight_recorder::{FlightRecorderLink, PostOutcome};
use crate::still_plan_settings::StillPlanSettingsSource;

fn runtime_over(store: &app_config::SettingsStore, link: &FlightRecorderLink) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: link.clone(),
        scene_stream: None,
    };
    wiring.runtime_for_screen(
        Box::new(SharedEngine(Arc::new(RecordingEngine::default()))),
        Arc::new(AcceptingRender),
    )
}

#[test]
fn the_toggle_reaches_the_journal_service_and_follows_every_change_made_on_the_screen() {
    let settings_dir = TempDirectory::new("fr-settings");
    let journal_dir = TempDirectory::new("fr-journal");
    let store = open_store(settings_dir.path());
    let recorder = start_recorder(journal_dir.path(), None);
    let link = recorder.link().clone();
    let mut runtime = runtime_over(&store, &link);

    runtime.drive(CameraActivityWish::Live);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(!link.sink().is_base_active(), "умолчание — журнал выключен");

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    runtime.drive(CameraActivityWish::Live);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(link.sink().is_base_active(), "тумблер включён — журнал включился");

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::Off));
    runtime.drive(CameraActivityWish::Live);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(!link.sink().is_base_active(), "тумблер выключен — журнал выключился");
}

#[test]
fn a_new_screen_resends_the_current_toggle_so_a_restart_keeps_the_journal_on() {
    let settings_dir = TempDirectory::new("fr-restart-settings");
    let journal_dir = TempDirectory::new("fr-restart-journal");
    let store = open_store(settings_dir.path());
    store.apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    let recorder = start_recorder(journal_dir.path(), None);
    let link = recorder.link().clone();

    // Свежий исполнитель (новый экран) знает «неизвестно» и на первом кадре сообщает журналу значение из файла.
    runtime_over(&store, &link).drive(CameraActivityWish::Live);

    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(link.sink().is_base_active());
}

#[test]
fn launch_override_off_keeps_the_journal_off_even_with_the_toggle_on() {
    let settings_dir = TempDirectory::new("fr-override-settings");
    let journal_dir = TempDirectory::new("fr-override-journal");
    let store = open_store(settings_dir.path());
    store.apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    let recorder = start_recorder(journal_dir.path(), Some("off"));
    let link = recorder.link().clone();

    runtime_over(&store, &link).drive(CameraActivityWish::Live);

    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(
        !link.sink().is_base_active(),
        "переопределение запуска сильнее настройки"
    );
    assert!(
        store.snapshot().settings.debug.flight_recorder.is_on(),
        "а сама настройка в файле не тронута: переопределение живёт один запуск"
    );
}

#[test]
fn an_unavailable_journal_leaves_the_toggle_in_place_and_the_screen_working() {
    let settings_dir = TempDirectory::new("fr-unavailable-settings");
    let store = open_store(settings_dir.path());
    let link = FlightRecorderLink::unavailable("нет каталога");
    let mut runtime = runtime_over(&store, &link);

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    let actions = runtime.drive(CameraActivityWish::Live);

    assert!(!actions.is_empty(), "экран получил факты настроек, как всегда");
    assert!(
        store.snapshot().settings.debug.flight_recorder.is_on(),
        "тумблер остаётся включённым"
    );
    assert_eq!(runtime.clear_flight_recorder_journals(), PostOutcome::Unavailable);
}

#[test]
fn layers_and_grid_chosen_on_the_screen_reach_the_journal_and_follow_every_change() {
    let settings_dir = TempDirectory::new("fr-layers-settings");
    let journal_dir = TempDirectory::new("fr-layers-journal");
    let store = open_store(settings_dir.path());
    let recorder = start_recorder(journal_dir.path(), None);
    let link = recorder.link().clone();
    let mut runtime = runtime_over(&store, &link);
    let settle = |runtime: &mut SettingsRuntime| {
        runtime.drive(CameraActivityWish::Live);
        assert!(link.wait_until_idle(IDLE_TIMEOUT));
    };

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    settle(&mut runtime);
    assert!(link.sink().is_base_active());
    assert!(
        !link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "по умолчанию слои выключены (FR23): пишется только основа"
    );
    assert_eq!(link.sink().summary_grid().columns().get(), 4, "сетка по умолчанию 4×4");

    runtime.apply_change(SettingChange::DebugLayer {
        layer: DebugLayer::ProcessingZoom,
        switch: LayerSwitch::On,
    });
    runtime.apply_change(SettingChange::DebugSummaryGrid(
        SummaryGridSetting::try_from(8).expect("8 допустимо"),
    ));
    settle(&mut runtime);
    assert!(
        link.sink().is_layer_active(JournalLayer::ProcessingZoom),
        "тумблер слоя дошёл до журнала"
    );
    assert_eq!(
        link.sink().summary_grid().columns().get(),
        8,
        "выбор сетки дошёл до журнала"
    );

    assert!(
        !link.sink().is_layer_active(JournalLayer::SpeedEncoder),
        "слой «Speed & Encoder» не выбирали: он выключен, пока зум включён"
    );
    runtime.apply_change(SettingChange::DebugLayer {
        layer: DebugLayer::SpeedEncoder,
        switch: LayerSwitch::On,
    });
    settle(&mut runtime);
    assert!(
        link.sink().is_layer_active(JournalLayer::SpeedEncoder),
        "тумблер «Speed & Encoder» дошёл до журнала"
    );
    runtime.apply_change(SettingChange::DebugLayer {
        layer: DebugLayer::SpeedEncoder,
        switch: LayerSwitch::Off,
    });

    runtime.apply_change(SettingChange::DebugLayer {
        layer: DebugLayer::ProcessingZoom,
        switch: LayerSwitch::Off,
    });
    runtime.apply_change(SettingChange::DebugAllLayers(LayerSwitch::On));
    settle(&mut runtime);
    assert!(
        link.sink().is_layer_active(JournalLayer::ProcessingZoom)
            && link.sink().is_layer_active(JournalLayer::SpeedEncoder),
        "All Layers включает оба слоя, даже когда выбор слоёв пуст"
    );

    runtime.apply_change(SettingChange::DebugAllLayers(LayerSwitch::Off));
    settle(&mut runtime);
    assert!(
        !link.sink().is_layer_active(JournalLayer::ProcessingZoom)
            && !link.sink().is_layer_active(JournalLayer::SpeedEncoder),
        "выключили All Layers — слои выключились вслед за пустым выбором"
    );
}

#[test]
fn the_denoise_layer_and_the_32_grid_chosen_on_the_screen_reach_the_journal() {
    let settings_dir = TempDirectory::new("fr-denoise-settings");
    let journal_dir = TempDirectory::new("fr-denoise-journal");
    let store = open_store(settings_dir.path());
    let recorder = start_recorder(journal_dir.path(), None);
    let link = recorder.link().clone();
    let mut runtime = runtime_over(&store, &link);
    let settle = |runtime: &mut SettingsRuntime| {
        runtime.drive(CameraActivityWish::Live);
        assert!(link.wait_until_idle(IDLE_TIMEOUT));
    };

    runtime.apply_change(SettingChange::FlightRecorder(FlightRecorderSwitch::On));
    settle(&mut runtime);
    assert!(
        !link.sink().is_layer_active(JournalLayer::Denoise),
        "по умолчанию слой выключен (FR23)"
    );

    runtime.apply_change(SettingChange::DebugLayer {
        layer: DebugLayer::Denoise,
        switch: LayerSwitch::On,
    });
    runtime.apply_change(SettingChange::DebugSummaryGrid(
        SummaryGridSetting::try_from(32).expect("32 допустимо"),
    ));
    settle(&mut runtime);
    assert!(
        link.sink().is_layer_active(JournalLayer::Denoise),
        "тумблер слоя «Denoise & Motion» дошёл до журнала"
    );
    assert!(
        !link.sink().is_layer_active(JournalLayer::Stabilization),
        "соседний слой не включился"
    );
    assert_eq!(
        (
            link.sink().summary_grid().columns().get(),
            link.sink().summary_grid().rows().get()
        ),
        (32, 32),
        "выбор сетки 32×32 дошёл до журнала целиком, а не урезан"
    );
}
