//! Адаптер исполнения эффектов видеорежима и `QuickTake` между [`EffectExecutor`] и продуктовым
//! рекордером [`ProductVideoRecorder`].

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use camera_contract::flash::VideoTorchMode;
use camera_contract::ids::LensFacing;
use render_loop::viewfinder::VideoProbeChainMode;
use settings_contract::{PhotoFormat, VideoSettings};
use shell_contract::thermal::ThermalStatus;
use video_contract::{
    RecordingState, TorchVideoMode, VideoAssistantFlags, VideoCameraRole, VideoCaptureKind, VideoDeviceLimits,
    VideoProfileRequest, VideoStopReason, resolve_video_profile,
};
use video_output::CoordinatorAction;

use crate::camera_screen_effects::EffectCounters;
use crate::gpu_services::{RenderObservation, RenderStatusSource};
use crate::video_recording::{ProductVideoRecorder, VideoStillCaptureOutcome, VideoStillFormatChoice};
use camera_screen::{VideoFacts, VideoScreenIntent};

const VIDEO_STOP_FINALIZE_TIMEOUT: Duration = Duration::from_secs(3);

/// Итог исполнения намерения видеоподсистемой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoIntentOutcome {
    /// Команда принята и применена.
    Executed,
    /// Видеопорт отсутствует в данной сборке/стенде.
    Unavailable,
    /// Порт вернул ошибку (например, старт отклонён из-за нехватки места/USB).
    Failed,
}

/// Счётчики намерений видеорежима в [`EffectCounters`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoIntentCounters {
    pub executed: u64,
    pub unavailable: u64,
    pub failed: u64,
}

impl VideoIntentCounters {
    pub(crate) fn record(&mut self, outcome: VideoIntentOutcome) {
        match outcome {
            VideoIntentOutcome::Executed => self.executed += 1,
            VideoIntentOutcome::Unavailable => self.unavailable += 1,
            VideoIntentOutcome::Failed => self.failed += 1,
        }
    }
}

/// Срез контекста экрана для запуска и контроля видеозаписи.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoPortContext {
    pub settings: VideoSettings,
    pub photo_format: PhotoFormat,
    pub facing: LensFacing,
    pub orientation_degrees: u16,
}

impl Default for VideoPortContext {
    fn default() -> Self {
        Self {
            settings: VideoSettings::default(),
            photo_format: PhotoFormat::Heif,
            facing: LensFacing::Back,
            orientation_degrees: 0,
        }
    }
}

/// Ответ видеопорта на выполненный эффект экрана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPortReply {
    pub outcome: VideoIntentOutcome,
    /// Обновлённый снимок фактов (если состояние изменилось сразу на этом кадре).
    pub facts: Option<VideoFacts>,
}

impl VideoPortReply {
    pub fn executed(facts: Option<VideoFacts>) -> Self {
        Self {
            outcome: VideoIntentOutcome::Executed,
            facts,
        }
    }

    pub fn failed(facts: Option<VideoFacts>) -> Self {
        Self {
            outcome: VideoIntentOutcome::Failed,
            facts,
        }
    }

    pub const fn unavailable() -> Self {
        Self {
            outcome: VideoIntentOutcome::Unavailable,
            facts: None,
        }
    }
}

/// Порт исполнения видеоэффектов для [`crate::camera_screen_effects::EffectExecutor`].
pub trait VideoScreenPort: Send {
    fn execute(&mut self, intent: VideoScreenIntent, ctx: &VideoPortContext) -> VideoPortReply;
    fn poll_facts(&mut self, _ctx: &VideoPortContext) -> Option<VideoFacts>;
}

/// Заглушка видеопорта, когда рекордер не подключён (фото-сценарии, рендер-стенды).
pub struct AbsentVideoPort;

impl VideoScreenPort for AbsentVideoPort {
    fn execute(&mut self, _intent: VideoScreenIntent, _ctx: &VideoPortContext) -> VideoPortReply {
        VideoPortReply::unavailable()
    }

    fn poll_facts(&mut self, _ctx: &VideoPortContext) -> Option<VideoFacts> {
        None
    }
}

/// Боевой мост от [`VideoScreenPort`] к [`ProductVideoRecorder`].
pub struct ProductVideoPort {
    recorder: ProductVideoRecorder,
    render_status: Arc<dyn RenderStatusSource>,
    limits: VideoDeviceLimits,
    assistant_overlays: VideoAssistantFlags,
    active_torch: Option<TorchVideoMode>,
    still_rx: Option<Receiver<Result<VideoStillCaptureOutcome, String>>>,
    last_facts: Option<VideoFacts>,
}

impl ProductVideoPort {
    pub fn new(
        recorder: ProductVideoRecorder,
        render_status: Arc<dyn RenderStatusSource>,
        limits: VideoDeviceLimits,
    ) -> Self {
        Self {
            recorder,
            render_status,
            limits,
            assistant_overlays: VideoAssistantFlags::default(),
            active_torch: None,
            still_rx: None,
            last_facts: None,
        }
    }

    /// Доступ к внутреннему рекордеру для E2E-инспекции и диагностики.
    pub fn recorder(&self) -> &ProductVideoRecorder {
        &self.recorder
    }

    fn snapshot_facts(&self) -> VideoFacts {
        let telemetry = self.recorder.telemetry();
        VideoFacts {
            recording_state: self.recorder.recording_state(),
            recorded_duration_us: telemetry.recorded_duration_us,
            storage_availability: None,
            space_estimate: self.recorder.space_estimate(),
            video_still_in_flight: self.still_rx.is_some(),
            assistant_overlays: self.assistant_overlays,
            active_torch: self.active_torch,
        }
    }

    fn sync_and_emit_if_changed(&mut self) -> Option<VideoFacts> {
        let next = self.snapshot_facts();
        if self.last_facts.as_ref() != Some(&next) {
            self.last_facts = Some(next.clone());
            Some(next)
        } else {
            None
        }
    }

    fn resolve_profile(&self, ctx: &VideoPortContext) -> video_contract::ResolvedVideoProfile {
        let camera = if ctx.settings.dual_cam.enabled.is_enabled() {
            VideoCameraRole::DualCamRearPlusFront
        } else {
            match ctx.facing {
                LensFacing::Front => VideoCameraRole::Front,
                LensFacing::Back | LensFacing::External => VideoCameraRole::MainRear,
            }
        };
        let request = VideoProfileRequest {
            camera,
            capture_kind: VideoCaptureKind::Standard,
            resolution: ctx.settings.resolution,
            fps: ctx.settings.fps,
            codec: ctx.settings.codec,
            color: ctx.settings.color,
            view_assist: ctx.settings.view_assist,
            bitrate_preset: ctx.settings.bitrate_preset,
            stabilization: ctx.settings.stabilization.mode,
            audio_format: ctx.settings.audio.format,
            audio_pipeline: ctx.settings.audio.pipeline,
        };
        resolve_video_profile(&request, &self.limits)
    }

    fn drain_still_completion(&mut self) {
        let Some(rx) = &self.still_rx else {
            return;
        };
        if let Ok(outcome) = rx.try_recv() {
            if let Err(err) = outcome {
                tracing::warn!(target: "fasticamera::video_screen", %err, "фото во время видео не сохранено");
            }
            self.still_rx = None;
        }
    }
}

impl VideoScreenPort for ProductVideoPort {
    fn execute(&mut self, intent: VideoScreenIntent, ctx: &VideoPortContext) -> VideoPortReply {
        match intent {
            VideoScreenIntent::StartRecording(_kind) => {
                if !matches!(self.recorder.recording_state(), RecordingState::Idle) {
                    let _ = self.recorder.reset_to_idle();
                }
                self.recorder.set_lock_camera(ctx.settings.lock_camera);
                let profile = self.resolve_profile(ctx);
                let result = self.recorder.start_with_mp4_muxer(
                    &profile,
                    ctx.settings.storage.clone(),
                    ctx.settings.low_space_warning,
                    ctx.orientation_degrees,
                    ctx.settings.audio,
                    VideoProbeChainMode::UnifiedVideoIsp,
                    ctx.settings.mp4_muxer,
                    None,
                );
                match result {
                    Ok(()) => VideoPortReply::executed(self.sync_and_emit_if_changed()),
                    Err(detail) => {
                        let mut facts = self.snapshot_facts();
                        if !matches!(facts.recording_state, RecordingState::Failed(_)) {
                            facts.recording_state =
                                RecordingState::Failed(VideoStopReason::EncoderOrMuxerError { detail });
                        }
                        self.last_facts = Some(facts.clone());
                        VideoPortReply::failed(Some(facts))
                    }
                }
            }
            VideoScreenIntent::PauseRecording => match self.recorder.pause() {
                Ok(_) => VideoPortReply::executed(self.sync_and_emit_if_changed()),
                Err(_) => VideoPortReply::failed(self.sync_and_emit_if_changed()),
            },
            VideoScreenIntent::ResumeRecording => match self.recorder.resume() {
                Ok(_) => VideoPortReply::executed(self.sync_and_emit_if_changed()),
                Err(_) => VideoPortReply::failed(self.sync_and_emit_if_changed()),
            },
            VideoScreenIntent::StopRecording(reason) => {
                let res =
                    self.recorder
                        .stop_and_finalize(reason, self.render_status.as_ref(), VIDEO_STOP_FINALIZE_TIMEOUT);
                let _ = self.recorder.reset_to_idle();
                match res {
                    Ok(_) => VideoPortReply::executed(self.sync_and_emit_if_changed()),
                    Err(_) => VideoPortReply::failed(self.sync_and_emit_if_changed()),
                }
            }
            VideoScreenIntent::CaptureVideoStill => {
                let choice = match ctx.photo_format {
                    PhotoFormat::Heif => VideoStillFormatChoice::Heif,
                    PhotoFormat::Jpeg => VideoStillFormatChoice::Jpeg,
                };
                match self.recorder.trigger_video_still(choice) {
                    Ok(rx) => {
                        self.still_rx = Some(rx);
                        VideoPortReply::executed(self.sync_and_emit_if_changed())
                    }
                    Err(_) => VideoPortReply::failed(self.sync_and_emit_if_changed()),
                }
            }
            VideoScreenIntent::SetViewAssist(mode) => match self.recorder.set_view_assist(mode) {
                Ok(()) => VideoPortReply::executed(None),
                Err(_) => VideoPortReply::failed(None),
            },
            VideoScreenIntent::SetTorch(mode) => {
                self.active_torch = Some(mode);
                if self.recorder.has_camera() {
                    let mapped = match mode {
                        TorchVideoMode::Off => VideoTorchMode::Off,
                        TorchVideoMode::On => VideoTorchMode::On,
                        TorchVideoMode::Auto => VideoTorchMode::Auto,
                    };
                    if self.recorder.set_video_torch(mapped).is_err() {
                        return VideoPortReply::failed(self.sync_and_emit_if_changed());
                    }
                }
                VideoPortReply::executed(self.sync_and_emit_if_changed())
            }
            VideoScreenIntent::SetAssistantOverlays(flags) => {
                self.assistant_overlays = flags;
                VideoPortReply::executed(self.sync_and_emit_if_changed())
            }
        }
    }

    fn poll_facts(&mut self, _ctx: &VideoPortContext) -> Option<VideoFacts> {
        self.drain_still_completion();
        if matches!(
            self.recorder.recording_state(),
            RecordingState::Recording | RecordingState::Paused
        ) {
            let obs = self.render_status.observe();
            let render_status = match &obs {
                RenderObservation::Live { status, .. } => Some(status.as_ref()),
                RenderObservation::Unavailable { .. } => None,
            };
            if let CoordinatorAction::NeedFinalize(reason) = self.recorder.poll_tick(ThermalStatus::None, render_status)
            {
                let _ =
                    self.recorder
                        .stop_and_finalize(reason, self.render_status.as_ref(), VIDEO_STOP_FINALIZE_TIMEOUT);
                let _ = self.recorder.reset_to_idle();
            }
        }
        self.sync_and_emit_if_changed()
    }
}

pub(crate) fn record_video_counter(counters: &mut EffectCounters, outcome: VideoIntentOutcome) {
    counters.video.record(outcome);
}

#[cfg(test)]
#[path = "camera_screen_video_tests.rs"]
mod camera_screen_video_tests;
