//! Камера замолчала посреди записи (sim-04d, решение владельца 19.12.2026): запись сама останавливается и сохраняет
//! файл с причиной «камера», а не пишет звук с застывшим кадром до ручного стопа.
//!
//! Рендер фейковый и «живёт»: статус приходит, заполнитель переворота продолжает ставить кадры в кодер
//! (`frames_composed` растёт). Молчит только счётчик настоящих кадров камеры — по нему сторож и обязан судить.

use std::time::Duration;

use fasticamera::video_recording::VideoStopOutcome;
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{VideoProbeChainMode, VideoProbeSinkDiagnostics};
use shell_contract::thermal::ThermalStatus;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, StorageDestination, VideoDeviceLimits, VideoProfileRequest,
    VideoStopReason, resolve_video_profile,
};
use video_output::CoordinatorAction;

use super::arm_rig::ArmRig;
use super::render_status_fakes::render_status_with_probe;

const STOP_TIMEOUT: Duration = Duration::from_millis(500);
/// Срок сторожа по умолчанию.
const TIMEOUT_MS: u64 = 5_000;
/// Шаг опроса записи в продукте — доли секунды; в тесте крупнее, но мельче обычного переворота.
const POLL_STEP_MS: u64 = 250;

fn start_recording(rig: &mut ArmRig) {
    let profile = resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447());
    rig.recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("старт записи");
}

/// Статус рендера: сколько настоящих кадров камеры обработано и сколько всего картинок ушло в кодер.
fn status(rig: &ArmRig, camera_frames: u64, encoder_frames: u64) -> RenderStatus {
    let mut status = render_status_with_probe(
        &rig.render,
        VideoProbeSinkDiagnostics {
            frames_composed: encoder_frames,
            held_transition_frames: encoder_frames.saturating_sub(camera_frames),
            ..VideoProbeSinkDiagnostics::default()
        },
    );
    if let Some(viewfinder) = status.backend.viewfinder.as_mut() {
        viewfinder.counters.frames_processed = camera_frames;
    }
    status
}

/// Опрашивает запись каждые [`POLL_STEP_MS`], пока камера молчит `silent_ms`; возвращает, на какой миллисекунде
/// попросили завершить запись и почему.
fn poll_through_silence(rig: &mut ArmRig, camera_frames: u64, silent_ms: u64) -> Option<(u64, VideoStopReason)> {
    let mut encoder_frames = camera_frames;
    for elapsed in (POLL_STEP_MS..=silent_ms).step_by(POLL_STEP_MS as usize) {
        rig.clock.advance_ms(POLL_STEP_MS);
        // Заполнитель переворота пишет дальше: картинки в файл идут, кадров камеры нет.
        encoder_frames += 15;
        let now = status(rig, camera_frames, encoder_frames);
        if let CoordinatorAction::NeedFinalize(reason) = rig.recorder.poll_tick(ThermalStatus::None, Some(&now)) {
            return Some((elapsed, reason));
        }
    }
    None
}

#[test]
fn a_camera_that_goes_silent_after_a_flip_ends_the_recording_and_the_file_is_saved_with_the_camera_reason() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);
    rig.clock.advance_ms(1_000);
    let alive = status(&rig, 60, 60);
    assert_eq!(
        rig.recorder.poll_tick(ThermalStatus::None, Some(&alive)),
        CoordinatorAction::Continue
    );

    let (stopped_after_ms, reason) =
        poll_through_silence(&mut rig, 60, 2 * TIMEOUT_MS).expect("запись обязана остановиться сама");
    assert_eq!(
        stopped_after_ms, TIMEOUT_MS,
        "срок — из конфига, от последнего кадра камеры"
    );
    assert!(
        matches!(reason, VideoStopReason::CameraStreamError { .. }),
        "{reason:?}"
    );

    let outcome = rig
        .recorder
        .stop_and_finalize(reason, rig.render.as_ref(), STOP_TIMEOUT)
        .expect("финализация");
    assert!(
        matches!(
            outcome,
            VideoStopOutcome::SavedWithReason {
                reason: VideoStopReason::CameraStreamError { .. },
                ..
            }
        ),
        "снятое до молчания сохранено, причина названа: {outcome:?}"
    );
}

#[test]
fn an_ordinary_cold_flip_does_not_end_the_recording() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);
    for flip in 0..10_u64 {
        let frames = 60 * (flip + 1);
        rig.clock.advance_ms(1_000);
        let alive = status(&rig, frames, frames);
        assert_eq!(
            rig.recorder.poll_tick(ThermalStatus::None, Some(&alive)),
            CoordinatorAction::Continue
        );
        assert_eq!(poll_through_silence(&mut rig, frames, 750), None, "переворот {flip}");
    }
}

#[test]
fn a_paused_recording_waits_for_the_camera_as_long_as_the_owner_wants() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);
    rig.recorder.pause().expect("пауза");
    assert_eq!(
        poll_through_silence(&mut rig, 60, 4 * TIMEOUT_MS),
        None,
        "на паузе терять нечего"
    );
    rig.recorder.resume().expect("продолжение");
    let (stopped_after_ms, _) = poll_through_silence(&mut rig, 60, 2 * TIMEOUT_MS).expect("камера так и не ожила");
    assert_eq!(stopped_after_ms, TIMEOUT_MS, "после паузы срок начинается заново");
}

/// «Не гасить экран» держит поток рендера, пока идёт показ. Запись этим признаком не распоряжается: раньше её конец
/// снимал его, а рендер о том не знал, и видоискатель после стопа гас по системному тайм-ауту.
#[test]
fn a_recording_never_touches_the_screen_wake_flag_owned_by_the_render_thread() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);
    rig.recorder
        .stop_and_finalize(VideoStopReason::UserStopped, rig.render.as_ref(), STOP_TIMEOUT)
        .expect("финализация");
    let events = rig.platform.events();
    assert!(
        events.iter().any(|event| event == "haptic_mode:Normal"),
        "охранник записи отработал до конца: {events:?}"
    );
    let wake: Vec<_> = events.iter().filter(|event| event.starts_with("wake:")).collect();
    assert!(wake.is_empty(), "запись меняет признак экрана: {wake:?}");
}
