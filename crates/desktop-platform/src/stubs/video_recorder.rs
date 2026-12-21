//! Запись видео и звука: на ПК недоступна, служба отвечает отказом с причиной, а не молчит.

use shell_contract::audio_capture::{
    AudioCaptureError, AudioCaptureService, AudioCaptureSpec, AudioCaptureStream, AudioPlaybackCoexistenceState,
};
use shell_contract::commands::{CommandOutcome, PlatformCommand};
use shell_contract::event::ShellEvent;
use shell_contract::permission::AudioPermission;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoOutputTarget, VideoRecorderFailure, VideoRecorderService, VideoRecorderSession,
    VideoRecorderSpec,
};

use super::refusal::{CommandRefusals, command_outcome_of};
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Причина отказа записи видео (текст из E156).
pub const VIDEO_UNAVAILABLE_REASON: &str =
    "запись видео недоступна на ПК: приёмник без кодека — sim-08, аппаратный кодер — sim-12";
/// Причина отказа захвата звука.
pub const AUDIO_UNAVAILABLE_REASON: &str = "захват звука недоступен на ПК: микрофон появится вместе со сценой (sim-08)";

/// Заглушка `VideoRecorderService`.
pub struct DesktopVideoRecorder {
    refusals: CommandRefusals,
}

impl DesktopVideoRecorder {
    pub fn new(refusals: CommandRefusals) -> Self {
        Self { refusals }
    }
}

impl VideoRecorderService for DesktopVideoRecorder {
    fn has_audio_permission(&self) -> bool {
        self.refusals.journal().record(
            StubService::Permissions,
            "has_audio_permission",
            "нет микрофона",
            StubOutcome::Denied,
        );
        false
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        let delivery = self
            .refusals
            .send_event(ShellEvent::AudioPermission(AudioPermission::Denied));
        let outcome = command_outcome_of(delivery);
        let journaled = if outcome == CommandOutcome::Queued {
            StubOutcome::Denied
        } else {
            StubOutcome::Failed
        };
        self.refusals.journal().record(
            StubService::Permissions,
            "request_audio_permission",
            "нет микрофона",
            journaled,
        );
        outcome
    }

    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        self.refusals.journal().record(
            StubService::VideoRecorder,
            "available_space_bytes",
            "",
            StubOutcome::Unsupported,
        );
        Err(VideoRecorderFailure::Platform {
            reason: VIDEO_UNAVAILABLE_REASON.to_owned(),
        })
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        let detail = format!("{}x{} @ {} кадров/с", spec.width, spec.height, spec.fps);
        self.refusals
            .journal()
            .record(StubService::VideoRecorder, "open", &detail, StubOutcome::Unsupported);
        Err(VideoRecorderFailure::EncoderStartFailed {
            reason: VIDEO_UNAVAILABLE_REASON.to_owned(),
        })
    }

    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        let detail = match mic_usage {
            ForegroundMicUsage::CameraOnly => "только камера",
            ForegroundMicUsage::CameraAndMicrophone => "камера и микрофон",
        };
        self.refusals.refuse(
            StubService::VideoRecorder,
            "start_foreground_service",
            detail,
            PlatformCommand::StartVideoForegroundService,
            "службы переднего плана на ПК нет",
        )
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        self.refusals.refuse(
            StubService::VideoRecorder,
            "stop_foreground_service",
            "",
            PlatformCommand::StopVideoForegroundService,
            "службы переднего плана на ПК нет",
        )
    }
}

/// Заглушка `AudioCaptureService`: поток звука не открывается.
pub struct DesktopAudioCapture {
    journal: RunJournal,
}

impl DesktopAudioCapture {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl AudioCaptureService for DesktopAudioCapture {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError> {
        let detail = format!("{} Гц, каналов {}", spec.sample_rate_hz, spec.channel_count);
        self.journal.record(
            StubService::AudioCapture,
            "open_stream",
            &detail,
            StubOutcome::Unsupported,
        );
        Err(AudioCaptureError::OpenFailed {
            reason: AUDIO_UNAVAILABLE_REASON.to_owned(),
        })
    }

    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState {
        self.journal.record(
            StubService::AudioCapture,
            "query_coexistence",
            "",
            StubOutcome::Unsupported,
        );
        AudioPlaybackCoexistenceState::default()
    }
}
