//! Тесты единой проверки носителя: фоновая проверка и старт дают одинаковые ярлыки и одинаковый порог автостопа.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

use std::sync::{Arc, Mutex};

use shell_contract::thermal::ThermalStatus;
use video_contract::{
    AudioRecordingConfig, BitratePreset, LowSpaceWarningThreshold, RecordingState, SpaceStatus, StorageAvailability,
    StorageDestination, UriRef, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest,
    VideoResolution, VideoStopReason, resolve_video_profile,
};

use super::*;
use crate::coordinator::{CoordinatorAction, CoordinatorError, VideoRecordingCoordinator};
use crate::ports::{
    ActiveVideoEncoder, AudioGuardMode, ClockPort, LifecycleGuardPort, VideoEncoderPortError, VideoSessionOpenRequest,
};

const GIB: u64 = 1024 * 1024 * 1024;

/// Порт носителя с подменяемым ответом о свободном месте.
struct ScriptedStoragePort {
    answer: Mutex<Result<u64, StoragePortError>>,
    probes: Mutex<u32>,
}

impl ScriptedStoragePort {
    fn answering(answer: Result<u64, StoragePortError>) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(answer),
            probes: Mutex::new(0),
        })
    }
}

impl VideoEncoderPort for ScriptedStoragePort {
    fn available_space_bytes(&self, _destination: &StorageDestination) -> Result<u64, StoragePortError> {
        *self.probes.lock().unwrap() += 1;
        self.answer.lock().unwrap().clone()
    }

    fn open(&self, _request: &VideoSessionOpenRequest) -> Result<Box<dyn ActiveVideoEncoder>, VideoEncoderPortError> {
        Err(VideoEncoderPortError::StartFailed {
            reason: "кодер в этом тесте не нужен".to_owned(),
        })
    }
}

struct FixedClock;
impl ClockPort for FixedClock {
    fn now_boottime(&self) -> shell_contract::clock::BoottimeNanos {
        shell_contract::clock::BoottimeNanos::from_nanos(1_000)
    }
}

struct NoGuard;
impl LifecycleGuardPort for NoGuard {
    fn begin_recording_guard(&self, _mode: AudioGuardMode) {}
    fn end_recording_guard(&self) {}
}

fn profile() -> video_contract::ResolvedVideoProfile {
    let request = VideoProfileRequest {
        resolution: VideoResolution::Uhd4K,
        fps: VideoFps::Fps60,
        codec: VideoCodec::Hevc,
        color: VideoColorProfile::Sdr8Rec709,
        bitrate_preset: BitratePreset::Standard,
        ..VideoProfileRequest::default()
    };
    resolve_video_profile(&request, &VideoDeviceLimits::oneplus_cph2447())
}

fn usb() -> StorageDestination {
    StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/tree/1".to_owned()).unwrap())
}

fn coordinator(port: &Arc<ScriptedStoragePort>) -> VideoRecordingCoordinator {
    VideoRecordingCoordinator::new(
        Arc::clone(port) as Arc<dyn VideoEncoderPort>,
        Arc::new(FixedClock),
        Arc::new(NoGuard),
    )
}

fn probe(port: &Arc<ScriptedStoragePort>, destination: &StorageDestination) -> StoragePreflightSnapshot {
    coordinator(port).preflight_storage_readonly(
        &profile(),
        destination,
        LowSpaceWarningThreshold::default(),
        &AudioRecordingConfig::default(),
    )
}

#[test]
fn dcim_probe_error_is_unknown_not_custom_folder_and_start_reports_storage_error() {
    let port = ScriptedStoragePort::answering(Err(StoragePortError::Unavailable {
        reason: "StatFs failed".to_owned(),
    }));
    let snapshot = probe(&port, &StorageDestination::DefaultMediaStore);
    assert_eq!(
        snapshot.availability(),
        None,
        "сбой опроса DCIM — «неизвестно», а не «нет папки»"
    );
    assert_eq!(
        snapshot.verdict,
        StorageVerdict::Refused(StorageRefusal::CheckFailed {
            reason: "StatFs failed".to_owned()
        })
    );

    let mut coordinator = coordinator(&port);
    let err = coordinator
        .preflight_start(
            &profile(),
            &StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::default(),
            &AudioRecordingConfig::default(),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        CoordinatorError::Storage(StoragePortError::Unavailable { .. })
    ));
}

#[test]
fn below_hard_stop_is_refused_identically_by_probe_and_start() {
    // 512 МиБ < порога автостопа 1 ГиБ.
    let port = ScriptedStoragePort::answering(Ok(GIB / 2));
    let snapshot = probe(&port, &StorageDestination::DefaultMediaStore);
    assert!(matches!(
        snapshot.availability(),
        Some(StorageAvailability::InsufficientSpace { free_bytes, .. }) if free_bytes == GIB / 2
    ));
    assert_eq!(
        snapshot.space_estimate.map(|estimate| estimate.status),
        Some(SpaceStatus::BelowHardStop),
        "бейдж обязан показать красный остаток, а не «готово»"
    );

    let mut coordinator = coordinator(&port);
    let err = coordinator
        .preflight_start(
            &profile(),
            &StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::default(),
            &AudioRecordingConfig::default(),
        )
        .unwrap_err();
    assert_eq!(err, CoordinatorError::InsufficientStorageSpace);
    assert_eq!(
        coordinator.recording_state(),
        RecordingState::Failed(VideoStopReason::StorageFullHardStop)
    );
    assert_eq!(coordinator.space_status(), SpaceStatus::BelowHardStop);
}

#[test]
fn usb_disconnect_is_labelled_usb_and_probe_does_not_change_phase() {
    let port = ScriptedStoragePort::answering(Err(StoragePortError::UsbDisconnected));
    let coordinator = coordinator(&port);
    let snapshot = coordinator.preflight_storage_readonly(
        &profile(),
        &usb(),
        LowSpaceWarningThreshold::default(),
        &AudioRecordingConfig::default(),
    );
    assert!(matches!(
        snapshot.availability(),
        Some(StorageAvailability::ExternalStorageUnavailable { .. })
    ));
    assert_eq!(
        coordinator.recording_state(),
        RecordingState::Idle,
        "фоновая проверка фазу не трогает"
    );
    assert_eq!(*port.probes.lock().unwrap(), 1, "носитель опрошен ровно один раз");
}

#[test]
fn ready_storage_keeps_report_for_recomputing_time_left_without_new_probe() {
    let port = ScriptedStoragePort::answering(Ok(20 * GIB));
    let snapshot = probe(&port, &StorageDestination::DefaultMediaStore);
    let report = snapshot.ready_report().expect("готовый носитель");
    assert_eq!(report.free_bytes, 20 * GIB);
    let first = snapshot.space_estimate.expect("оценка остатка").remaining_seconds;

    // Двойной битрейт по тем же свободным байтам: остаток времени меньше, опросов носителя не прибавилось.
    let mut doubled = profile();
    doubled.bitrate_kbps = video_contract::VideoBitrateKbps::new_kbps(doubled.bitrate_kbps.as_kbps() * 2).unwrap();
    let recomputed = space_budget_for(
        report.free_bytes,
        &doubled,
        &AudioRecordingConfig::default(),
        LowSpaceWarningThreshold::default(),
    )
    .current_estimate()
    .remaining_seconds;
    assert!(recomputed < first, "{recomputed} < {first}");
    assert_eq!(*port.probes.lock().unwrap(), 1);
    // Порог автостопа не влияет на готовность: coordinator всё ещё Idle и poll ничего не требует.
    assert_eq!(
        coordinator(&port).poll_tick(ThermalStatus::None),
        CoordinatorAction::Continue
    );
}

#[test]
fn a_failed_free_space_probe_on_usb_gives_the_same_verdict_to_the_badge_and_to_the_start() {
    let port = ScriptedStoragePort::answering(Err(StoragePortError::Unavailable {
        reason: "провайдер SAF не ответил".to_owned(),
    }));

    // Бейдж: флешка недоступна.
    let snapshot = probe(&port, &usb());
    assert!(
        matches!(
            snapshot.availability(),
            Some(StorageAvailability::ExternalStorageUnavailable { .. })
        ),
        "{:?}",
        snapshot.availability()
    );

    // Старт называет то же самое, а не «проверка носителя не удалась»: баннер и бейдж об одной ситуации.
    let mut coordinator = coordinator(&port);
    let err = coordinator
        .preflight_start(
            &profile(),
            &usb(),
            LowSpaceWarningThreshold::default(),
            &AudioRecordingConfig::default(),
        )
        .unwrap_err();
    assert_eq!(err, CoordinatorError::Storage(StoragePortError::UsbDisconnected));
    assert_eq!(
        coordinator.recording_state(),
        RecordingState::Failed(VideoStopReason::UsbOtgDisconnected)
    );
}

#[test]
fn a_failed_free_space_probe_on_a_custom_folder_is_a_folder_refusal_for_badge_and_start_alike() {
    let folder = StorageDestination::CustomSafFolder(UriRef::try_from("content://tree/custom".to_owned()).unwrap());
    let port = ScriptedStoragePort::answering(Err(StoragePortError::Unavailable {
        reason: "провайдер SAF не ответил".to_owned(),
    }));

    let snapshot = probe(&port, &folder);
    assert!(matches!(
        snapshot.availability(),
        Some(StorageAvailability::CustomFolderUnavailable { .. })
    ));
    let err = coordinator(&port)
        .preflight_start(
            &profile(),
            &folder,
            LowSpaceWarningThreshold::default(),
            &AudioRecordingConfig::default(),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            CoordinatorError::StartRejected(crate::storage::StartRejected::CustomFolderUnavailable { .. })
        ),
        "{err:?}"
    );
}
