//! План шагов, задания клипов, выполнение шага и сбор вердикта для `video-lens-flip` (сессия 08).

use camera_contract::ids::LensFacing;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_contract::viewfinder_crop::CropAspect;
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomFraming, ZoomGesture, ZoomRatio};
use serde::Serialize;
use settings_contract::LockCameraSetting;
use video_contract::{
    ResolvedVideoProfile, StabilizationMode, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps,
    VideoProfileRequest, VideoResolution, resolve_video_profile,
};

use super::viewfinder_session::{SessionTiming, ViewfinderSession};
use crate::camera_scenario_config::ResolvedStep;
use crate::camera_service::RunningCamera;
use crate::gpu_services::ValidationState;
use crate::scenario::observing::{ScenarioContext, stage_fields};
use crate::video_recording::DEFAULT_STABILIZATION_LOOK_AHEAD_FRAMES;
use crate::viewfinder_control::RenderAdjustment;
use render_loop::viewfinder::{FramingCrop, FramingDestination, ViewfinderCommand, ViewfinderFraming};
use video_output::SavedRecording;

pub(super) const OUTPUT_DIR: &str = "video_lens_flip";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClipKind {
    ZoomAndFlip4k60,
    LockedRear1080p60,
}

#[derive(Clone)]
pub(super) struct FlipClipJob {
    pub(super) label: &'static str,
    pub(super) kind: ClipKind,
    pub(super) lock_camera: LockCameraSetting,
    pub(super) profile: ResolvedVideoProfile,
    pub(super) output_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct FlipClipEntry {
    pub(super) label: &'static str,
    pub(super) lock_camera: &'static str,
    pub(super) encoded_video_frames: u64,
    pub(super) frames_composed: u64,
    pub(super) warm_promotions: u64,
    pub(super) held_transition_frames: u64,
    pub(super) front_upsampled_frames: u64,
    pub(super) lens_locked_rejections: u64,
    pub(super) front_fps_actual: Option<u32>,
    pub(super) back_restored_fps: Option<u32>,
    pub(super) saw_front_facing: bool,
    pub(super) cpu_video_frame_copies: u64,
    pub(super) leaked_leases_delta: u64,
    pub(super) file_size_bytes: u64,
    pub(super) file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct VideoLensFlipReport {
    pub(super) kind: &'static str,
    pub(super) clips_total: usize,
    pub(super) clips_passed: usize,
    pub(super) clips_failed: usize,
    pub(super) warm_promotions: u64,
    pub(super) held_transition_frames: u64,
    pub(super) front_upsampled_frames: u64,
    pub(super) lens_locked_rejections: u64,
    pub(super) front_fps_actual: Option<u32>,
    pub(super) back_restored_fps: Option<u32>,
    pub(super) cpu_video_frame_copies: u64,
    pub(super) leaked_leases: u64,
    pub(super) frames_leaked: u64,
    pub(super) validation_errors: Option<u64>,
    pub(super) validation_warnings: Option<u64>,
    pub(super) validation_state: Option<ValidationState>,
    pub(super) clips_summary: Vec<String>,
    pub(super) clips: Vec<FlipClipEntry>,
    pub(super) violations: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SequenceStep {
    HoldWide1x,
    SwitchUltraWide,
    ReturnWideFromUw,
    DigitalZoom2x,
    DigitalZoom4x,
    ReturnWide1xBeforeFlip,
    FlipFront,
    FlipBack,
    LockedRejectUltraWide,
    LockedDigitalZoom2x,
    LockedFlipFront,
}

pub(super) struct ClipMetricsTracker {
    pub(super) baseline_composed: u64,
    pub(super) baseline_leaked: u64,
    pub(super) baseline_promotions: u64,
    pub(super) baseline_held_transition: u64,
    pub(super) baseline_front_upsample: u64,
    pub(super) baseline_locked_rejections: u64,
    pub(super) front_fps_actual: Option<u32>,
    pub(super) back_restored_fps: Option<u32>,
    pub(super) saw_front_facing: bool,
}

impl ClipMetricsTracker {
    pub(super) fn zero() -> Self {
        Self {
            baseline_composed: 0,
            baseline_leaked: 0,
            baseline_promotions: 0,
            baseline_held_transition: 0,
            baseline_front_upsample: 0,
            baseline_locked_rejections: 0,
            front_fps_actual: None,
            back_restored_fps: None,
            saw_front_facing: false,
        }
    }
}

/// Упорядоченная последовательность переключений, зума и переворота для каждого клипа.
pub(super) fn steps_for(kind: ClipKind) -> &'static [SequenceStep] {
    match kind {
        ClipKind::ZoomAndFlip4k60 => &[
            SequenceStep::HoldWide1x,
            SequenceStep::SwitchUltraWide,
            SequenceStep::ReturnWideFromUw,
            SequenceStep::DigitalZoom2x,
            SequenceStep::DigitalZoom4x,
            SequenceStep::ReturnWide1xBeforeFlip,
            SequenceStep::FlipFront,
            SequenceStep::FlipBack,
        ],
        ClipKind::LockedRear1080p60 => &[
            SequenceStep::LockedRejectUltraWide,
            SequenceStep::LockedDigitalZoom2x,
            SequenceStep::LockedFlipFront,
        ],
    }
}

/// Длительность удержания каждого шага: даёт standby время на прогрев и перевороту — на устойчивые кадры.
pub(super) const fn step_duration_ms(step: SequenceStep) -> u64 {
    match step {
        SequenceStep::HoldWide1x => 2_000,
        SequenceStep::SwitchUltraWide => 1_500,
        SequenceStep::ReturnWideFromUw => 1_200,
        SequenceStep::DigitalZoom2x => 900,
        SequenceStep::DigitalZoom4x => 900,
        SequenceStep::ReturnWide1xBeforeFlip => 700,
        SequenceStep::FlipFront => 2_200,
        SequenceStep::FlipBack => 1_800,
        SequenceStep::LockedRejectUltraWide => 900,
        SequenceStep::LockedDigitalZoom2x => 900,
        SequenceStep::LockedFlipFront => 1_400,
    }
}

pub(super) const fn lock_tag(setting: LockCameraSetting) -> &'static str {
    match setting {
        LockCameraSetting::Off => "off",
        LockCameraSetting::On => "on",
    }
}

/// Запускает 4:3@60-видоискатель со стабилизационным look-ahead буфером под видеозапись.
pub(super) fn start_vf_4x3_60(
    context: &ScenarioContext<'_>,
    running: &RunningCamera,
    base_step: &ResolvedStep,
    timing: SessionTiming,
) -> Result<ViewfinderSession, String> {
    let _ = context
        .camera
        .raw_stream()
        .set_video_look_ahead_frames(DEFAULT_STABILIZATION_LOOK_AHEAD_FRAMES as u32);
    let mut step = base_step.clone();
    let rate = TargetFrameRate::new(60).map_err(|err| err.to_string())?;
    step.mode = StreamMode {
        readout: ReadoutAspect::FourByThree,
        frame_rate: rate,
        ..base_step.mode
    };
    ViewfinderSession::start(context, running, &step, timing).map_err(|err| err.describe())
}

/// Параметры обоих клипов приёмки на `CPH2447`: полный `4K@60` и проверка `LockCamera=On` в `1080p@60`.
pub(super) fn build_jobs() -> Vec<FlipClipJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    vec![
        FlipClipJob {
            label: "lens_zoom_flip_4k60",
            kind: ClipKind::ZoomAndFlip4k60,
            lock_camera: LockCameraSetting::Off,
            profile: resolve_video_profile(
                &VideoProfileRequest {
                    resolution: VideoResolution::Uhd4K,
                    fps: VideoFps::Fps60,
                    codec: VideoCodec::Hevc,
                    color: VideoColorProfile::Sdr8Rec709,
                    stabilization: StabilizationMode::Standard,
                    ..VideoProfileRequest::default()
                },
                &limits,
            ),
            output_path: format!("{OUTPUT_DIR}/lens_zoom_flip_4k60.mp4"),
        },
        FlipClipJob {
            label: "lock_camera_1080p60",
            kind: ClipKind::LockedRear1080p60,
            lock_camera: LockCameraSetting::On,
            profile: resolve_video_profile(
                &VideoProfileRequest {
                    resolution: VideoResolution::P1080,
                    fps: VideoFps::Fps60,
                    codec: VideoCodec::Hevc,
                    color: VideoColorProfile::Sdr8Rec709,
                    stabilization: StabilizationMode::Off,
                    ..VideoProfileRequest::default()
                },
                &limits,
            ),
            output_path: format!("{OUTPUT_DIR}/lock_camera_1080p60.mp4"),
        },
    ]
}

/// Применяет шаг сценария: публикует намерение объектива и кадрирование видоискателя/видеоцепочки.
pub(super) fn apply_sequence_step(context: &mut ScenarioContext<'_>, running: &RunningCamera, step: SequenceStep) {
    match step {
        SequenceStep::HoldWide1x => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Continuous,
                StandbyDemand::KeepNeighbourWarm,
            );
        }
        SequenceStep::SwitchUltraWide => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                0.593,
                ZoomGesture::Discrete,
                StandbyDemand::KeepNeighbourWarm,
            );
        }
        SequenceStep::ReturnWideFromUw => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::KeepNeighbourWarm,
            );
        }
        SequenceStep::DigitalZoom2x => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                2.0,
                ZoomGesture::Continuous,
                StandbyDemand::NotNeeded,
            );
        }
        SequenceStep::DigitalZoom4x => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                4.0,
                ZoomGesture::Continuous,
                StandbyDemand::NotNeeded,
            );
        }
        SequenceStep::ReturnWide1xBeforeFlip => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Continuous,
                StandbyDemand::NotNeeded,
            );
        }
        SequenceStep::FlipFront => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Front,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
        }
        SequenceStep::FlipBack => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
        }
        SequenceStep::LockedRejectUltraWide => {
            // При LockCamera=On намерение на 0.6× должно быть отклонено движком без смены камеры.
            if let Ok(ratio) = ZoomRatio::new(0.593) {
                let _ = context.camera.lens_intents().publish(LensIntent {
                    facing: LensFacing::Back,
                    ratio,
                    gesture: ZoomGesture::Discrete,
                    standby: StandbyDemand::KeepNeighbourWarm,
                });
            }
        }
        SequenceStep::LockedDigitalZoom2x => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                2.0,
                ZoomGesture::Continuous,
                StandbyDemand::NotNeeded,
            );
        }
        SequenceStep::LockedFlipFront => {
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Front,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
        }
    }
    context.emit_stage("lens_flip_step", stage_fields([("step", format!("{step:?}").into())]));
}

pub(super) fn publish_lens_and_framing(
    context: &ScenarioContext<'_>,
    running: &RunningCamera,
    facing: LensFacing,
    ratio_val: f32,
    gesture: ZoomGesture,
    standby: StandbyDemand,
) {
    let Ok(ratio) = ZoomRatio::new(ratio_val) else {
        return;
    };
    let catalog = running.handle().status().lens.zoom_catalog;
    let _ = context.camera.lens_intents().publish(LensIntent {
        facing,
        ratio,
        gesture,
        standby,
    });
    let _ = context
        .gpu
        .render_control()
        .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetFraming(
            ViewfinderFraming {
                crop: FramingCrop::Zoom(ZoomFraming {
                    aspect: CropAspect::LongToShort { long: 16, short: 9 },
                    facing,
                    ratio,
                    catalog,
                }),
                destination: FramingDestination::Configured,
            },
        )));
}

pub(super) struct SavedClipCounters {
    pub(super) frames_composed: u64,
    pub(super) promotions: u64,
    pub(super) held_delta: u64,
    pub(super) upsample_delta: u64,
    pub(super) lock_rej: u64,
    pub(super) leaked_delta: u64,
    pub(super) rear_locked_after_stop: bool,
}

/// Проверяет сохранённый клип и собирает итоговую запись `FlipClipEntry` + нарушения для отчёта.
pub(super) fn evaluate_saved_clip(
    job: &FlipClipJob,
    saved: SavedRecording,
    metrics: &ClipMetricsTracker,
    counters: &SavedClipCounters,
    report: &mut VideoLensFlipReport,
) -> FlipClipEntry {
    report.cpu_video_frame_copies += saved.telemetry.cpu_video_frame_copies;
    report.warm_promotions += counters.promotions;
    report.held_transition_frames += counters.held_delta;
    report.front_upsampled_frames += counters.upsample_delta;
    report.lens_locked_rejections += counters.lock_rej;

    let mut entry_err = None;
    let mut checks = Vec::new();
    if saved.telemetry.bytes_written == 0 || saved.telemetry.encoded_video_frames == 0 {
        checks.push((true, format!("{}: пустой видеофайл", job.label)));
    }
    if job.kind == ClipKind::ZoomAndFlip4k60 {
        report.front_fps_actual = metrics.front_fps_actual;
        report.back_restored_fps = metrics.back_restored_fps;
        checks.extend([
            (
                counters.promotions == 0,
                format!("{}: ожидалось тёплое переключение standby (promotions=0)", job.label),
            ),
            (
                counters.held_delta == 0,
                format!("{}: ожидались размытые кадры перехода back↔front", job.label),
            ),
            (
                counters.upsample_delta == 0,
                format!("{}: ожидалось дотягивание фронтальной 30→60 fps", job.label),
            ),
            (
                metrics.front_fps_actual != Some(30),
                format!(
                    "{}: ожидался честный откат фронтальной на 30 fps, получено {:?}",
                    job.label, metrics.front_fps_actual
                ),
            ),
            (
                metrics.back_restored_fps != Some(60),
                format!(
                    "{}: ожидался возврат задней на 60 fps, получено {:?}",
                    job.label, metrics.back_restored_fps
                ),
            ),
        ]);
    } else {
        checks.extend([
            (
                counters.lock_rej == 0,
                format!(
                    "{}: LockCamera=On не отклонил переключение заднего объектива",
                    job.label
                ),
            ),
            (
                !metrics.saw_front_facing,
                format!(
                    "{}: LockCamera=On заблокировал переворот back->front (не должен)",
                    job.label
                ),
            ),
            (
                counters.rear_locked_after_stop,
                format!("{}: после Stop блокировка rear_lens_locked не снята", job.label),
            ),
        ]);
    }
    for (failed_cond, msg) in checks {
        if failed_cond {
            report.violations.push(msg.clone());
            entry_err = Some(msg);
        }
    }

    FlipClipEntry {
        label: job.label,
        lock_camera: lock_tag(job.lock_camera),
        encoded_video_frames: saved.telemetry.encoded_video_frames,
        frames_composed: counters.frames_composed,
        warm_promotions: counters.promotions,
        held_transition_frames: counters.held_delta,
        front_upsampled_frames: counters.upsample_delta,
        lens_locked_rejections: counters.lock_rej,
        front_fps_actual: metrics.front_fps_actual,
        back_restored_fps: metrics.back_restored_fps,
        saw_front_facing: metrics.saw_front_facing,
        cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
        leaked_leases_delta: counters.leaked_delta,
        file_size_bytes: saved.telemetry.bytes_written,
        file_path: saved.file_path.unwrap_or_else(|| job.output_path.clone()),
        error: entry_err,
    }
}
