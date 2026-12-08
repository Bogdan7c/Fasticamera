//! План шагов, задания клипов и сбор вердикта для `video-dual-cam` (сессия 09).

use camera_contract::ids::LensFacing;
use camera_contract::zoom::{StandbyDemand, ZoomGesture};
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::DualCamRenderDiagnostics;
use serde::Serialize;
use settings_contract::LockCameraSetting;
use video_contract::{
    DualCamWindowSource, NormalizedCoord, PipAspectRatio, PipGeometry, PipScale, ResolvedVideoProfile,
    StabilizationMode, VideoCameraRole, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps,
    VideoProfileRequest, VideoResolution, resolve_video_profile,
};
use video_output::SavedRecording;

use super::video_lens_flip_plan::publish_lens_and_framing;
use crate::camera_service::RunningCamera;
use crate::gpu_services::ValidationState;
use crate::scenario::observing::{ScenarioContext, stage_fields};
use crate::video_recording::ProductVideoRecorder;

pub(super) const OUTPUT_DIR: &str = "video_dual_cam";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DualCamClipKind {
    FourK30Card3x4WithColdUltrawide,
    TenEightyP60MatchFrameMirrored,
}

#[derive(Clone)]
pub(super) struct DualCamClipJob {
    pub(super) label: &'static str,
    pub(super) kind: DualCamClipKind,
    pub(super) initial_pip: PipGeometry,
    pub(super) initial_mirror_front_in_output: bool,
    pub(super) profile: ResolvedVideoProfile,
    pub(super) output_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SequenceStep {
    HoldDefaultTopRight,
    MoveBottomLeftScale42,
    SwapRearInPip,
    SwapFrontAndColdUltrawide,
    ReturnWide1x,
    HoldMatchFrameMirrored,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct DualCamClipEntry {
    pub(super) label: &'static str,
    pub(super) encoded_video_frames: u64,
    pub(super) frames_composed: u64,
    pub(super) pip_frames_composed_encoder_delta: u64,
    pub(super) secondary_frames_rendered_delta: u64,
    pub(super) secondary_reused_ticks_delta: u64,
    pub(super) secondary_lut_bakes_delta: u64,
    pub(super) secondary_isp_gpu_us_last: Option<u64>,
    pub(super) primary_video_isp_gpu_us_last: Option<u64>,
    pub(super) frame_total_p50_ms: Option<f64>,
    pub(super) frame_total_p95_ms: Option<f64>,
    pub(super) denoise_gpu_p50_ms: Option<f64>,
    pub(super) denoise_gpu_p95_ms: Option<f64>,
    pub(super) held_transition_frames_delta: u64,
    pub(super) secondary_frames_during_rear_switch: u64,
    pub(super) saw_ultrawide_during_dual_cam: bool,
    pub(super) standby_promotions_delta: u64,
    pub(super) cpu_video_frame_copies: u64,
    pub(super) file_size_bytes: u64,
    pub(super) file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct VideoDualCamReport {
    pub(super) kind: &'static str,
    pub(super) clips_total: usize,
    pub(super) clips_passed: usize,
    pub(super) clips_failed: usize,
    pub(super) dual_cam_open_count: u64,
    pub(super) secondary_frames_imported: u64,
    pub(super) secondary_frames_rendered: u64,
    pub(super) secondary_reused_ticks: u64,
    pub(super) secondary_lut_bakes: u64,
    pub(super) secondary_isp_gpu_us_last: Option<u64>,
    pub(super) pip_frames_composed_display: u64,
    pub(super) pip_frames_composed_encoder: u64,
    pub(super) held_transition_frames: u64,
    pub(super) standby_promotions: u64,
    pub(super) secondary_frames_during_rear_switch: u64,
    pub(super) saw_ultrawide_during_dual_cam: bool,
    pub(super) cpu_video_frame_copies: u64,
    pub(super) primary_leaked_leases: u64,
    pub(super) primary_frames_leaked: u64,
    pub(super) secondary_leaked_leases: u64,
    pub(super) secondary_frames_leaked: u64,
    pub(super) secondary_leases_leaked_on_teardown: u64,
    pub(super) validation_errors: Option<u64>,
    pub(super) validation_warnings: Option<u64>,
    pub(super) validation_state: Option<ValidationState>,
    pub(super) clips_summary: Vec<String>,
    pub(super) clips: Vec<DualCamClipEntry>,
    pub(super) violations: Vec<String>,
}

pub(super) struct ClipMetricsTracker {
    pub(super) baseline_composed: u64,
    pub(super) baseline_held_transition: u64,
    pub(super) baseline_promotions: u64,
    pub(super) baseline_pip_encoder: u64,
    pub(super) baseline_secondary_rendered: u64,
    pub(super) baseline_secondary_reused: u64,
    pub(super) baseline_secondary_lut_bakes: u64,
    pub(super) rear_switch_start_secondary_rendered: Option<u64>,
    pub(super) secondary_frames_during_rear_switch: u64,
    pub(super) saw_ultrawide_during_dual_cam: bool,
}

impl ClipMetricsTracker {
    pub(super) fn zero() -> Self {
        Self {
            baseline_composed: 0,
            baseline_held_transition: 0,
            baseline_promotions: 0,
            baseline_pip_encoder: 0,
            baseline_secondary_rendered: 0,
            baseline_secondary_reused: 0,
            baseline_secondary_lut_bakes: 0,
            rear_switch_start_secondary_rendered: None,
            secondary_frames_during_rear_switch: 0,
            saw_ultrawide_during_dual_cam: false,
        }
    }
}

pub(super) fn dual_cam_diag_of(render_obs: Option<&RenderStatus>) -> DualCamRenderDiagnostics {
    render_obs
        .and_then(|status| status.backend.camera.as_ref())
        .map(|cam| cam.dual_cam.clone())
        .unwrap_or_default()
}

/// Снимок ключевых GPU-таймингов конца клипа Dual-Cam.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct GpuTimingSummary {
    pub(super) secondary_isp_gpu_us_last: Option<u64>,
    pub(super) primary_video_isp_gpu_us_last: Option<u64>,
    pub(super) frame_total_p50_ms: Option<f64>,
    pub(super) frame_total_p95_ms: Option<f64>,
    pub(super) denoise_gpu_p50_ms: Option<f64>,
    pub(super) denoise_gpu_p95_ms: Option<f64>,
}

pub(super) fn gpu_timing_summary_of(render_obs: Option<&RenderStatus>) -> GpuTimingSummary {
    let dual = dual_cam_diag_of(render_obs);
    let vf = render_obs.and_then(|s| s.backend.viewfinder.as_ref());
    let frame_total = vf.and_then(|v| v.gpu_time.frame_total);
    let denoise = vf.and_then(|v| v.denoise.gpu_time);
    GpuTimingSummary {
        secondary_isp_gpu_us_last: dual.secondary_isp_gpu_us_last,
        primary_video_isp_gpu_us_last: vf.and_then(|v| v.video_probe.video_isp_gpu_us_last),
        frame_total_p50_ms: frame_total.map(|d| d.p50.as_secs_f64() * 1000.0),
        frame_total_p95_ms: frame_total.map(|d| d.p95.as_secs_f64() * 1000.0),
        denoise_gpu_p50_ms: denoise.map(|d| d.p50.as_secs_f64() * 1000.0),
        denoise_gpu_p95_ms: denoise.map(|d| d.p95.as_secs_f64() * 1000.0),
    }
}

fn pip(aspect: PipAspectRatio, cx: f32, cy: f32, scale: f32, window_source: DualCamWindowSource) -> PipGeometry {
    let fallback = PipGeometry::default();
    PipGeometry {
        aspect,
        center_x: NormalizedCoord::try_new(cx).unwrap_or(fallback.center_x),
        center_y: NormalizedCoord::try_new(cy).unwrap_or(fallback.center_y),
        width_fraction: PipScale::try_new(scale).unwrap_or(fallback.width_fraction),
        window_source,
    }
}

pub(super) fn build_jobs() -> Vec<DualCamClipJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    vec![
        DualCamClipJob {
            label: "dual_cam_4k30_card3x4",
            kind: DualCamClipKind::FourK30Card3x4WithColdUltrawide,
            initial_pip: PipGeometry::default(),
            initial_mirror_front_in_output: false,
            profile: resolve_video_profile(
                &VideoProfileRequest {
                    camera: VideoCameraRole::DualCamRearPlusFront,
                    resolution: VideoResolution::Uhd4K,
                    fps: VideoFps::Fps30,
                    codec: VideoCodec::Hevc,
                    color: VideoColorProfile::Sdr8Rec709,
                    stabilization: StabilizationMode::Standard,
                    ..VideoProfileRequest::default()
                },
                &limits,
            ),
            output_path: format!("{OUTPUT_DIR}/dual_cam_4k30_card3x4.mp4"),
        },
        DualCamClipJob {
            label: "dual_cam_1080p60_match_mirrored",
            kind: DualCamClipKind::TenEightyP60MatchFrameMirrored,
            initial_pip: pip(
                PipAspectRatio::MatchFrame,
                0.24,
                0.24,
                0.24,
                DualCamWindowSource::FrontInPip,
            ),
            initial_mirror_front_in_output: true,
            profile: resolve_video_profile(
                &VideoProfileRequest {
                    camera: VideoCameraRole::DualCamRearPlusFront,
                    resolution: VideoResolution::P1080,
                    fps: VideoFps::Fps60,
                    codec: VideoCodec::Hevc,
                    color: VideoColorProfile::Sdr8Rec709,
                    stabilization: StabilizationMode::Off,
                    ..VideoProfileRequest::default()
                },
                &limits,
            ),
            output_path: format!("{OUTPUT_DIR}/dual_cam_1080p60_match_mirrored.mp4"),
        },
    ]
}

pub(super) fn steps_for(kind: DualCamClipKind) -> &'static [SequenceStep] {
    match kind {
        DualCamClipKind::FourK30Card3x4WithColdUltrawide => &[
            SequenceStep::HoldDefaultTopRight,
            SequenceStep::MoveBottomLeftScale42,
            SequenceStep::SwapRearInPip,
            SequenceStep::SwapFrontAndColdUltrawide,
            SequenceStep::ReturnWide1x,
        ],
        DualCamClipKind::TenEightyP60MatchFrameMirrored => &[SequenceStep::HoldMatchFrameMirrored],
    }
}

pub(super) const fn step_duration_ms(step: SequenceStep) -> u64 {
    match step {
        SequenceStep::HoldDefaultTopRight => 2_200,
        SequenceStep::MoveBottomLeftScale42 => 2_000,
        SequenceStep::SwapRearInPip => 2_000,
        SequenceStep::SwapFrontAndColdUltrawide => 2_500,
        SequenceStep::ReturnWide1x => 2_200,
        SequenceStep::HoldMatchFrameMirrored => 4_000,
    }
}

pub(super) fn apply_sequence_step(
    context: &mut ScenarioContext<'_>,
    running: &RunningCamera,
    recorder: &ProductVideoRecorder,
    metrics: &mut ClipMetricsTracker,
    render_obs: Option<&RenderStatus>,
    step: SequenceStep,
    violations: &mut Vec<String>,
) {
    let result = match step {
        SequenceStep::HoldDefaultTopRight => recorder.update_dual_cam_pip(PipGeometry::default(), false),
        SequenceStep::MoveBottomLeftScale42 => recorder.update_dual_cam_pip(
            pip(
                PipAspectRatio::Card3x4,
                0.24,
                0.76,
                0.42,
                DualCamWindowSource::FrontInPip,
            ),
            false,
        ),
        SequenceStep::SwapRearInPip => recorder.update_dual_cam_pip(
            pip(
                PipAspectRatio::Card3x4,
                0.24,
                0.76,
                0.42,
                DualCamWindowSource::RearInPip,
            ),
            false,
        ),
        SequenceStep::SwapFrontAndColdUltrawide => {
            metrics.rear_switch_start_secondary_rendered = Some(dual_cam_diag_of(render_obs).secondary_frames_rendered);
            let res = recorder.update_dual_cam_pip(
                pip(
                    PipAspectRatio::Card3x4,
                    0.24,
                    0.76,
                    0.42,
                    DualCamWindowSource::FrontInPip,
                ),
                false,
            );
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                0.593,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
            res
        }
        SequenceStep::ReturnWide1x => {
            if let Some(start_rendered) = metrics.rear_switch_start_secondary_rendered.take() {
                metrics.secondary_frames_during_rear_switch = dual_cam_diag_of(render_obs)
                    .secondary_frames_rendered
                    .saturating_sub(start_rendered);
            }
            publish_lens_and_framing(
                context,
                running,
                LensFacing::Back,
                1.0,
                ZoomGesture::Discrete,
                StandbyDemand::NotNeeded,
            );
            Ok(())
        }
        SequenceStep::HoldMatchFrameMirrored => recorder.update_dual_cam_pip(
            pip(
                PipAspectRatio::MatchFrame,
                0.24,
                0.24,
                0.24,
                DualCamWindowSource::FrontInPip,
            ),
            true,
        ),
    };
    if let Err(err) = result {
        violations.push(format!("{step:?}: {err}"));
    }
    let _ = LockCameraSetting::Off;
    context.emit_stage("dual_cam_step", stage_fields([("step", format!("{step:?}").into())]));
}

pub(super) struct SavedClipCounters {
    pub(super) frames_composed: u64,
    pub(super) held_delta: u64,
    pub(super) promotions_delta: u64,
    pub(super) pip_encoder_delta: u64,
    pub(super) secondary_rendered_delta: u64,
    pub(super) secondary_reused_delta: u64,
    pub(super) secondary_lut_bakes_delta: u64,
    pub(super) gpu_timing: GpuTimingSummary,
}

pub(super) fn evaluate_saved_clip(
    job: &DualCamClipJob,
    saved: SavedRecording,
    metrics: &ClipMetricsTracker,
    counters: &SavedClipCounters,
    report: &mut VideoDualCamReport,
) -> DualCamClipEntry {
    report.cpu_video_frame_copies += saved.telemetry.cpu_video_frame_copies;
    report.held_transition_frames += counters.held_delta;
    report.standby_promotions += counters.promotions_delta;
    report.secondary_frames_during_rear_switch += metrics.secondary_frames_during_rear_switch;
    report.saw_ultrawide_during_dual_cam |= metrics.saw_ultrawide_during_dual_cam;

    let mut checks = vec![
        (
            saved.telemetry.bytes_written == 0 || saved.telemetry.encoded_video_frames == 0,
            format!("{}: пустой видеофайл", job.label),
        ),
        (
            counters.pip_encoder_delta == 0,
            format!("{}: композитор PiP не записал ни одного кадра в кодер", job.label),
        ),
        (
            counters.secondary_rendered_delta == 0,
            format!("{}: вторичный поток фронта не выдал ни одного кадра", job.label),
        ),
    ];

    if job.profile.capture_fps >= VideoFps::Fps50 {
        checks.push((
            counters.secondary_reused_delta == 0,
            format!(
                "{}: не было переиспользования кадра 30→60 fps (secondary_reused_ticks == 0)",
                job.label
            ),
        ));
    }

    if job.kind == DualCamClipKind::FourK30Card3x4WithColdUltrawide {
        checks.extend([
            (
                !metrics.saw_ultrawide_during_dual_cam,
                format!("{}: холодное переключение 1× → 0.6× не дошло до UltraWide", job.label),
            ),
            (
                metrics.secondary_frames_during_rear_switch == 0,
                format!(
                    "{}: фронт не продолжал рендериться во время холодной смены 0.6× ↔ 1×",
                    job.label
                ),
            ),
            (
                counters.promotions_delta > 0,
                format!(
                    "{}: standby не должен включаться в Dual-Cam (promotions={})",
                    job.label, counters.promotions_delta
                ),
            ),
        ]);
    }

    let mut entry_err = None;
    for (failed, msg) in checks {
        if failed {
            report.violations.push(msg.clone());
            if entry_err.is_none() {
                entry_err = Some(msg);
            }
        }
    }

    DualCamClipEntry {
        label: job.label,
        encoded_video_frames: saved.telemetry.encoded_video_frames,
        frames_composed: counters.frames_composed,
        pip_frames_composed_encoder_delta: counters.pip_encoder_delta,
        secondary_frames_rendered_delta: counters.secondary_rendered_delta,
        secondary_reused_ticks_delta: counters.secondary_reused_delta,
        secondary_lut_bakes_delta: counters.secondary_lut_bakes_delta,
        secondary_isp_gpu_us_last: counters.gpu_timing.secondary_isp_gpu_us_last,
        primary_video_isp_gpu_us_last: counters.gpu_timing.primary_video_isp_gpu_us_last,
        frame_total_p50_ms: counters.gpu_timing.frame_total_p50_ms,
        frame_total_p95_ms: counters.gpu_timing.frame_total_p95_ms,
        denoise_gpu_p50_ms: counters.gpu_timing.denoise_gpu_p50_ms,
        denoise_gpu_p95_ms: counters.gpu_timing.denoise_gpu_p95_ms,
        held_transition_frames_delta: counters.held_delta,
        secondary_frames_during_rear_switch: metrics.secondary_frames_during_rear_switch,
        saw_ultrawide_during_dual_cam: metrics.saw_ultrawide_during_dual_cam,
        standby_promotions_delta: counters.promotions_delta,
        cpu_video_frame_copies: saved.telemetry.cpu_video_frame_copies,
        file_size_bytes: saved.telemetry.bytes_written,
        file_path: saved.file_path.unwrap_or_else(|| job.output_path.clone()),
        error: entry_err,
    }
}

pub(super) fn failed_clip_entry(
    job: &DualCamClipJob,
    counters: &SavedClipCounters,
    metrics: &ClipMetricsTracker,
    msg: String,
) -> DualCamClipEntry {
    DualCamClipEntry {
        label: job.label,
        encoded_video_frames: 0,
        frames_composed: counters.frames_composed,
        pip_frames_composed_encoder_delta: counters.pip_encoder_delta,
        secondary_frames_rendered_delta: counters.secondary_rendered_delta,
        secondary_reused_ticks_delta: counters.secondary_reused_delta,
        secondary_lut_bakes_delta: counters.secondary_lut_bakes_delta,
        secondary_isp_gpu_us_last: counters.gpu_timing.secondary_isp_gpu_us_last,
        primary_video_isp_gpu_us_last: counters.gpu_timing.primary_video_isp_gpu_us_last,
        frame_total_p50_ms: counters.gpu_timing.frame_total_p50_ms,
        frame_total_p95_ms: counters.gpu_timing.frame_total_p95_ms,
        denoise_gpu_p50_ms: counters.gpu_timing.denoise_gpu_p50_ms,
        denoise_gpu_p95_ms: counters.gpu_timing.denoise_gpu_p95_ms,
        held_transition_frames_delta: counters.held_delta,
        secondary_frames_during_rear_switch: metrics.secondary_frames_during_rear_switch,
        saw_ultrawide_during_dual_cam: metrics.saw_ultrawide_during_dual_cam,
        standby_promotions_delta: counters.promotions_delta,
        cpu_video_frame_copies: 0,
        file_size_bytes: 0,
        file_path: job.output_path.clone(),
        error: Some(msg),
    }
}
