//! Фронт в записи 50 к/с (видео 11): движок проверяет возможности камеры. Заявлен точный
//! `[25, 25]` — сессия идёт на 25 (кодер ровно удваивает кадры); не заявлен — прежний откат на
//! запасные 30 с неровными дублями, и он посчитан в счётчиках. 24 к/с фронт тянет без отката.

use camera_contract::capabilities::{CameraDescriptor, FpsRange};
use camera_contract::fixtures::{front_camera, oneplus11_visible_cameras};
use camera_contract::ids::LensRole;

use super::*;
use crate::backend::{ConfigureFailure, UnsupportedStream};

fn not_achievable(fps: u32) -> ConfigureFailure {
    ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable {
        requested: TargetFrameRate::new(fps).expect("валидная частота"),
    })
}

/// Каталог OnePlus 11, у фронта заменён список диапазонов автоэкспозиции.
fn catalog_with_front_ranges(ranges: Vec<FpsRange>) -> Vec<CameraDescriptor> {
    let front_id = front_camera().id;
    oneplus11_visible_cameras()
        .into_iter()
        .map(|mut descriptor| {
            if descriptor.id == front_id {
                descriptor.capabilities.ae_fps_ranges = ranges.clone();
            }
            descriptor
        })
        .collect()
}

/// Стенд с заданным каталогом, открыт фронт; команда `Configure` и запуск — на тесте.
fn rig_on_front(cameras: Vec<CameraDescriptor>) -> Rig {
    let fake = FakeBackendControl::new();
    fake.set_cameras(cameras);
    let mut rig = Rig::over_fake(CameraEngineConfig::default(), AppPresence::Foreground, fake);
    rig.engine.load_catalog(rig.now);
    rig.settle();
    assert_eq!(
        rig.send(CameraCommand::Open {
            target: CameraTarget::Role(LensRole::Front),
        }),
        CommandOutcome::Accepted
    );
    rig.fresh_events();
    rig.fake.take_calls();
    rig
}

fn configure_and_stream(rig: &mut Rig, fps: u32) {
    rig.send(CameraCommand::Configure {
        mode: mode_raw10_4x3_at(fps),
    });
    rig.send(CameraCommand::StartStreaming {
        intent: CaptureIntent::Preview,
    });
}

/// Частоты всех попыток настройки сессии по порядку.
fn configure_attempts(rig: &Rig) -> Vec<u32> {
    rig.fake
        .take_calls()
        .into_iter()
        .filter_map(|call| match call {
            BackendCall::ConfigureSession { stream, .. } => Some(stream.frame_rate.frames_per_second()),
            _ => None,
        })
        .collect()
}

fn configured_fps(rig: &Rig) -> u32 {
    rig.engine
        .status()
        .configured
        .expect("сессия живая")
        .stream
        .frame_rate
        .frames_per_second()
}

fn uneven_fallbacks(rig: &Rig) -> u64 {
    rig.engine.status().counters.front_uneven_frame_rate_fallbacks
}

#[test]
fn front_rejecting_50_streams_at_advertised_25() {
    let exact_25 = FpsRange { min: 25, max: 25 };
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![
        FpsRange { min: 15, max: 30 },
        exact_25,
        FpsRange { min: 30, max: 30 },
    ]));
    rig.fake.push_configure_failure(not_achievable(50));
    configure_and_stream(&mut rig, 50);

    assert_eq!(
        configure_attempts(&rig),
        vec![50, 25],
        "запрошенные 50 и ровная половина"
    );
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(configured_fps(&rig), 25);
    assert!(rig.fresh_events().iter().any(|event| matches!(event,
        CameraEvent::StreamDegraded { requested, fallback, .. }
            if requested.frame_rate.frames_per_second() == 50 && fallback.frame_rate.frames_per_second() == 25)));
    assert_eq!(uneven_fallbacks(&rig), 0, "ровная половина — не неровный откат");
}

#[test]
fn front_without_exact_25_falls_back_to_configured_30_and_counts_it() {
    // Как у настоящего фронта OnePlus 11: [15, 30] и [30, 30], точного [25, 25] нет.
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![
        FpsRange { min: 15, max: 30 },
        FpsRange { min: 30, max: 30 },
    ]));
    rig.fake.push_configure_failure(not_achievable(50));
    configure_and_stream(&mut rig, 50);

    assert_eq!(configure_attempts(&rig), vec![50, 30]);
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(configured_fps(&rig), 30);
    assert_eq!(uneven_fallbacks(&rig), 1, "неровный откат фронта посчитан");
}

#[test]
fn front_at_60_still_gets_30_without_counting() {
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![
        FpsRange { min: 15, max: 30 },
        FpsRange { min: 30, max: 30 },
    ]));
    rig.fake.push_configure_failure(not_achievable(60));
    configure_and_stream(&mut rig, 60);

    assert_eq!(configure_attempts(&rig), vec![60, 30]);
    assert_eq!(configured_fps(&rig), 30);
    assert_eq!(uneven_fallbacks(&rig), 0, "60 -> 30 — ровные дубли");
}

#[test]
fn front_at_24_streams_at_24_without_any_fallback() {
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![FpsRange { min: 12, max: 12 }]));
    configure_and_stream(&mut rig, 24);

    assert_eq!(configure_attempts(&rig), vec![24], "одна настройка, без отката");
    assert_eq!(rig.state_name(), "streaming");
    assert_eq!(configured_fps(&rig), 24);
    assert!(
        !rig.fresh_events()
            .iter()
            .any(|event| matches!(event, CameraEvent::StreamDegraded { .. }))
    );
    assert_eq!(uneven_fallbacks(&rig), 0);
}

/// Сколько раз за запуск движок сообщил об откате частоты.
fn degraded_events(events: &[CameraEvent]) -> Vec<(u32, u32)> {
    events
        .iter()
        .filter_map(|event| match event {
            CameraEvent::StreamDegraded {
                requested, fallback, ..
            } => Some((
                requested.frame_rate.frames_per_second(),
                fallback.frame_rate.frames_per_second(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn advertised_25_rejected_at_configure_falls_back_once_to_30_and_counts_it() {
    // F1: `[25, 25]` в каталоге есть, но HAL на настройке 25 не принял. Раньше это обрывало запись отказом.
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![
        FpsRange { min: 15, max: 30 },
        FpsRange { min: 25, max: 25 },
        FpsRange { min: 30, max: 30 },
    ]));
    rig.fake.push_configure_failure(not_achievable(50));
    rig.fake.push_configure_failure(not_achievable(25));
    configure_and_stream(&mut rig, 50);

    assert_eq!(
        configure_attempts(&rig),
        vec![50, 25, 30],
        "50, заявленная половина, запасные 30"
    );
    assert_eq!(rig.state_name(), "streaming", "запись не оборвана отказом");
    assert_eq!(configured_fps(&rig), 30);
    assert_eq!(
        degraded_events(&rig.fresh_events()),
        vec![(50, 25), (25, 30)],
        "оба отката названы событием"
    );
    assert_eq!(
        uneven_fallbacks(&rig),
        1,
        "откат 25 -> 30 даёт неровные дубли и посчитан"
    );
    // Потолок камеры перезаписан запасной частотой: новый запрос 50 сразу идёт на 30, без повторных проб.
    rig.send(CameraCommand::StopStreaming);
    rig.send(CameraCommand::Configure {
        mode: mode_raw10_4x3_at(50),
    });
    rig.send(CameraCommand::StartStreaming {
        intent: CaptureIntent::Preview,
    });
    assert_eq!(configured_fps(&rig), 30);
}

#[test]
fn rejected_even_half_and_rejected_fallback_stop_after_three_attempts_without_looping() {
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![
        FpsRange { min: 25, max: 25 },
        FpsRange { min: 30, max: 30 },
    ]));
    rig.fake.push_configure_failure(not_achievable(50));
    rig.fake.push_configure_failure(not_achievable(25));
    rig.fake.push_configure_failure(not_achievable(30));
    configure_and_stream(&mut rig, 50);

    assert_eq!(
        configure_attempts(&rig),
        vec![50, 25, 30],
        "после отказа на 30 повторов нет"
    );
    assert!(
        rig.fresh_events()
            .iter()
            .any(|event| matches!(event, CameraEvent::StreamConfigurationFailed { .. })),
        "в итоге обычный отказ, а не бесконечные попытки"
    );
    assert_ne!(rig.state_name(), "streaming");
}

#[test]
fn rejected_even_half_equal_to_the_configured_fallback_is_not_retried() {
    // 60 -> заявленная половина 30 не принята; запасная тоже 30: повторять ту же частоту бессмысленно.
    let mut rig = rig_on_front(catalog_with_front_ranges(vec![FpsRange { min: 30, max: 30 }]));
    rig.fake.push_configure_failure(not_achievable(60));
    rig.fake.push_configure_failure(not_achievable(30));
    configure_and_stream(&mut rig, 60);

    assert_eq!(configure_attempts(&rig), vec![60, 30]);
    assert_ne!(rig.state_name(), "streaming");
}

/// Отказ HAL на настройке (`STREAM_CONFIGURE_FAIL`): так заявленная, но не принятая половина приходит на телефоне.
fn rejected_by_hal() -> ConfigureFailure {
    ConfigureFailure::RejectedByHal {
        detail: "STREAM_CONFIGURE_FAIL".to_owned(),
    }
}

fn front_with_advertised_25() -> Rig {
    rig_on_front(catalog_with_front_ranges(vec![
        FpsRange { min: 15, max: 30 },
        FpsRange { min: 25, max: 25 },
        FpsRange { min: 30, max: 30 },
    ]))
}

#[test]
fn advertised_25_rejected_by_hal_falls_back_once_to_30_counts_it_and_reports_the_degradation() {
    let mut rig = front_with_advertised_25();
    rig.fake.push_configure_failure(not_achievable(50));
    rig.fake.push_configure_failure(rejected_by_hal());
    configure_and_stream(&mut rig, 50);

    assert_eq!(configure_attempts(&rig), vec![50, 25, 30]);
    assert_eq!(rig.state_name(), "streaming", "запись не оборвана отказом HAL на 25");
    assert_eq!(configured_fps(&rig), 30);
    assert_eq!(degraded_events(&rig.fresh_events()), vec![(50, 25), (25, 30)]);
    assert_eq!(uneven_fallbacks(&rig), 1);
}

#[test]
fn advertised_25_rejected_by_hal_and_then_30_rejected_by_hal_stops_without_a_fourth_attempt() {
    let mut rig = front_with_advertised_25();
    rig.fake.push_configure_failure(not_achievable(50));
    rig.fake.push_configure_failure(rejected_by_hal());
    rig.fake.push_configure_failure(rejected_by_hal());
    configure_and_stream(&mut rig, 50);

    assert_eq!(
        configure_attempts(&rig),
        vec![50, 25, 30],
        "после отказа на 30 повторов нет"
    );
    assert_ne!(rig.state_name(), "streaming");
}

#[test]
fn a_lost_camera_on_the_half_rate_attempt_is_not_treated_as_a_rate_problem() {
    let mut rig = front_with_advertised_25();
    rig.fake.push_configure_failure(not_achievable(50));
    rig.fake.push_configure_failure(ConfigureFailure::DeviceDisconnected);
    configure_and_stream(&mut rig, 50);

    assert_eq!(
        configure_attempts(&rig),
        vec![50, 25],
        "пропажа камеры не повод откатываться по частоте"
    );
    assert_eq!(uneven_fallbacks(&rig), 0);
}
