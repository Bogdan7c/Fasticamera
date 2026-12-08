//! Тесты видео-настроек и видео-памяти в словаре `settings-contract`.

#![allow(clippy::expect_used)]

use serde::Serialize;
use serde::de::DeserializeOwned;
use settings_contract::*;

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) -> T {
    let text = serde_json::to_string(&value).expect("сериализация");
    serde_json::from_str(&text).expect("десериализация")
}

#[test]
fn video_defaults_and_preserve_defaults_match_plan_decisions() {
    let settings = AppSettings::default();

    assert_eq!(settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(settings.video.fps, VideoFps::Fps60);
    assert_eq!(settings.video.codec, VideoCodec::Hevc);
    assert_eq!(settings.video.color, VideoColorProfile::Sdr8Rec709);
    assert_eq!(settings.video.view_assist, ViewAssistMode::FlatLog);
    assert_eq!(settings.video.bitrate_preset, BitratePreset::Standard);
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Standard);
    assert_eq!(settings.video.stabilization.sensitivity.value(), 50);
    assert_eq!(
        settings.video.stabilization.pan_response,
        PanResponseCurve::AdaptiveRelease
    );
    assert_eq!(settings.video.audio.pipeline, AudioPipelineMode::OwnDsp);
    assert_eq!(
        settings.video.audio.format,
        AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps256
        }
    );
    assert_eq!(settings.video.audio.source, AudioSourceKind::Auto);
    assert_eq!(settings.video.audio.dsp.gain_db.value(), 0);
    assert_eq!(settings.video.audio.dsp.limiter, AudioLimiterToggle::On);
    assert_eq!(settings.video.audio.dsp.wind_hpf, WindFilterHpf::Off);
    assert_eq!(settings.video.audio.dsp.channels, AudioChannelLayout::Stereo);
    assert_eq!(settings.video.storage, StorageDestination::DefaultMediaStore);
    assert_eq!(settings.video.mp4_muxer, Mp4MuxerBackend::SystemMediaMuxer);
    assert_eq!(settings.video.low_space_warning, LowSpaceWarningThreshold::Gb5);
    assert_eq!(settings.video.dual_cam.enabled, DualCamToggle::Off);
    assert_eq!(settings.video.dual_cam.layout, DualCamOutputLayout::SinglePipFile);
    assert_eq!(settings.video.slow_mo, SlowMoBehavior::Slow4xTo30Fps);
    assert_eq!(settings.video.lock_camera, LockCameraSetting::Off);
    assert_eq!(settings.video.auto_low_light_fps, AutoLowLightFpsSetting::Off);
    assert_eq!(settings.video.torch, TorchVideoMode::Off);
    assert_eq!(settings.video.record_sound, VideoRecordSoundSetting::On);

    // Решение A2: из видео-переключателей по умолчанию сохраняется только формат (разрешение/FPS).
    assert_eq!(settings.preserve.video_format, Preserve::Keep);
    assert_eq!(settings.preserve.video_color, Preserve::Reset);
    assert_eq!(settings.preserve.video_stabilization, Preserve::Reset);
    assert_eq!(settings.preserve.video_audio, Preserve::Reset);
    // Фото-тумблеры остаются Reset.
    assert_eq!(settings.preserve.aspect, Preserve::Reset);
    assert_eq!(settings.preserve.raw, Preserve::Reset);
    assert_eq!(settings.preserve.exposure, Preserve::Reset);
}

#[test]
fn video_settings_round_trip_and_reject_unknown_or_invalid_fields() {
    let mut settings = AppSettings::default();
    settings.video.resolution = VideoResolution::P1080;
    settings.video.fps = VideoFps::Fps24;
    settings.video.color = VideoColorProfile::LogAcescct;
    settings.video.view_assist = ViewAssistMode::Rec709Preview;
    settings.video.bitrate_preset = BitratePreset::ManualMbps(ManualBitrateMbps::try_from(75).expect("75"));
    settings.video.audio.format = AudioFormat::WavLpcm {
        bits: PcmBitDepth::Bits24,
    };
    settings.video.storage =
        StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/tree/1234".to_owned()).expect("uri"));
    settings.video.low_space_warning = LowSpaceWarningThreshold::Gb10;
    settings.video.slow_mo = SlowMoBehavior::FullSpeed120FpsWithAudio;
    assert_eq!(round_trip(settings.clone()), settings);

    assert!(serde_json::from_str::<AppSettings>(r#"{"video":{"unknown":1}}"#).is_err());
    assert!(serde_json::from_str::<AppSettings>(r#"{"video":{"stabilization":{"sensitivity":200}}}"#).is_err());
    assert!(serde_json::from_str::<AppSettings>(r#"{"video":{"audio":{"dsp":{"gain_db":40}}}}"#).is_err());
}

#[test]
fn video_setting_items_have_expected_apply_moments_and_change_mapping() {
    use SettingItem::*;

    for item in [
        VideoResolution,
        VideoFps,
        VideoCodec,
        VideoColorProfile,
        VideoBitratePreset,
        VideoAudioPipeline,
        VideoAudioFormat,
        VideoAudioSource,
        VideoAudioChannels,
        VideoStorageDestination,
        VideoMp4Muxer,
        VideoDualCamEnabled,
        VideoDualCamLayout,
        VideoSlowMoBehavior,
    ] {
        assert_eq!(item.apply_moment(), ApplyMoment::NextRecording, "{item:?}");
    }

    for item in [
        PreserveVideoFormat,
        PreserveVideoColor,
        PreserveVideoStabilization,
        PreserveVideoAudio,
        VideoViewAssist,
        VideoStabilizationMode,
        VideoStabilizationSensitivity,
        VideoStabilizationPanResponse,
        VideoAudioGainDb,
        VideoAudioLimiter,
        VideoAudioWindHpf,
        VideoLowSpaceWarning,
        VideoDualCamPip,
        VideoLockCamera,
        VideoAutoLowLightFps,
        VideoTorch,
        VideoRecordSound,
    ] {
        assert_eq!(item.apply_moment(), ApplyMoment::Immediately, "{item:?}");
    }

    assert_eq!(
        SettingChange::VideoResolution(settings_contract::VideoResolution::P1080).item(),
        SettingItem::VideoResolution
    );
    assert_eq!(
        SettingChange::PreserveVideoFormat(Preserve::Reset).item(),
        SettingItem::PreserveVideoFormat
    );
    assert_eq!(
        SettingChange::VideoSlowMoBehavior(settings_contract::SlowMoBehavior::Slow5xTo24Fps).item(),
        SettingItem::VideoSlowMoBehavior
    );
    assert_eq!(
        SettingChange::VideoStabilizationPanResponse(PanResponseCurve::LockedHold).item(),
        SettingItem::VideoStabilizationPanResponse
    );
}
