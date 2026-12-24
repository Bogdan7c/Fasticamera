//! Заголовок журнала записи: полное имя файла, выбранный муксер, формат и снимок настроек без адресов носителя.

use frame_journal::PerformanceHintMode;
use frame_journal::PowerAtStart;
use frame_journal::record::{ChargingState, PowerSource};
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{
    AacBitrateKbps, AudioFormat, AudioRecordingConfig, ContainerFormat, LowSpaceWarningThreshold, Mp4MuxerBackend,
    PcmBitDepth, StorageDestination, UriRef, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps,
    VideoProfileRequest, VideoResolution, resolve_video_profile,
};

use super::{StartEnvironment, file_name_of, recording_start_of};
use crate::flight_recorder::test_support::test_identity;
use crate::video_recording::RecordingStartParams;
use crate::video_recording::muxer_choice::FileMuxer;
use shell_contract::video_recorder::SystemMuxerAvailability;

fn profile(
    audio_format: AudioFormat,
    resolution: VideoResolution,
    fps: VideoFps,
) -> video_contract::ResolvedVideoProfile {
    resolve_video_profile(
        &VideoProfileRequest {
            resolution,
            fps,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            audio_format,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    )
}

fn params(
    destination: StorageDestination,
    audio_format: AudioFormat,
    mp4_muxer: Mp4MuxerBackend,
) -> RecordingStartParams {
    RecordingStartParams {
        destination,
        warning_threshold: LowSpaceWarningThreshold::Gb5,
        orientation_hint_degrees: 90,
        audio_config: AudioRecordingConfig {
            format: audio_format,
            ..AudioRecordingConfig::default()
        },
        mp4_muxer,
        target_override: None,
    }
}

const AAC: AudioFormat = AudioFormat::Aac {
    bitrate_kbps: AacBitrateKbps::Kbps256,
};
const WAV: AudioFormat = AudioFormat::WavLpcm {
    bits: PcmBitDepth::Bits24,
};

fn media_store_target(name: &str) -> VideoOutputTarget {
    VideoOutputTarget::MediaStore {
        display_name: name.to_owned(),
        relative_path: "DCIM/Camera".to_owned(),
        mime_type: "video/mp4".to_owned(),
    }
}

#[test]
fn the_file_name_is_the_full_name_with_extension_for_every_kind_of_target() {
    assert_eq!(
        file_name_of(&media_store_target("VID_1733900000000.mp4")),
        "VID_1733900000000.mp4"
    );
    assert_eq!(
        file_name_of(&VideoOutputTarget::SafTree {
            tree_uri: "content://tree/secret".to_owned(),
            display_name: "VID_5.mov".to_owned(),
            mime_type: "video/quicktime".to_owned(),
            is_removable_usb: true,
        }),
        "VID_5.mov"
    );
    assert_eq!(
        file_name_of(&VideoOutputTarget::FilePath {
            path: "/data/local/tmp/clip_a.mov".to_owned()
        }),
        "clip_a.mov",
        "для пути — базовое имя файла"
    );
}

#[test]
fn the_header_names_the_muxer_the_encoder_port_will_really_use() {
    // Последний случай — настольная сборка: системного муксера нет, и заголовок называет то, что реально напишет файл.
    let cases = [
        (
            AAC,
            Mp4MuxerBackend::SystemMediaMuxer,
            SystemMuxerAvailability::Available,
            "system_mp4",
            "mp4",
        ),
        (
            AAC,
            Mp4MuxerBackend::RustIsomMuxer,
            SystemMuxerAvailability::Available,
            "rust_mp4",
            "mp4",
        ),
        (
            WAV,
            Mp4MuxerBackend::SystemMediaMuxer,
            SystemMuxerAvailability::Available,
            "rust_mov",
            "mov",
        ),
        (
            AAC,
            Mp4MuxerBackend::SystemMediaMuxer,
            SystemMuxerAvailability::Unavailable,
            "rust_mp4",
            "mp4",
        ),
    ];
    for (audio_format, mp4_muxer, system_muxer, expected_backend, expected_container) in cases {
        let profile = profile(audio_format, VideoResolution::Uhd4K, VideoFps::Fps30);
        let params = params(StorageDestination::DefaultMediaStore, audio_format, mp4_muxer);
        let muxer = FileMuxer::choose(profile.container, audio_format, mp4_muxer, system_muxer);
        let start = recording_start_of(
            &test_identity(),
            &profile,
            &params,
            muxer,
            &media_store_target("VID_1.x"),
            StartEnvironment::default(),
        );
        assert_eq!(
            start.video.muxer_backend, expected_backend,
            "{audio_format:?} {mp4_muxer:?}"
        );
        assert_eq!(start.video.container, expected_container);
        assert_eq!(
            profile.container,
            if expected_container == "mov" {
                ContainerFormat::Mov
            } else {
                ContainerFormat::Mp4
            }
        );
    }
}

#[test]
fn the_header_carries_the_format_of_the_file_and_never_a_storage_address() {
    let profile = profile(AAC, VideoResolution::Uhd4K, VideoFps::Fps60);
    let params = params(
        StorageDestination::CustomSafFolder(
            UriRef::try_from("content://com.android.externalstorage/tree/secret-folder".to_owned()).expect("адрес"),
        ),
        AAC,
        Mp4MuxerBackend::SystemMediaMuxer,
    );

    let start = recording_start_of(
        &test_identity(),
        &profile,
        &params,
        FileMuxer::SystemMp4,
        &media_store_target("VID_9.mp4"),
        StartEnvironment {
            thermal_at_start: Some(frame_journal::record::ThermalLevel::Light),
            power_at_start: Some(PowerAtStart {
                charging: ChargingState::Discharging,
                power_source: PowerSource::Unplugged,
                battery_temp_dc: Some(312),
                battery_level_pct: Some(64),
            }),
            performance_hint: Some(PerformanceHintMode::VideoStep { target_fraction: 0.63 }),
        },
    );

    assert_eq!(start.video.file_name, "VID_9.mp4");
    assert_eq!(
        (start.video.width, start.video.height),
        VideoResolution::Uhd4K.dimensions()
    );
    assert_eq!(start.video.fps, 60.0);
    assert_eq!(start.video.codec, "hevc");
    assert_eq!(start.video.dynamic_range, "sdr8_rec709");
    assert_eq!(start.app.build_type, "debug");
    assert_eq!(start.device.model, "test-phone");
    assert_eq!(
        start.thermal_at_start,
        Some(frame_journal::record::ThermalLevel::Light),
        "уровень нагрева на старте доехал до заголовка"
    );
    assert_eq!(
        start.power_at_start,
        Some(PowerAtStart {
            charging: ChargingState::Discharging,
            power_source: PowerSource::Unplugged,
            battery_temp_dc: Some(312),
            battery_level_pct: Some(64),
        }),
        "питание на старте доехало до заголовка"
    );
    assert_eq!(
        start.performance_hint,
        Some(PerformanceHintMode::VideoStep { target_fraction: 0.63 }),
        "режим подсказки системе доехал до заголовка"
    );
    let settings = serde_json::to_value(&start.settings).expect("снимок — JSON");
    assert_eq!(settings["storage"], "saf_folder", "виден вид носителя");
    assert_eq!(
        settings["denoise_model_f_threshold"], 10.0,
        "порог, по которому читают denoise_align.model_f_ratio"
    );
    assert_eq!(settings["orientation_hint_degrees"], 90);
    assert!(
        !settings.to_string().contains("secret-folder"),
        "адрес папки в журнал не попадает: {settings}"
    );
}
