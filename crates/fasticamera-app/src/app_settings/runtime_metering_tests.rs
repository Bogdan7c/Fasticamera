//! Частота замера автоматики (FR39) в исполнителе и запуске настроек: изменение настройки доходит до рендера «на
//! ходу», отказ рендера повторяется, закрепление запуска (флаг приёмки) сильнее настройки, на старте рендер получает
//! действующее значение.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig};
use camera_screen::CameraActivityWish;
use render_loop::config::AutoExposureConfig;
use render_loop::ui_overlay::UiOverlayCommand;
use render_loop::viewfinder::ViewfinderCommand;
use settings_contract::{MeteringPeriod, SettingChange};

use super::runtime_video_tests::{RecordingEngine, SharedEngine, TempDirectory, open_store};
use super::startup::open_app_settings;
use super::{SettingsRuntime, SettingsWiring};
use crate::app_directory::AppDirectory;
use crate::runtime_config::RuntimeConfig;
use crate::still_plan_settings::StillPlanSettingsSource;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};

/// Рендер, записывающий все регулировки; может отказывать («рендер ещё не поднят»).
#[derive(Default)]
struct RecordingRender {
    adjustments: Mutex<Vec<RenderAdjustment>>,
    refusing: AtomicBool,
}

impl RecordingRender {
    /// Периоды из всех команд `SetStatisticsPeriod` по порядку отправки (в том числе отвергнутых).
    fn periods(&self) -> Vec<u32> {
        self.adjustments
            .lock()
            .expect("замок")
            .iter()
            .filter_map(|adjustment| match adjustment {
                RenderAdjustment::Viewfinder(ViewfinderCommand::SetStatisticsPeriod(period)) => Some(period.get()),
                _ => None,
            })
            .collect()
    }

    /// Сколько регулировок рендера, не относящихся к частоте замера.
    fn other_adjustments(&self) -> usize {
        self.adjustments
            .lock()
            .expect("замок")
            .iter()
            .filter(|adjustment| {
                !matches!(
                    adjustment,
                    RenderAdjustment::Viewfinder(ViewfinderCommand::SetStatisticsPeriod(_))
                )
            })
            .count()
    }
}

struct SharedRender(Arc<RecordingRender>);

impl RenderControl for SharedRender {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery {
        self.0.adjustments.lock().expect("замок").push(adjustment);
        if self.0.refusing.load(Ordering::Relaxed) {
            ControlDelivery::RenderUnavailable {
                reason: "рендер ещё не поднят".to_owned(),
            }
        } else {
            ControlDelivery::Delivered
        }
    }
    fn ui_overlay(&self, _command: UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
}

fn runtime_over(store: &SettingsStore, render: &Arc<RecordingRender>) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён"),
        scene_stream: None,
    };
    wiring.runtime_for_screen(
        Box::new(SharedEngine(Arc::new(RecordingEngine::default()))),
        Arc::new(SharedRender(Arc::clone(render))),
    )
}

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

fn pinned_store(path: &Path, pin: Option<u8>) -> SettingsStore {
    let config = StoreConfig {
        min_write_interval_ms: 0,
        launch_pins: LaunchPins {
            metering_period: pin.map(period),
            ..LaunchPins::default()
        },
        ..StoreConfig::default()
    };
    SettingsStore::open(path, &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store
}

#[test]
fn the_default_period_reaches_the_render_once_and_a_change_reaches_it_on_the_next_frame() {
    let directory = TempDirectory::new("metering-default");
    let store = open_store(directory.path());
    let render = Arc::new(RecordingRender::default());
    let mut runtime = runtime_over(&store, &render);

    runtime.drive(CameraActivityWish::Live);
    assert_eq!(
        render.periods(),
        [4],
        "первый кадр сообщает рендеру действующее значение"
    );
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(render.periods(), [4], "принятое повторно не шлётся");

    let others_before = render.other_adjustments();
    runtime.apply_change(SettingChange::MeteringPeriod(period(1)));
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(render.periods(), [4, 1], "смена настройки дошла до рендера «на ходу»");
    assert_eq!(
        render.other_adjustments(),
        others_before,
        "соседние настройки рендера не тронуты"
    );
    runtime.apply_change(SettingChange::MeteringPeriod(period(15)));
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(render.periods(), [4, 1, 15]);
    assert_eq!(runtime.counters().metering_period.accepted, 3);
}

#[test]
fn a_refusing_render_is_retried_every_frame_until_it_accepts_and_then_goes_quiet() {
    let directory = TempDirectory::new("metering-retry");
    let store = open_store(directory.path());
    let render = Arc::new(RecordingRender::default());
    let mut runtime = runtime_over(&store, &render);
    runtime.apply_change(SettingChange::MeteringPeriod(period(2)));

    render.refusing.store(true, Ordering::Relaxed);
    runtime.drive(CameraActivityWish::Live);
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(render.periods(), [2, 2], "отказ — повтор на каждом кадре");
    assert_eq!(runtime.counters().metering_period.accepted, 0);
    assert_eq!(runtime.counters().metering_period.unavailable, 2);

    render.refusing.store(false, Ordering::Relaxed);
    runtime.drive(CameraActivityWish::Live);
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(render.periods(), [2, 2, 2], "принято — тишина");
    assert_eq!(runtime.counters().metering_period.accepted, 1);
}

#[test]
fn a_launch_pin_beats_the_settings_value_on_every_frame_and_the_chosen_value_stays_in_the_store() {
    let directory = TempDirectory::new("metering-pin");
    let store = pinned_store(directory.path(), Some(1));
    let render = Arc::new(RecordingRender::default());
    let mut runtime = runtime_over(&store, &render);

    runtime.drive(CameraActivityWish::Live);
    assert_eq!(
        render.periods(),
        [1],
        "рендер получил закреплённое значение, умолчание 4 не отправлялось"
    );

    // Человек меняет настройку на экране: закрепление запуска остаётся сильнее, рендеру новых команд нет.
    runtime.apply_change(SettingChange::MeteringPeriod(period(9)));
    runtime.drive(CameraActivityWish::Live);
    assert_eq!(render.periods(), [1]);
    assert_eq!(
        store.snapshot().settings.advanced.metering_period,
        period(9),
        "выбор человека лежит в хранилище как был"
    );

    // Новый экран при живом закреплении начинает с «неизвестно» и снова сообщает то же закреплённое значение.
    let second_render = Arc::new(RecordingRender::default());
    let mut second = runtime_over(&store, &second_render);
    second.drive(CameraActivityWish::Live);
    assert_eq!(second_render.periods(), [1]);
}

fn app_directory(label: &str) -> (AppDirectory, TempDirectory) {
    let directory = TempDirectory::new(label);
    let app = AppDirectory::new(directory.path().to_string_lossy().into_owned()).expect("папка годится");
    (app, directory)
}

fn config_of(app_config: &str) -> RuntimeConfig {
    RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","camera":{{"white_memory":{{"mode":"none"}}}},"app_config":{app_config}}}"#
    ))
    .expect("конфиг верен")
}

fn startup_period(directory: &AppDirectory, config: &RuntimeConfig) -> u32 {
    open_app_settings(directory, config)
        .expect("настройки открыты")
        .config
        .render()
        .viewfinder
        .auto_exposure
        .statistics_every_n_frames
}

#[test]
fn the_render_starts_with_the_settings_value_unless_the_launch_pins_another() {
    let (directory, folder) = app_directory("metering-startup");
    std::fs::write(
        folder.path().join("settings.json"),
        br#"{"schema_version":1,"settings":{"advanced":{"metering_period":9}},"imported":{"legacy_white":true}}"#,
    )
    .expect("settings.json записан");

    assert_eq!(
        startup_period(&directory, &config_of(r#"{"mode":"file"}"#)),
        9,
        "выбор человека из файла ложится на конфиг рендера"
    );
    assert_eq!(
        startup_period(
            &directory,
            &config_of(r#"{"mode":"file","launch_pins":{"metering_period":1}}"#)
        ),
        1,
        "закрепление запуска сильнее файла"
    );
    // Приёмка на телефоне: `settings_memory none` — настройки по умолчанию, флаг не должен быть затёрт ими.
    assert_eq!(
        startup_period(
            &directory,
            &config_of(r#"{"mode":"in_memory","launch_pins":{"metering_period":15}}"#)
        ),
        15
    );
    assert_eq!(
        startup_period(&directory, &config_of(r#"{"mode":"in_memory"}"#)),
        4,
        "без закрепления в памяти действует умолчание настроек"
    );
}

#[test]
fn the_settings_default_equals_the_render_config_default_and_the_pin_leaves_the_files_alone() {
    // Умолчание живёт в двух crate-ах (словарь настроек и конфиг рендера): расхождение сменило бы поведение молча.
    assert_eq!(
        u32::from(MeteringPeriod::DEFAULT.every_n_frames()),
        AutoExposureConfig::default().statistics_every_n_frames
    );
    let (directory, folder) = app_directory("metering-pin-file");
    let before = std::fs::read_dir(folder.path()).expect("папка").count();
    let started = open_app_settings(
        &directory,
        &config_of(r#"{"mode":"file","launch_pins":{"metering_period":1}}"#),
    )
    .expect("настройки открыты");
    assert_eq!(
        started.snapshot.settings.advanced.metering_period,
        MeteringPeriod::DEFAULT,
        "снимок хранит выбор человека, закрепление в него не попадает"
    );
    assert_eq!(
        std::fs::read_dir(folder.path()).expect("папка").count(),
        before,
        "закрепление запуска не создаёт и не меняет файлов настроек"
    );
}

#[test]
fn an_out_of_range_pin_is_refused_when_the_config_is_read() {
    for bad in [0, 16] {
        let error = RuntimeConfig::from_json(&format!(
            r#"{{"build_type":"debug","log_filter":"info","app_config":{{"launch_pins":{{"metering_period":{bad}}}}}}}"#
        ))
        .expect_err("недопустимое закрепление отвергает запуск");
        assert!(error.to_string().contains("период замера"), "{bad}: {error}");
    }
}
