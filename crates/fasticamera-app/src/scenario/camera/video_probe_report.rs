//! Отчёт и сводка измерительной пробы видео 06a.

use std::collections::BTreeMap;

use render_loop::viewfinder::{
    VideoDenoiseProfile, VideoProbeChainMode, VideoProbeCommandLog, VideoProbeSinkDiagnostics,
};
use serde::Serialize;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_probe::{VideoProbeOutcome, VideoProbeTrackStats};

use super::engine_watch::RunFailure;
use super::video_render_integrity::RenderRecordingIntegrity;
use super::viewfinder_metrics::{GpuTimeMs, round2};
use crate::power_measurement::{AbRejection, ThermalSnapshot};
use crate::video_probe_config::{VideoProbeConfig, VideoProbeRunMode};

/// Разница между `SENSOR_TIMESTAMP` сенсора (ушедшим в `VK_GOOGLE_display_timing`) и `PTS` кадров на выходе кодера.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoProbePtsDiffSummary {
    pub samples: usize,
    pub max_abs_diff_us: u64,
    pub p95_abs_diff_us: u64,
    pub mean_diff_us: f64,
}

impl VideoProbePtsDiffSummary {
    /// Сопоставляет метки сенсора (`CLOCK_BOOTTIME`, нс) с `video_raw_pts_us` по ближайшему значению.
    pub fn compute(submitted_sensor_ns: &[i64], video_raw_pts_us: &[i64]) -> Option<Self> {
        if submitted_sensor_ns.is_empty() || video_raw_pts_us.is_empty() {
            return None;
        }
        let mut submitted_us: Vec<i64> = submitted_sensor_ns.iter().map(|&ns| ns / 1_000).collect();
        submitted_us.sort_unstable();
        let mut abs_diffs = Vec::with_capacity(video_raw_pts_us.len());
        let mut signed_sum: i128 = 0;
        for &raw_us in video_raw_pts_us {
            let pos = submitted_us.partition_point(|&v| v < raw_us);
            let best_signed = match (
                pos.checked_sub(1).and_then(|i| submitted_us.get(i)),
                submitted_us.get(pos),
            ) {
                (Some(&left), Some(&right)) => {
                    if (raw_us - left).abs() <= (right - raw_us).abs() {
                        raw_us - left
                    } else {
                        raw_us - right
                    }
                }
                (Some(&left), None) => raw_us - left,
                (None, Some(&right)) => raw_us - right,
                (None, None) => continue,
            };
            abs_diffs.push(best_signed.unsigned_abs());
            signed_sum += i128::from(best_signed);
        }
        if abs_diffs.is_empty() {
            return None;
        }
        let samples = abs_diffs.len();
        abs_diffs.sort_unstable();
        let p95_idx = ((samples * 95) / 100).min(samples - 1);
        Some(Self {
            samples,
            max_abs_diff_us: *abs_diffs.last().unwrap_or(&0),
            p95_abs_diff_us: abs_diffs[p95_idx],
            mean_diff_us: round2((signed_sum as f64) / (samples as f64)),
        })
    }
}

/// Метка подсказки владельцу хлопнуть в ладоши для ручной проверки рассинхрона A/V.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClapPromptMark {
    pub label: &'static str,
    pub boottime_ns: i64,
    pub elapsed_ms: u64,
}

/// Минутный снимок длинного прогона видеопробы.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoProbeMinuteSnapshot {
    pub minute: u32,
    pub sensor_fps: f64,
    pub frames_composed: u64,
    pub drops_total: u64,
    pub isp_p50_ms: Option<f64>,
    pub frame_total_p95_ms: Option<f64>,
    pub thermal_status: Option<ThermalStatus>,
    pub thermal_headroom: Option<f32>,
    pub battery_current_ma: Option<f64>,
}

/// Времена GPU на конце прогона.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct VideoProbeGpuSummary {
    pub isp: Option<GpuTimeMs>,
    pub compose: Option<GpuTimeMs>,
    pub frame_total: Option<GpuTimeMs>,
}

/// Сводка A/B-замера тока батареи для режима `ab_power`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoProbeAbReport {
    pub pairs_completed: usize,
    pub verdict: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contribution_ma: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread_ma: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_mean_ma: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_mean_ma: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_gpu_frame_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_gpu_frame_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_isp_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_isp_p50_ms: Option<f64>,
    pub on_frames_composed: u64,
    pub on_drops_total: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejection: Option<AbRejection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_error: Option<String>,
}

/// Все собранные наблюдения сценария `video-probe` до оценки вердикта.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoProbeObservation {
    pub mode: VideoProbeRunMode,
    pub chain_mode: VideoProbeChainMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_denoise_profile: Option<VideoDenoiseProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_output_extent: Option<[u32; 2]>,
    pub unified_frames_rendered: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_isp_gpu_us_last: Option<u64>,
    pub codec: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub audio: bool,
    pub keep_file: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_failure: Option<RunFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<VideoProbeOutcome>,
    pub display_timing_supported: bool,
    pub frames_submitted_to_surface: u64,
    pub video_frames_encoded: u64,
    pub audio_samples_encoded: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_boottime_ns: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_first_pts_us: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_last_pts_us: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_first_pts_us: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_last_pts_us: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_timestamp_ok: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_timestamp_fallback: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensor_to_video_pts_diff: Option<VideoProbePtsDiffSummary>,
    pub dropped_frames_total: u64,
    pub drop_ratio: f64,
    pub drops_by_reason: BTreeMap<String, u64>,
    pub sensor_fps_end: f64,
    pub gpu_times: VideoProbeGpuSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_end: Option<ThermalSnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub minutes: Vec<VideoProbeMinuteSnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clap_marks: Vec<ClapPromptMark>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ab_power: Option<VideoProbeAbReport>,
    /// Счётчики целостности записи рендера и итог её старта (старт сдвинут? кадры без источника? утечки?).
    pub render_integrity: RenderRecordingIntegrity,
}

impl VideoProbeObservation {
    /// Базовая заготовка отчёта из конфига пробы.
    pub fn from_config(config: &VideoProbeConfig) -> Self {
        Self {
            mode: config.mode,
            chain_mode: config.chain_mode,
            video_denoise_profile: None,
            video_output_extent: None,
            unified_frames_rendered: 0,
            video_isp_gpu_us_last: None,
            codec: config.resolved_codec_name(),
            format: match config.format {
                crate::video_probe_config::VideoProbeFormatSetting::Hlg10 => "hlg10".to_owned(),
                crate::video_probe_config::VideoProbeFormatSetting::Sdr8 => "sdr8".to_owned(),
            },
            width: config.width,
            height: config.height,
            fps: config.fps,
            audio: config.audio,
            keep_file: config.keep_file,
            output_path: None,
            camera_failure: None,
            setup_error: None,
            outcome: None,
            display_timing_supported: false,
            frames_submitted_to_surface: 0,
            video_frames_encoded: 0,
            audio_samples_encoded: 0,
            origin_boottime_ns: None,
            video_first_pts_us: None,
            video_last_pts_us: None,
            audio_first_pts_us: None,
            audio_last_pts_us: None,
            audio_timestamp_ok: None,
            audio_timestamp_fallback: None,
            sensor_to_video_pts_diff: None,
            dropped_frames_total: 0,
            drop_ratio: 0.0,
            drops_by_reason: BTreeMap::new(),
            sensor_fps_end: 0.0,
            gpu_times: VideoProbeGpuSummary::default(),
            thermal_end: None,
            minutes: Vec::new(),
            clap_marks: Vec::new(),
            ab_power: None,
            render_integrity: RenderRecordingIntegrity::default(),
        }
    }

    /// Переносит диагностику видеоприёмника рендера в наблюдения пробы.
    pub(super) fn apply_sink_diagnostics(&mut self, vp: &VideoProbeSinkDiagnostics, baseline_composed: u64) {
        self.frames_submitted_to_surface = vp.frames_composed.saturating_sub(baseline_composed);
        self.display_timing_supported = vp.display_timing_supported;
        self.chain_mode = vp.chain_mode.unwrap_or(self.chain_mode);
        self.video_denoise_profile = vp.video_denoise_profile;
        self.video_output_extent = vp.video_output_extent.map(|e| [e.width, e.height]);
        self.unified_frames_rendered = vp.unified_frames_rendered;
        self.video_isp_gpu_us_last = vp.video_isp_gpu_us_last;
        self.render_integrity = RenderRecordingIntegrity::of(vp);
    }

    /// Переносит статистику дорожек из `MediaCodec` + `MediaMuxer` и сопоставляет PTS с метками сенсора.
    pub fn apply_track_stats(&mut self, stats: &VideoProbeTrackStats, submitted_sensor_ns: &[i64]) {
        self.video_frames_encoded = stats.encoded_video_frames;
        self.audio_samples_encoded = stats.encoded_audio_frames;
        self.origin_boottime_ns = stats.origin_boottime_ns;
        self.video_first_pts_us = stats.video_first_pts_us;
        self.video_last_pts_us = stats.video_last_pts_us;
        self.audio_first_pts_us = stats.audio_first_pts_us;
        self.audio_last_pts_us = stats.audio_last_pts_us;
        self.audio_timestamp_ok = Some(stats.audio_timestamps_available);
        self.audio_timestamp_fallback = Some(stats.audio_timestamps_unavailable);
        self.sensor_to_video_pts_diff = VideoProbePtsDiffSummary::compute(submitted_sensor_ns, &stats.video_raw_pts_us);
    }
}

/// Число завершённых команд видеопробы в статусе рендера.
pub(super) fn cmd_total(log: &VideoProbeCommandLog) -> u64 {
    crate::video_recording::render_confirm::handled_commands(log)
}

/// Сумма всех зафиксированных пропусков в диагностике приёмника рендера.
pub(super) fn probe_drops_total(vp: &VideoProbeSinkDiagnostics) -> u64 {
    vp.drops_camera_lost + vp.drops_encoder_busy + vp.drops_encoder_error + vp.drops_render_not_live
}

/// Удаляет временный MP4-файл прогона, если пользователь не просил его сохранить (`keep_file = false`).
pub(super) fn cleanup_probe_file(path: Option<&str>, keep_file: bool) {
    if keep_file {
        return;
    }
    if let Some(path) = path
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(target: "fasticamera::scenario::video_probe", %error, path, "не удалось удалить временный MP4 видеопробы");
    }
}

/// Частота файла сценария видеопробы как `VideoFps` (`None` — частота, которую видеопуть не пишет).
pub(super) fn scenario_video_fps(fps: u32) -> Option<video_contract::VideoFps> {
    use video_contract::VideoFps;
    [
        VideoFps::Fps24,
        VideoFps::Fps30,
        VideoFps::Fps50,
        VideoFps::Fps60,
        VideoFps::Fps120,
    ]
    .into_iter()
    .find(|candidate| candidate.as_u32() == fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pts_diff_summary_matches_sensor_timestamps_accurately() {
        let submitted = [1_000_000_000_i64, 1_016_667_000, 1_033_333_000];
        let raw_pts = [1_000_000_i64, 1_016_670, 1_033_333];
        let diff = VideoProbePtsDiffSummary::compute(&submitted, &raw_pts).expect("diff");
        assert_eq!(diff.samples, 3);
        assert_eq!(diff.max_abs_diff_us, 3);
    }

    #[test]
    fn sink_diagnostics_propagate_chain_mode_and_unified_telemetry() {
        let cfg = VideoProbeConfig::default();
        let mut obs = VideoProbeObservation::from_config(&cfg);
        assert_eq!(obs.chain_mode, VideoProbeChainMode::UnifiedVideoIsp);
        assert_eq!(obs.unified_frames_rendered, 0);

        let vp = VideoProbeSinkDiagnostics {
            frames_composed: 120,
            display_timing_supported: true,
            chain_mode: Some(VideoProbeChainMode::UnifiedVideoIsp),
            video_denoise_profile: Some(VideoDenoiseProfile::Video4k60),
            video_output_extent: Some(render_loop::viewfinder::VideoProbeTargetExtent {
                width: 3840,
                height: 2160,
            }),
            unified_frames_rendered: 118,
            video_isp_gpu_us_last: Some(2_450),
            ..VideoProbeSinkDiagnostics::default()
        };
        obs.apply_sink_diagnostics(&vp, 2);
        assert_eq!(obs.frames_submitted_to_surface, 118);
        assert_eq!(obs.video_denoise_profile, Some(VideoDenoiseProfile::Video4k60));
        assert_eq!(obs.video_output_extent, Some([3840, 2160]));
        assert_eq!(obs.unified_frames_rendered, 118);
        assert_eq!(obs.video_isp_gpu_us_last, Some(2_450));
    }

    #[test]
    fn render_integrity_counters_and_recording_start_reach_the_probe_report() {
        let mut obs = VideoProbeObservation::from_config(&VideoProbeConfig::default());
        let vp = VideoProbeSinkDiagnostics {
            recording_start: Some(render_loop::viewfinder::RecordingStartReport {
                requested_ns: 500,
                effective_ns: 900,
                gap_frames: 2,
                first_frame_sensor_ts_ns: Some(910),
            }),
            source_unavailable_frames: 4,
            step_rings_leaked: 1,
            ..VideoProbeSinkDiagnostics::default()
        };
        obs.apply_sink_diagnostics(&vp, 0);
        let start = obs.render_integrity.recording_start.expect("итог старта");
        assert_eq!((start.effective_ns, start.gap_frames), (900, 2));
        assert_eq!(obs.render_integrity.source_unavailable_frames, 4);
        assert_eq!(obs.render_integrity.step_rings_leaked, 1);
        let json = serde_json::to_value(&obs).expect("json");
        assert_eq!(json["render_integrity"]["source_unavailable_frames"], 4);
    }
}
