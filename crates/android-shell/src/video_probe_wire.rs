//! Подготовка входа и разбор ответов Kotlin-рекордера видеопробы 06a (`VideoProbeRecorder.kt`).
//!
//! Нейтральный модуль (собирается и тестируется на ПК).

use std::time::Duration;

use serde::Deserialize;
use shell_contract::video_probe::{VideoProbeAudioMode, VideoProbeFailure, VideoProbeSpec, VideoProbeTrackStats};

use crate::encoder_operating_rate::EncoderOperatingRate;

/// Проверенные параметры `VideoProbeRecorder.open(...)` для JNI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoProbeJniRequest {
    pub output_path: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    /// Рабочая частота кодера, к/с (`KEY_OPERATING_RATE`): уже посчитана по `fps` и запасу запуска.
    pub operating_rate_fps: i32,
    pub bitrate_bps: i32,
    pub i_frame_interval_s: i32,
    pub orientation_hint_degrees: i32,
    pub codec_name: String,
    pub ten_bit_hlg: bool,
    pub audio_enabled: bool,
    pub audio_sample_rate: i32,
    pub audio_channels: i32,
    pub audio_bitrate_bps: i32,
}

/// Проверяет `VideoProbeSpec` перед переходом через JNI. `encoder_operating_rate` — запас рабочей частоты кодера из
/// конфига запуска: по нему здесь считается число для `KEY_OPERATING_RATE`.
pub fn prepare_video_probe_request(
    spec: &VideoProbeSpec,
    encoder_operating_rate: EncoderOperatingRate,
) -> Result<VideoProbeJniRequest, VideoProbeFailure> {
    if spec.output_path.trim().is_empty() {
        return Err(VideoProbeFailure::EncoderStartFailed {
            reason: "пустой путь выходного MP4".to_owned(),
        });
    }
    let positive = |val: u32, name: &str| -> Result<i32, VideoProbeFailure> {
        i32::try_from(val)
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| VideoProbeFailure::EncoderStartFailed {
                reason: format!("{name} вне 1..={}: {val}", i32::MAX),
            })
    };
    let width = positive(spec.width, "ширина")?;
    let height = positive(spec.height, "высота")?;
    let fps = positive(spec.fps, "fps")?;
    let bitrate_bps = positive(spec.bitrate_bps, "bitrate_bps")?;
    let i_frame_interval_s = positive(spec.i_frame_interval_s, "i_frame_interval_s")?;
    if !matches!(spec.orientation_hint_degrees, 0 | 90 | 180 | 270) {
        return Err(VideoProbeFailure::EncoderStartFailed {
            reason: format!("orientation_hint {} вне 0/90/180/270", spec.orientation_hint_degrees),
        });
    }
    let (audio_enabled, audio_sample_rate, audio_channels, audio_bitrate_bps) = match spec.audio {
        VideoProbeAudioMode::Disabled => (false, 48_000, 2, 192_000),
        VideoProbeAudioMode::Aac {
            sample_rate_hz,
            channel_count,
            bitrate_bps,
        } => (
            true,
            positive(sample_rate_hz, "audio sample_rate_hz")?,
            positive(u32::from(channel_count), "audio channel_count")?,
            positive(bitrate_bps, "audio bitrate_bps")?,
        ),
    };
    Ok(VideoProbeJniRequest {
        output_path: spec.output_path.clone(),
        width,
        height,
        fps,
        operating_rate_fps: encoder_operating_rate.operating_rate_for(fps),
        bitrate_bps,
        i_frame_interval_s,
        orientation_hint_degrees: i32::from(spec.orientation_hint_degrees),
        codec_name: spec.profile.codec_name().to_owned(),
        ten_bit_hlg: spec.profile.is_ten_bit_hlg(),
        audio_enabled,
        audio_sample_rate,
        audio_channels,
        audio_bitrate_bps,
    })
}

/// Таймаут завершения для JNI в мс (минимум 1 мс).
pub fn finish_timeout_millis(timeout: Duration) -> i64 {
    i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX).max(1)
}

#[derive(Debug, Deserialize)]
struct RawTrackStats {
    encoded_video_frames: u64,
    encoded_video_bytes: u64,
    video_key_frames: u64,
    video_first_pts_us: Option<i64>,
    video_last_pts_us: Option<i64>,
    video_raw_pts_us: Vec<i64>,
    encoded_audio_frames: u64,
    encoded_audio_bytes: u64,
    audio_first_pts_us: Option<i64>,
    audio_last_pts_us: Option<i64>,
    audio_timestamps_available: u64,
    audio_timestamps_unavailable: u64,
    origin_boottime_ns: Option<i64>,
    reached_eos: bool,
    file_size_bytes: u64,
}

/// Разбирает JSON статистики из `VideoProbeSession.finish`.
pub fn parse_track_stats(json: &str) -> Result<VideoProbeTrackStats, VideoProbeFailure> {
    let raw: RawTrackStats = serde_json::from_str(json).map_err(|error| VideoProbeFailure::Platform {
        reason: format!("неверный JSON статистики видеопробы: {error}"),
    })?;
    Ok(VideoProbeTrackStats {
        encoded_video_frames: raw.encoded_video_frames,
        encoded_video_bytes: raw.encoded_video_bytes,
        video_key_frames: raw.video_key_frames,
        video_first_pts_us: raw.video_first_pts_us,
        video_last_pts_us: raw.video_last_pts_us,
        video_raw_pts_us: raw.video_raw_pts_us,
        encoded_audio_frames: raw.encoded_audio_frames,
        encoded_audio_bytes: raw.encoded_audio_bytes,
        audio_first_pts_us: raw.audio_first_pts_us,
        audio_last_pts_us: raw.audio_last_pts_us,
        audio_timestamps_available: raw.audio_timestamps_available,
        audio_timestamps_unavailable: raw.audio_timestamps_unavailable,
        origin_boottime_ns: raw.origin_boottime_ns,
        reached_eos: raw.reached_eos,
        file_size_bytes: raw.file_size_bytes,
    })
}

/// Классифицирует текстовый сбой из `VideoProbeSession.pollFailure()` или исключения `open`/`finish`.
pub fn classify_probe_failure(message: &str, during_open: bool) -> VideoProbeFailure {
    if message.contains("AudioPermissionMissingException") || message.contains("RECORD_AUDIO") {
        return VideoProbeFailure::AudioPermissionDenied;
    }
    if message.contains("StorageFullException")
        || message.starts_with("STORAGE_FULL:")
        || message.contains("ENOSPC")
        || message.contains("No space")
    {
        let reason = message.strip_prefix("STORAGE_FULL:").unwrap_or(message).to_owned();
        return VideoProbeFailure::StorageFull { reason };
    }
    if message.contains("AudioInitException") {
        return VideoProbeFailure::AudioInitFailed {
            reason: message.to_owned(),
        };
    }
    if let Some(rest) = message.strip_prefix("MUXER_FAILED:") {
        return VideoProbeFailure::MuxerFailed {
            reason: rest.to_owned(),
        };
    }
    if let Some(rest) = message.strip_prefix("ENCODER_FAILED_MID_STREAM:") {
        return VideoProbeFailure::EncoderFailedMidStream {
            reason: rest.to_owned(),
        };
    }
    if during_open {
        VideoProbeFailure::EncoderStartFailed {
            reason: message.to_owned(),
        }
    } else {
        VideoProbeFailure::EncoderFailedMidStream {
            reason: message.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shell_contract::video_probe::VideoProbeCodecProfile;

    fn sample_spec() -> VideoProbeSpec {
        VideoProbeSpec {
            output_path: "/data/local/tmp/test.mp4".to_owned(),
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_bps: 100_000_000,
            i_frame_interval_s: 1,
            orientation_hint_degrees: 90,
            profile: VideoProbeCodecProfile::Hevc10BitHlg {
                codec_name: "c2.qti.hevc.encoder.hdr".to_owned(),
            },
            audio: VideoProbeAudioMode::Aac {
                sample_rate_hz: 48_000,
                channel_count: 2,
                bitrate_bps: 192_000,
            },
        }
    }

    #[test]
    fn prepares_valid_spec_and_rejects_bad_dimensions() {
        let req = prepare_video_probe_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("valid");
        assert!(req.ten_bit_hlg);
        assert!(req.audio_enabled);
        assert_eq!((req.width, req.height, req.fps), (3840, 2160, 60));

        let mut bad = sample_spec();
        bad.width = 0;
        assert!(matches!(
            prepare_video_probe_request(&bad, EncoderOperatingRate::MatchesFrameRate),
            Err(VideoProbeFailure::EncoderStartFailed { .. })
        ));
    }

    #[test]
    fn the_operating_rate_follows_the_file_rate_by_default_and_the_launch_percent_when_raised() {
        let default_request =
            prepare_video_probe_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("умолчание");
        assert_eq!(default_request.operating_rate_fps, 60);

        let raised = EncoderOperatingRate::from_percent(200).expect("200% допустимо");
        let raised_request = prepare_video_probe_request(&sample_spec(), raised).expect("запас 200%");
        assert_eq!(raised_request.fps, 60, "частота файла запасом не меняется");
        assert_eq!(raised_request.operating_rate_fps, 120);
    }

    #[test]
    fn parses_stats_json_and_classifies_failures() {
        let json = r#"{
            "encoded_video_frames": 300,
            "encoded_video_bytes": 12000000,
            "video_key_frames": 5,
            "video_first_pts_us": 0,
            "video_last_pts_us": 4983333,
            "video_raw_pts_us": [1000, 17667],
            "encoded_audio_frames": 234,
            "encoded_audio_bytes": 120000,
            "audio_first_pts_us": 2000,
            "audio_last_pts_us": 4990000,
            "audio_timestamps_available": 230,
            "audio_timestamps_unavailable": 4,
            "origin_boottime_ns": 1000000,
            "reached_eos": true,
            "file_size_bytes": 12200000
        }"#;
        let parsed = parse_track_stats(json).expect("json");
        assert_eq!(parsed.encoded_video_frames, 300);
        assert_eq!(parsed.video_raw_pts_us, vec![1000, 17667]);
        assert_eq!(parsed.audio_timestamps_available, 230);
        assert!(parsed.reached_eos);

        assert!(matches!(
            classify_probe_failure("STORAGE_FULL:ENOSPC", false),
            VideoProbeFailure::StorageFull { .. }
        ));
        assert!(matches!(
            classify_probe_failure("ENCODER_FAILED_MID_STREAM:codec died", false),
            VideoProbeFailure::EncoderFailedMidStream { .. }
        ));
        assert!(matches!(
            classify_probe_failure("AudioPermissionMissingException: denied", true),
            VideoProbeFailure::AudioPermissionDenied
        ));
        assert!(matches!(
            classify_probe_failure("CodecException", true),
            VideoProbeFailure::EncoderStartFailed { .. }
        ));
    }
}
