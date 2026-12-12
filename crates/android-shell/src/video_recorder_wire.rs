//! Подготовка входа и разбор ответов Kotlin-рекордера [`VideoMediaCodecBridge`].
//!
//! Нейтральный модуль (собирается и тестируется на ПК).

use std::time::Duration;

use serde::Deserialize;
use shell_contract::video_recorder::{
    VideoAudioTrackSpec, VideoCodecKind, VideoOutputTarget, VideoRecorderColor, VideoRecorderFailure,
    VideoRecorderSpec, VideoRecorderStats,
};

use crate::encoder_experiment::{EncoderExperiment, EncoderMaxBFrames, EncoderMuxerWrite};
use crate::encoder_operating_rate::EncoderOperatingRate;

/// Коды целевого места сохранения (`SafStorageBridge.TARGET_MODE_*`).
pub const TARGET_MODE_MEDIA_STORE: i32 = 0;
pub const TARGET_MODE_FILE_PATH: i32 = 1;
pub const TARGET_MODE_SAF_TREE: i32 = 2;

/// Коды цветового профиля на JNI-шве `VideoMediaCodecBridge.open(...)`.
pub const COLOR_MODE_SDR8: i32 = 0;
pub const COLOR_MODE_HLG10: i32 = 1;
pub const COLOR_MODE_PQ10: i32 = 2;
pub const COLOR_MODE_ACESCCT10: i32 = 3;

/// Коды режима аудио на JNI-шве `VideoMediaCodecBridge.open(...)`.
pub const AUDIO_MODE_DISABLED: i32 = 0;
pub const AUDIO_MODE_INTERNAL_RECORD: i32 = 1;
pub const AUDIO_MODE_EXTERNAL_AAC_PCM: i32 = 2;
pub const AUDIO_MODE_EXTERNAL_MOV_LPCM: i32 = 3;
pub const AUDIO_MODE_EXTERNAL_RUST_MP4_AAC: i32 = 4;

/// Имя аппаратного кодека Qualcomm на `CPH2447` под профиль видео.
pub fn hardware_codec_name(
    codec: VideoCodecKind,
    color: VideoRecorderColor,
) -> Result<&'static str, VideoRecorderFailure> {
    match (codec, color) {
        (
            VideoCodecKind::Hevc,
            VideoRecorderColor::Hdr10Hlg | VideoRecorderColor::Hdr10Pq { .. } | VideoRecorderColor::LogAcescct,
        ) => Ok("c2.qti.hevc.encoder.hdr"),
        (VideoCodecKind::Hevc, VideoRecorderColor::Sdr8Bt709) => Ok("c2.qti.hevc.encoder"),
        (VideoCodecKind::H264, VideoRecorderColor::Sdr8Bt709) => Ok("c2.qti.avc.encoder"),
        (
            VideoCodecKind::H264,
            VideoRecorderColor::Hdr10Hlg | VideoRecorderColor::Hdr10Pq { .. } | VideoRecorderColor::LogAcescct,
        ) => Err(VideoRecorderFailure::EncoderStartFailed {
            reason: format!("H.264 не поддерживает 10-битный профиль {color:?}"),
        }),
    }
}

/// Проверенные параметры `VideoMediaCodecBridge.open(...)` / `openMov(...)` для JNI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRecorderJniRequest {
    pub target_mode: i32,
    pub display_name: String,
    pub relative_path: String,
    pub file_path: String,
    pub saf_tree_uri: String,
    /// MIME итогового файла: для `MediaStore` и SAF задаётся типом контейнера (пусто — для `FilePath`).
    pub container_mime_type: String,
    pub saf_is_removable_usb: bool,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    /// Рабочая частота кодера, к/с (`KEY_OPERATING_RATE`): уже посчитана по `fps` и запасу запуска, Kotlin её не
    /// пересчитывает (округление — в `EncoderOperatingRate::operating_rate_for`).
    pub operating_rate_fps: i32,
    /// `KEY_MAX_B_FRAMES` для кодера или [`EncoderMaxBFrames::NOT_SET_WIRE_VALUE`] (ключ не класть).
    pub max_b_frames: i32,
    /// Код способа записи пакетов в муксер ([`EncoderMuxerWrite::wire_code`]); путь `.mov` его не использует.
    pub muxer_write_code: i32,
    /// Уровень журнала пакетов (`PacketJournaling::wire_code`).
    pub packet_journal_code: i32,
    /// Чьи это пакеты в журнале (`PacketJournalBackend::wire_code`); читает только путь `.mov`/`.mp4` нашим муксером.
    pub journal_backend_code: i32,
    pub bitrate_bps: i32,
    pub i_frame_interval_s: i32,
    pub orientation_hint_degrees: i32,
    pub codec_name: String,
    pub use_hevc: bool,
    pub color_mode_code: i32,
    pub hdr_peak_nits: i32,
    pub audio_mode: i32,
    pub enable_rust_aac: bool,
    pub audio_sample_rate: i32,
    pub audio_channels: i32,
    pub audio_bitrate_bps: i32,
    pub initial_mute_ms: i32,
}

impl VideoRecorderJniRequest {
    /// Накладывает переключатели кодера из конфига запуска (B-кадры и способ записи в муксер). Остальные поля
    /// запроса не трогает: они проверены в [`prepare_video_recorder_request`].
    #[must_use]
    pub fn with_encoder_experiment(self, experiment: EncoderExperiment) -> Self {
        Self {
            max_b_frames: experiment.max_b_frames.wire_value(),
            muxer_write_code: experiment.muxer_write.wire_code(),
            ..self
        }
    }
}

/// Проверяет [`VideoRecorderSpec`] перед переходом через JNI. `encoder_operating_rate` — запас рабочей частоты
/// кодера из конфига запуска: по нему здесь считается число для `KEY_OPERATING_RATE`.
pub fn prepare_video_recorder_request(
    spec: &VideoRecorderSpec,
    encoder_operating_rate: EncoderOperatingRate,
) -> Result<VideoRecorderJniRequest, VideoRecorderFailure> {
    let codec_name = hardware_codec_name(spec.codec, spec.color)?.to_owned();
    let (target_mode, display_name, relative_path, file_path, saf_tree_uri, container_mime_type, saf_is_removable_usb) =
        match &spec.target {
            VideoOutputTarget::MediaStore {
                display_name,
                relative_path,
                mime_type,
            } => {
                if display_name.trim().is_empty() || relative_path.trim().is_empty() {
                    return Err(VideoRecorderFailure::EncoderStartFailed {
                        reason: "пустое имя файла или каталог MediaStore".to_owned(),
                    });
                }
                (
                    TARGET_MODE_MEDIA_STORE,
                    display_name.clone(),
                    relative_path.clone(),
                    String::new(),
                    String::new(),
                    mime_type.clone(),
                    false,
                )
            }
            VideoOutputTarget::FilePath { path } => {
                if path.trim().is_empty() {
                    return Err(VideoRecorderFailure::EncoderStartFailed {
                        reason: "пустой путь выходного файла".to_owned(),
                    });
                }
                (
                    TARGET_MODE_FILE_PATH,
                    String::new(),
                    String::new(),
                    path.clone(),
                    String::new(),
                    String::new(),
                    false,
                )
            }
            VideoOutputTarget::SafTree {
                tree_uri,
                display_name,
                mime_type,
                is_removable_usb,
            } => {
                if tree_uri.trim().is_empty() || display_name.trim().is_empty() {
                    return Err(VideoRecorderFailure::SafFolderUnavailable {
                        reason: "пустой SAF URI или имя выходного файла".to_owned(),
                    });
                }
                (
                    TARGET_MODE_SAF_TREE,
                    display_name.clone(),
                    String::new(),
                    String::new(),
                    tree_uri.clone(),
                    mime_type.clone(),
                    *is_removable_usb,
                )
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

    let (audio_mode, enable_rust_aac, audio_sample_rate, audio_channels, audio_bitrate_bps, initial_mute_ms) =
        match spec.audio {
            VideoAudioTrackSpec::Disabled => (AUDIO_MODE_DISABLED, false, 48_000, 2, 192_000, 0),
            VideoAudioTrackSpec::Aac {
                sample_rate_hz,
                channel_count,
                bitrate_bps,
                initial_mute_ms,
            } => (
                AUDIO_MODE_INTERNAL_RECORD,
                false,
                positive(sample_rate_hz, "audio sample_rate_hz")?,
                positive(u32::from(channel_count), "audio channel_count")?,
                positive(bitrate_bps, "audio bitrate_bps")?,
                i32::try_from(initial_mute_ms).unwrap_or(i32::MAX),
            ),
            VideoAudioTrackSpec::AacExternalPcm {
                sample_rate_hz,
                channel_count,
                bitrate_bps,
            } => (
                AUDIO_MODE_EXTERNAL_AAC_PCM,
                false,
                positive(sample_rate_hz, "audio sample_rate_hz")?,
                positive(u32::from(channel_count), "audio channel_count")?,
                positive(bitrate_bps, "audio bitrate_bps")?,
                0,
            ),
            VideoAudioTrackSpec::ExternalMovLpcm {
                sample_rate_hz,
                channel_count,
                bits_per_sample,
            } => {
                if !matches!(bits_per_sample, 16 | 24) {
                    return Err(VideoRecorderFailure::AudioInitFailed {
                        reason: format!("LPCM .mov поддерживает только 16 или 24 бит, получено {bits_per_sample}"),
                    });
                }
                (
                    AUDIO_MODE_EXTERNAL_MOV_LPCM,
                    false,
                    positive(sample_rate_hz, "audio sample_rate_hz")?,
                    positive(u32::from(channel_count), "audio channel_count")?,
                    0,
                    0,
                )
            }
            VideoAudioTrackSpec::ExternalRustMp4Aac {
                sample_rate_hz,
                channel_count,
                bitrate_bps,
            } => (
                AUDIO_MODE_EXTERNAL_RUST_MP4_AAC,
                true,
                positive(sample_rate_hz, "audio sample_rate_hz")?,
                positive(u32::from(channel_count), "audio channel_count")?,
                positive(bitrate_bps, "audio bitrate_bps")?,
                0,
            ),
        };

    let (color_mode_code, hdr_peak_nits) = match spec.color {
        VideoRecorderColor::Sdr8Bt709 => (COLOR_MODE_SDR8, 0),
        VideoRecorderColor::Hdr10Hlg => (COLOR_MODE_HLG10, 1000),
        VideoRecorderColor::Hdr10Pq { nominal_peak_nits } => {
            if !(100..=10_000).contains(&nominal_peak_nits) {
                return Err(VideoRecorderFailure::EncoderStartFailed {
                    reason: format!("nominal_peak_nits={nominal_peak_nits} вне 100..=10000"),
                });
            }
            (COLOR_MODE_PQ10, i32::from(nominal_peak_nits))
        }
        VideoRecorderColor::LogAcescct => (COLOR_MODE_ACESCCT10, 0),
    };

    Ok(VideoRecorderJniRequest {
        target_mode,
        display_name,
        relative_path,
        file_path,
        saf_tree_uri,
        container_mime_type,
        saf_is_removable_usb,
        width,
        height,
        fps,
        operating_rate_fps: encoder_operating_rate.operating_rate_for(fps),
        // Переключатели замера по умолчанию не заказаны; запуск накладывает их через `with_encoder_experiment`.
        max_b_frames: EncoderMaxBFrames::NOT_SET_WIRE_VALUE,
        muxer_write_code: EncoderMuxerWrite::Inline.wire_code(),
        packet_journal_code: spec.packet_journal.wire_code(),
        journal_backend_code: spec.packet_journal_backend.wire_code(),
        bitrate_bps,
        i_frame_interval_s,
        orientation_hint_degrees: i32::from(spec.orientation_hint_degrees),
        codec_name,
        use_hevc: matches!(spec.codec, VideoCodecKind::Hevc),
        color_mode_code,
        hdr_peak_nits,
        audio_mode,
        enable_rust_aac,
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
    if message.contains("UsbDisconnectedException") || message.starts_with("USB_DISCONNECTED:") {
        let reason = message.strip_prefix("USB_DISCONNECTED:").unwrap_or(message).to_owned();
        return VideoRecorderFailure::UsbDisconnected { reason };
    }
    if message.contains("SafUnavailableException") || message.starts_with("SAF_UNAVAILABLE:") {
        let reason = message.strip_prefix("SAF_UNAVAILABLE:").unwrap_or(message).to_owned();
        return VideoRecorderFailure::SafFolderUnavailable { reason };
    }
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
    use shell_contract::video_recorder::{PacketJournalBackend, PacketJournaling};

    use super::*;

    fn sample_spec() -> VideoRecorderSpec {
        VideoRecorderSpec {
            target: VideoOutputTarget::MediaStore {
                display_name: "VID_20261207_120000.mp4".to_owned(),
                relative_path: "DCIM/Camera".to_owned(),
                mime_type: "video/mp4".to_owned(),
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
            packet_journal: PacketJournaling::Off,
            packet_journal_backend: PacketJournalBackend::SystemMp4,
        }
    }

    #[test]
    fn the_journal_level_and_backend_of_the_spec_reach_the_jni_request_as_codes() {
        let mut spec = sample_spec();
        spec.packet_journal = PacketJournaling::PacketsAndTiming;
        spec.packet_journal_backend = PacketJournalBackend::RustMp4;
        let request = prepare_video_recorder_request(&spec, EncoderOperatingRate::MatchesFrameRate).expect("запрос");
        assert_eq!(request.packet_journal_code, PacketJournaling::WIRE_PACKETS_AND_TIMING);
        assert_eq!(request.journal_backend_code, PacketJournalBackend::WIRE_RUST_MP4);

        let quiet =
            prepare_video_recorder_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("запрос");
        assert_eq!(quiet.packet_journal_code, PacketJournaling::WIRE_OFF);
        assert_eq!(quiet.journal_backend_code, PacketJournalBackend::WIRE_SYSTEM_MP4);
    }

    #[test]
    fn validates_codec_color_and_target_combinations() {
        let hevc =
            prepare_video_recorder_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("hevc sdr");
        assert_eq!(hevc.target_mode, TARGET_MODE_MEDIA_STORE);
        assert!(hevc.use_hevc);
        assert!(!hevc.enable_rust_aac);
        assert_eq!(hevc.color_mode_code, COLOR_MODE_SDR8);
        assert_eq!(hevc.hdr_peak_nits, 0);
        assert_eq!(hevc.codec_name, "c2.qti.hevc.encoder");
        assert_eq!(hevc.initial_mute_ms, 250);

        let mut pq_spec = sample_spec();
        pq_spec.color = VideoRecorderColor::Hdr10Pq {
            nominal_peak_nits: 1000,
        };
        let pq = prepare_video_recorder_request(&pq_spec, EncoderOperatingRate::MatchesFrameRate).expect("hevc pq10");
        assert_eq!(pq.codec_name, "c2.qti.hevc.encoder.hdr");
        assert_eq!(pq.color_mode_code, COLOR_MODE_PQ10);
        assert_eq!(pq.hdr_peak_nits, 1000);

        let mut log_spec = sample_spec();
        log_spec.color = VideoRecorderColor::LogAcescct;
        let log_req =
            prepare_video_recorder_request(&log_spec, EncoderOperatingRate::MatchesFrameRate).expect("hevc acescct10");
        assert_eq!(log_req.codec_name, "c2.qti.hevc.encoder.hdr");
        assert_eq!(log_req.color_mode_code, COLOR_MODE_ACESCCT10);
        assert_eq!(log_req.hdr_peak_nits, 0);

        let mut h264_sdr = sample_spec();
        h264_sdr.codec = VideoCodecKind::H264;
        let avc = prepare_video_recorder_request(&h264_sdr, EncoderOperatingRate::MatchesFrameRate).expect("h264 sdr");
        assert!(!avc.use_hevc);
        assert_eq!(avc.codec_name, "c2.qti.avc.encoder");

        for ten_bit in [
            VideoRecorderColor::Hdr10Hlg,
            VideoRecorderColor::Hdr10Pq {
                nominal_peak_nits: 1000,
            },
            VideoRecorderColor::LogAcescct,
        ] {
            let mut h264_10 = sample_spec();
            h264_10.codec = VideoCodecKind::H264;
            h264_10.color = ten_bit;
            assert!(matches!(
                prepare_video_recorder_request(&h264_10, EncoderOperatingRate::MatchesFrameRate),
                Err(VideoRecorderFailure::EncoderStartFailed { .. })
            ));
        }

        let mut bad_pq = sample_spec();
        bad_pq.color = VideoRecorderColor::Hdr10Pq { nominal_peak_nits: 50 };
        assert!(matches!(
            prepare_video_recorder_request(&bad_pq, EncoderOperatingRate::MatchesFrameRate),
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

    #[test]
    fn validates_saf_target_and_rust_aac_and_classifies_usb_disconnect() {
        let mut spec = sample_spec();
        spec.target = VideoOutputTarget::SafTree {
            tree_uri: "content://com.android.externalstorage.documents/tree/4E21-0000%3A".to_owned(),
            display_name: "VID_USB.mp4".to_owned(),
            mime_type: "video/mp4".to_owned(),
            is_removable_usb: true,
        };
        spec.audio = VideoAudioTrackSpec::ExternalRustMp4Aac {
            sample_rate_hz: 48_000,
            channel_count: 2,
            bitrate_bps: 256_000,
        };
        let req =
            prepare_video_recorder_request(&spec, EncoderOperatingRate::MatchesFrameRate).expect("saf + rust aac");
        assert_eq!(req.target_mode, TARGET_MODE_SAF_TREE);
        assert!(req.saf_is_removable_usb);
        assert!(req.enable_rust_aac);
        assert_eq!(req.audio_mode, AUDIO_MODE_EXTERNAL_RUST_MP4_AAC);
        assert_eq!(req.audio_bitrate_bps, 256_000);

        // MIME контейнера для MediaStore доходит до JNI-запроса (раньше терялся -> Kotlin гадал по расширению).
        let mut mov_spec = sample_spec();
        mov_spec.target = VideoOutputTarget::MediaStore {
            display_name: "VID_1.mov".to_owned(),
            relative_path: "DCIM/Camera".to_owned(),
            mime_type: "video/quicktime".to_owned(),
        };
        let mov_req =
            prepare_video_recorder_request(&mov_spec, EncoderOperatingRate::MatchesFrameRate).expect("media store mov");
        assert_eq!(mov_req.target_mode, TARGET_MODE_MEDIA_STORE);
        assert_eq!(mov_req.container_mime_type, "video/quicktime");

        assert!(matches!(
            classify_recorder_failure("USB_DISCONNECTED:ENODEV", false),
            VideoRecorderFailure::UsbDisconnected { .. }
        ));
        assert!(matches!(
            classify_recorder_failure(
                "dev.fasticamera.SafStorageBridge$UsbDisconnectedException: нет тома",
                true
            ),
            VideoRecorderFailure::UsbDisconnected { .. }
        ));
        assert!(matches!(
            classify_recorder_failure("SafUnavailableException: нет прав", true),
            VideoRecorderFailure::SafFolderUnavailable { .. }
        ));
    }

    #[test]
    fn the_operating_rate_follows_the_file_rate_by_default_and_the_launch_percent_when_raised() {
        let default_request =
            prepare_video_recorder_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("умолчание");
        assert_eq!(default_request.fps, 60);
        assert_eq!(
            default_request.operating_rate_fps, 60,
            "без параметра запуска рабочая = частоте файла"
        );

        let raised = EncoderOperatingRate::from_percent(150).expect("150% допустимо");
        let raised_request = prepare_video_recorder_request(&sample_spec(), raised).expect("запас 150%");
        assert_eq!(raised_request.fps, 60, "частота файла запасом не меняется");
        assert_eq!(raised_request.operating_rate_fps, 90);

        let mut thirty = sample_spec();
        thirty.fps = 30;
        let at_thirty =
            prepare_video_recorder_request(&thirty, EncoderOperatingRate::from_percent(400).expect("потолок"))
                .expect("запас 400%");
        assert_eq!(at_thirty.operating_rate_fps, 120);
    }

    #[test]
    fn without_launch_switches_the_request_asks_for_the_old_encoder_behaviour() {
        let request =
            prepare_video_recorder_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("умолчание");
        assert_eq!(
            request.max_b_frames,
            EncoderMaxBFrames::NOT_SET_WIRE_VALUE,
            "ключ B-кадров не заказан"
        );
        assert_eq!(request.muxer_write_code, EncoderMuxerWrite::Inline.wire_code());

        let with_defaults = request.clone().with_encoder_experiment(EncoderExperiment::default());
        assert_eq!(with_defaults, request, "умолчание переключателей запрос не меняет");
    }

    #[test]
    fn the_launch_switches_reach_the_request_without_touching_the_other_fields() {
        let base =
            prepare_video_recorder_request(&sample_spec(), EncoderOperatingRate::MatchesFrameRate).expect("умолчание");
        let experiment = EncoderExperiment {
            max_b_frames: EncoderMaxBFrames::from_config(Some(0)).expect("ноль допустим"),
            muxer_write: EncoderMuxerWrite::Decoupled,
        };

        let request = base.clone().with_encoder_experiment(experiment);

        assert_eq!(request.max_b_frames, 0, "ноль — явный запрет, а не «не задано»");
        assert_eq!(request.muxer_write_code, EncoderMuxerWrite::Decoupled.wire_code());
        assert_eq!(
            VideoRecorderJniRequest {
                max_b_frames: base.max_b_frames,
                muxer_write_code: base.muxer_write_code,
                ..request
            },
            base,
            "остальные поля запроса не изменились"
        );
    }
}
