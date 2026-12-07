//! Подготовка входа и разбор ответов Kotlin-рекордера [`VideoMediaCodecBridge`].
//!
//! Нейтральный модуль (собирается и тестируется на ПК).

use std::time::Duration;

use serde::Deserialize;
use shell_contract::video_recorder::{
    VideoAudioTrackSpec, VideoCodecKind, VideoOutputTarget, VideoRecorderColor, VideoRecorderFailure,
    VideoRecorderSpec, VideoRecorderStats,
};

/// Имя аппаратного кодека Qualcomm на `CPH2447` под профиль видео.
pub fn hardware_codec_name(
    codec: VideoCodecKind,
    color: VideoRecorderColor,
) -> Result<&'static str, VideoRecorderFailure> {
    match (codec, color) {
        (VideoCodecKind::Hevc, VideoRecorderColor::Hdr10Hlg) => Ok("c2.qti.hevc.encoder.hdr"),
        (VideoCodecKind::Hevc, VideoRecorderColor::Sdr8Bt709) => Ok("c2.qti.hevc.encoder"),
        (VideoCodecKind::H264, VideoRecorderColor::Sdr8Bt709) => Ok("c2.qti.avc.encoder"),
        (VideoCodecKind::H264, VideoRecorderColor::Hdr10Hlg) => Err(VideoRecorderFailure::EncoderStartFailed {
            reason: "H.264 не поддерживает 10-битный HDR".to_owned(),
        }),
    }
}

/// Проверенные параметры `VideoMediaCodecBridge.open(...)` для JNI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRecorderJniRequest {
    pub use_media_store: bool,
    pub display_name: String,
    pub relative_path: String,
    pub file_path: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate_bps: i32,
    pub i_frame_interval_s: i32,
    pub orientation_hint_degrees: i32,
    pub codec_name: String,
    pub use_hevc: bool,
    pub ten_bit_hlg: bool,
    pub audio_enabled: bool,
    pub audio_sample_rate: i32,
    pub audio_channels: i32,
    pub audio_bitrate_bps: i32,
    pub initial_mute_ms: i32,
}

/// Проверяет [`VideoRecorderSpec`] перед переходом через JNI.
pub fn prepare_video_recorder_request(
    spec: &VideoRecorderSpec,
) -> Result<VideoRecorderJniRequest, VideoRecorderFailure> {
    let codec_name = hardware_codec_name(spec.codec, spec.color)?.to_owned();
    let (use_media_store, display_name, relative_path, file_path) = match &spec.target {
        VideoOutputTarget::MediaStore {
            display_name,
            relative_path,
        } => {
            if display_name.trim().is_empty() || relative_path.trim().is_empty() {
                return Err(VideoRecorderFailure::EncoderStartFailed {
                    reason: "пустое имя файла или каталог MediaStore".to_owned(),
                });
            }
            (true, display_name.clone(), relative_path.clone(), String::new())
        }
        VideoOutputTarget::FilePath { path } => {
            if path.trim().is_empty() {
                return Err(VideoRecorderFailure::EncoderStartFailed {
                    reason: "пустой путь выходного MP4".to_owned(),
                });
            }
            (false, String::new(), String::new(), path.clone())
        }
    };

    let positive = |val: u32, name: &str| -> Result<i32, VideoRecorderFailure> {
        i32::try_from(val)
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| VideoRecorderFailure::EncoderStartFailed {
                reason: format!("{name} вне 1..={}: {val}", i32::MAX),
            })
    };

    let width = positive(spec.width, "ширина")?;
    let height = positive(spec.height, "высота")?;
    let fps = positive(spec.fps, "fps")?;
    let bitrate_bps = positive(spec.bitrate_bps, "bitrate_bps")?;
    let i_frame_interval_s = positive(spec.i_frame_interval_s, "i_frame_interval_s")?;
    if !matches!(spec.orientation_hint_degrees, 0 | 90 | 180 | 270) {
        return Err(VideoRecorderFailure::EncoderStartFailed {
            reason: format!("orientation_hint {} вне 0/90/180/270", spec.orientation_hint_degrees),
        });
    }

    let (audio_enabled, audio_sample_rate, audio_channels, audio_bitrate_bps, initial_mute_ms) = match spec.audio {
        VideoAudioTrackSpec::Disabled => (false, 48_000, 2, 192_000, 0),
        VideoAudioTrackSpec::Aac {
            sample_rate_hz,
            channel_count,
            bitrate_bps,
            initial_mute_ms,
        } => (
            true,
            positive(sample_rate_hz, "audio sample_rate_hz")?,
            positive(u32::from(channel_count), "audio channel_count")?,
            positive(bitrate_bps, "audio bitrate_bps")?,
            i32::try_from(initial_mute_ms).unwrap_or(i32::MAX),
        ),
    };

    Ok(VideoRecorderJniRequest {
        use_media_store,
        display_name,
        relative_path,
        file_path,
        width,
        height,
        fps,
        bitrate_bps,
        i_frame_interval_s,
        orientation_hint_degrees: i32::from(spec.orientation_hint_degrees),
        codec_name,
        use_hevc: matches!(spec.codec, VideoCodecKind::Hevc),
        ten_bit_hlg: matches!(spec.color, VideoRecorderColor::Hdr10Hlg),
        audio_enabled,
        audio_sample_rate,
        audio_channels,
        audio_bitrate_bps,
        initial_mute_ms,
    })
}

/// Таймаут завершения для JNI в мс (минимум 1 мс).
pub fn finish_timeout_millis(timeout: Duration) -> i64 {
    i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX).max(1)
}

#[derive(Debug, Deserialize)]
struct RawRecorderStats {
    media_uri: Option<String>,
    file_path: Option<String>,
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

/// Разбирает JSON статистики из `ProductVideoSession.finish`.
pub fn parse_recorder_stats(json: &str) -> Result<VideoRecorderStats, VideoRecorderFailure> {
    let raw: RawRecorderStats = serde_json::from_str(json).map_err(|error| VideoRecorderFailure::Platform {
        reason: format!("неверный JSON статистики видеозаписи: {error}"),
    })?;
    Ok(VideoRecorderStats {
        media_uri: raw.media_uri,
        file_path: raw.file_path,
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

/// Классифицирует текстовый сбой из `ProductVideoSession.pollFailure()` или исключения `open`/`finish`.
pub fn classify_recorder_failure(message: &str, during_open: bool) -> VideoRecorderFailure {
    if message.contains("AudioPermissionMissingException") || message.contains("RECORD_AUDIO") {
        return VideoRecorderFailure::AudioPermissionDenied;
    }
    if message.contains("StorageFullException")
        || message.starts_with("STORAGE_FULL:")
        || message.contains("ENOSPC")
        || message.contains("No space")
    {
        let reason = message.strip_prefix("STORAGE_FULL:").unwrap_or(message).to_owned();
        return VideoRecorderFailure::StorageFull { reason };
    }
    if message.contains("AudioInitException") {
        return VideoRecorderFailure::AudioInitFailed {
            reason: message.to_owned(),
        };
    }
    if let Some(rest) = message.strip_prefix("MUXER_FAILED:") {
        return VideoRecorderFailure::MuxerFailed {
            reason: rest.to_owned(),
        };
    }
    if let Some(rest) = message.strip_prefix("ENCODER_FAILED_MID_STREAM:") {
        return VideoRecorderFailure::EncoderFailedMidStream {
            reason: rest.to_owned(),
        };
    }
    if during_open {
        VideoRecorderFailure::EncoderStartFailed {
            reason: message.to_owned(),
        }
    } else {
        VideoRecorderFailure::EncoderFailedMidStream {
            reason: message.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec() -> VideoRecorderSpec {
        VideoRecorderSpec {
            target: VideoOutputTarget::MediaStore {
                display_name: "VID_20261207_120000.mp4".to_owned(),
                relative_path: "DCIM/Camera".to_owned(),
            },
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_bps: 60_000_000,
            i_frame_interval_s: 1,
            orientation_hint_degrees: 90,
            codec: VideoCodecKind::Hevc,
            color: VideoRecorderColor::Sdr8Bt709,
            audio: VideoAudioTrackSpec::Aac {
                sample_rate_hz: 48_000,
                channel_count: 2,
                bitrate_bps: 192_000,
                initial_mute_ms: 250,
            },
        }
    }

    #[test]
    fn validates_codec_color_and_target_combinations() {
        let hevc = prepare_video_recorder_request(&sample_spec()).expect("hevc sdr");
        assert!(hevc.use_media_store);
        assert!(hevc.use_hevc);
        assert!(!hevc.ten_bit_hlg);
        assert_eq!(hevc.codec_name, "c2.qti.hevc.encoder");
        assert_eq!(hevc.initial_mute_ms, 250);

        let mut h264_sdr = sample_spec();
        h264_sdr.codec = VideoCodecKind::H264;
        let avc = prepare_video_recorder_request(&h264_sdr).expect("h264 sdr");
        assert!(!avc.use_hevc);
        assert_eq!(avc.codec_name, "c2.qti.avc.encoder");

        let mut h264_hdr = sample_spec();
        h264_hdr.codec = VideoCodecKind::H264;
        h264_hdr.color = VideoRecorderColor::Hdr10Hlg;
        assert!(matches!(
            prepare_video_recorder_request(&h264_hdr),
            Err(VideoRecorderFailure::EncoderStartFailed { .. })
        ));
    }

    #[test]
    fn parses_stats_json_with_media_uri() {
        let json = r#"{
            "media_uri": "content://media/external/video/media/99",
            "file_path": null,
            "encoded_video_frames": 180,
            "encoded_video_bytes": 9000000,
            "video_key_frames": 3,
            "video_first_pts_us": 0,
            "video_last_pts_us": 2983333,
            "video_raw_pts_us": [1000, 17667],
            "encoded_audio_frames": 140,
            "encoded_audio_bytes": 70000,
            "audio_first_pts_us": 500,
            "audio_last_pts_us": 2990000,
            "audio_timestamps_available": 139,
            "audio_timestamps_unavailable": 1,
            "origin_boottime_ns": 1000000,
            "reached_eos": true,
            "file_size_bytes": 9100000
        }"#;
        let parsed = parse_recorder_stats(json).expect("stats");
        assert_eq!(
            parsed.media_uri.as_deref(),
            Some("content://media/external/video/media/99")
        );
        assert!(parsed.reached_eos);
    }
}
