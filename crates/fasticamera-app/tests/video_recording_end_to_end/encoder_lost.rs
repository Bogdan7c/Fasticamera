//! Потеря кодера рендером не по стопу (пакет C, C4): запись обязана закончиться ПРИЧИНОЙ, а не «сохранена как есть».
//!
//! Рендер отвечает `EncoderLost` на `DetachEncoder`, когда кодера уже нет (рисовальщик пересоздан, файл оборван на
//! последнем кадре). Опрос счётчика потерь ловит такую потерю за тик, но пользователь может нажать стоп между потерей
//! и тиком: тогда единственный след — ответ рендера на `DetachEncoder`.

use std::time::Duration;

use fasticamera::video_recording::VideoStopOutcome;
use render_loop::viewfinder::{EncoderLoss, EncoderLossCause, VideoProbeChainMode, VideoProbeCommandKind};
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, StorageDestination, VideoDeviceLimits, VideoProfileRequest,
    VideoStopReason, resolve_video_profile,
};

use super::arm_rig::ArmRig;

const STOP_TIMEOUT: Duration = Duration::from_millis(500);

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

#[test]
fn a_stop_that_finds_the_encoder_already_lost_saves_the_file_with_the_loss_reason() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);
    rig.render.lose_encoder_on(Some((
        VideoProbeCommandKind::DetachEncoder,
        EncoderLoss {
            cause: EncoderLossCause::PainterRebuilt,
            last_written_sensor_ts_ns: Some(777),
        },
    )));

    let outcome = rig
        .recorder
        .stop_and_finalize(VideoStopReason::UserStopped, rig.render.as_ref(), STOP_TIMEOUT)
        .expect("финализация");

    let VideoStopOutcome::SavedWithReason { reason, .. } = outcome else {
        panic!("оборванный файл не может быть «сохранён как обычно»: {outcome:?}");
    };
    let VideoStopReason::EncoderOrMuxerError { detail } = reason else {
        panic!("потеря кодера — сбой кодера: {reason:?}");
    };
    assert!(detail.contains("PainterRebuilt") && detail.contains("777"), "{detail}");
}

#[test]
fn a_normal_stop_without_a_loss_is_still_a_plain_saved_recording() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);

    let outcome = rig
        .recorder
        .stop_and_finalize(VideoStopReason::UserStopped, rig.render.as_ref(), STOP_TIMEOUT)
        .expect("финализация");

    assert!(matches!(outcome, VideoStopOutcome::Saved(_)), "{outcome:?}");
}

#[test]
fn a_stop_that_names_its_own_failure_keeps_that_reason_even_if_the_encoder_was_lost() {
    let mut rig = ArmRig::start();
    start_recording(&mut rig);
    rig.render.lose_encoder_on(Some((
        VideoProbeCommandKind::DetachEncoder,
        EncoderLoss {
            cause: EncoderLossCause::PainterRebuilt,
            last_written_sensor_ts_ns: None,
        },
    )));

    let outcome = rig
        .recorder
        .stop_and_finalize(
            VideoStopReason::ThermalCriticalFinalized,
            rig.render.as_ref(),
            STOP_TIMEOUT,
        )
        .expect("финализация");

    assert!(
        matches!(
            outcome,
            VideoStopOutcome::SavedWithReason {
                reason: VideoStopReason::ThermalCriticalFinalized,
                ..
            }
        ),
        "{outcome:?}"
    );
}
