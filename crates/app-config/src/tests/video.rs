//! Тесты видео-настроек, миграции v1 → v2 и видео-памяти съёмки в `app-config`.

use std::fs;

use serde_json::json;
use settings_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioFormat, AudioGainDb, AudioLimiterToggle, AudioPipelineMode,
    AudioSourceKind, AutoLowLightFpsSetting, BitratePreset, DualCamToggle, LockCameraSetting, LowSpaceWarningThreshold,
    ManualBitrateMbps, Mp4MuxerBackend, PanResponseCurve, PcmBitDepth, PhotoFormat, PipAspectRatio, PipGeometry,
    Preserve, RememberedVideoColor, RememberedVideoFormat, RestoredVideoShooting, SettingChange, SlowMoBehavior,
    StabilizationMode, StabilizationSensitivity, StorageDestination, TorchVideoMode, UriRef, VideoCodec,
    VideoColorProfile, VideoFps, VideoRecordSoundSetting, VideoResolution, VideoShootingMemory, ViewAssistMode,
    WindFilterHpf,
};

use super::{FILE_NAME, applied, files_with, open, read_json};
use crate::test_support::TempDir;
use crate::{FlushOutcome, LoadOutcome, RememberOutcome};

#[test]
fn real_v1_settings_file_migrates_to_v2_keeping_photo_fields_and_populating_video_defaults() {
    let dir = TempDir::new("migrate-v1-to-v2");
    let v1_bytes = br#"{
        "schema_version": 1,
        "settings": {
            "photo": { "format": "jpeg", "dng_mode": "cleaned" },
            "preserve": { "raw": "keep" },
            "aids": { "grid": "on" }
        },
        "shooting": { "raw": "on" },
        "imported": { "legacy_white": true }
    }"#;
    fs::write(dir.path().join(FILE_NAME), v1_bytes).expect("запись v1");

    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(1) });
    assert!(files_with(dir.path(), ".pre-v").is_empty(), "до записи бэкапа нет");

    let snapshot = opened.store.snapshot();
    assert_eq!(snapshot.settings.photo.format, PhotoFormat::Jpeg);
    assert_eq!(snapshot.settings.aids.grid, settings_contract::Aid::On);
    assert_eq!(snapshot.settings.preserve.raw, Preserve::Keep);
    assert_eq!(snapshot.settings.preserve.video_format, Preserve::Keep);
    assert_eq!(snapshot.settings.preserve.video_color, Preserve::Reset);
    assert_eq!(snapshot.settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(snapshot.settings.video.fps, VideoFps::Fps60);
    assert_eq!(snapshot.settings.video.low_space_warning, LowSpaceWarningThreshold::Gb5);
    assert_eq!(
        opened.store.restored_shooting().raw,
        Some(settings_contract::RememberedRaw::On)
    );
    assert_eq!(opened.store.restored_video_shooting(), RestoredVideoShooting::default());

    // Первое изменение создаёт `.pre-v1` и сохраняет v2.
    applied(opened.store.apply(SettingChange::VideoFps(VideoFps::Fps24)));
    assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    assert_eq!(
        files_with(dir.path(), ".pre-v"),
        vec!["settings.json.pre-v1".to_owned()]
    );
    let saved = read_json(dir.path());
    assert_eq!(saved["schema_version"], json!(2));
    assert_eq!(saved["settings"]["video"]["fps"], json!("fps24"));
    assert_eq!(saved["settings"]["photo"]["format"], json!("jpeg"));
}

#[test]
fn all_video_settings_persist_atomically_across_reopen() {
    let dir = TempDir::new("video-persist");
    let otg_uri = UriRef::try_from("content://com.android.externalstorage.documents/tree/4E21-0000%3A".to_owned())
        .expect("валидный URI");
    let custom_pip = PipGeometry {
        center_x: settings_contract::NormalizedCoord::try_new(0.25).expect("x"),
        center_y: settings_contract::NormalizedCoord::try_new(0.75).expect("y"),
        width_fraction: settings_contract::PipScale::try_new(0.40).expect("scale"),
        aspect: PipAspectRatio::Card3x4,
        window_source: settings_contract::DualCamWindowSource::RearInPip,
    };

    {
        let opened = open(dir.path());
        applied(
            opened
                .store
                .apply(SettingChange::VideoResolution(VideoResolution::P1080)),
        );
        applied(opened.store.apply(SettingChange::VideoFps(VideoFps::Fps50)));
        applied(opened.store.apply(SettingChange::VideoCodec(VideoCodec::H264)));
        applied(
            opened
                .store
                .apply(SettingChange::VideoColorProfile(VideoColorProfile::LogAcescct)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoViewAssist(ViewAssistMode::Rec709Preview)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoBitratePreset(BitratePreset::ManualMbps(
                    ManualBitrateMbps::try_from(95).expect("95"),
                ))),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoStabilizationMode(StabilizationMode::Horizon)),
        );
        applied(opened.store.apply(SettingChange::VideoStabilizationSensitivity(
            StabilizationSensitivity::try_from(80).expect("80"),
        )));
        applied(opened.store.apply(SettingChange::VideoStabilizationPanResponse(
            PanResponseCurve::LockedHold,
        )));
        applied(
            opened
                .store
                .apply(SettingChange::VideoAudioPipeline(AudioPipelineMode::Vendor)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoAudioFormat(AudioFormat::WavLpcm {
                    bits: PcmBitDepth::Bits24,
                })),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoAudioSource(AudioSourceKind::UsbC)),
        );
        applied(opened.store.apply(SettingChange::VideoAudioGainDb(
            AudioGainDb::try_from(6).expect("+6 dB"),
        )));
        applied(
            opened
                .store
                .apply(SettingChange::VideoAudioLimiter(AudioLimiterToggle::Off)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoAudioWindHpf(WindFilterHpf::Hz120)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoAudioChannels(AudioChannelLayout::Mono)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoStorageDestination(StorageDestination::UsbOtgSaf(
                    otg_uri.clone(),
                ))),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoMp4Muxer(Mp4MuxerBackend::RustIsomMuxer)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoLowSpaceWarning(LowSpaceWarningThreshold::Gb10)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoDualCamEnabled(DualCamToggle::On)),
        );
        applied(opened.store.apply(SettingChange::VideoDualCamPip(custom_pip)));
        applied(
            opened
                .store
                .apply(SettingChange::VideoDualCamPipAspect(PipAspectRatio::MatchFrame)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoSlowMoBehavior(SlowMoBehavior::Slow5xTo24Fps)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoLockCamera(LockCameraSetting::On)),
        );
        applied(
            opened
                .store
                .apply(SettingChange::VideoAutoLowLightFps(AutoLowLightFpsSetting::On)),
        );
        applied(opened.store.apply(SettingChange::VideoTorch(TorchVideoMode::Auto)));
        applied(
            opened
                .store
                .apply(SettingChange::VideoRecordSound(VideoRecordSoundSetting::Off)),
        );
    }

    let reopened = open(dir.path());
    assert_eq!(reopened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let video = &reopened.store.snapshot().settings.video;
    assert_eq!(video.resolution, VideoResolution::P1080);
    assert_eq!(video.fps, VideoFps::Fps50);
    assert_eq!(video.codec, VideoCodec::H264);
    assert_eq!(video.color, VideoColorProfile::LogAcescct);
    assert_eq!(video.view_assist, ViewAssistMode::Rec709Preview);
    assert_eq!(
        video.bitrate_preset,
        BitratePreset::ManualMbps(ManualBitrateMbps::try_from(95).expect("95"))
    );
    assert_eq!(video.stabilization.mode, StabilizationMode::Horizon);
    assert_eq!(video.stabilization.sensitivity.value(), 80);
    assert_eq!(video.stabilization.pan_response, PanResponseCurve::LockedHold);
    assert_eq!(video.audio.pipeline, AudioPipelineMode::Vendor);
    assert_eq!(
        video.audio.format,
        AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24
        }
    );
    assert_eq!(video.audio.source, AudioSourceKind::UsbC);
    assert_eq!(video.audio.dsp.gain_db.value(), 6);
    assert_eq!(video.audio.dsp.limiter, AudioLimiterToggle::Off);
    assert_eq!(video.audio.dsp.wind_hpf, WindFilterHpf::Hz120);
    assert_eq!(video.audio.dsp.channels, AudioChannelLayout::Mono);
    assert_eq!(video.storage, StorageDestination::UsbOtgSaf(otg_uri));
    assert_eq!(video.mp4_muxer, Mp4MuxerBackend::RustIsomMuxer);
    assert_eq!(video.low_space_warning, LowSpaceWarningThreshold::Gb10);
    assert_eq!(video.dual_cam.enabled, DualCamToggle::On);
    assert_eq!(video.dual_cam.pip.aspect, PipAspectRatio::MatchFrame);
    assert_eq!(
        video.dual_cam.pip,
        PipGeometry {
            aspect: PipAspectRatio::MatchFrame,
            ..custom_pip
        }
    );
    assert_eq!(video.slow_mo, SlowMoBehavior::Slow5xTo24Fps);
    assert_eq!(video.lock_camera, LockCameraSetting::On);
    assert_eq!(video.auto_low_light_fps, AutoLowLightFpsSetting::On);
    assert_eq!(video.torch, TorchVideoMode::Auto);
    assert_eq!(video.record_sound, VideoRecordSoundSetting::Off);
}

#[test]
fn video_preserve_settings_keep_format_by_default_and_forget_when_disabled() {
    let dir = TempDir::new("video-preserve");
    let memory = VideoShootingMemory {
        format: RememberedVideoFormat {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
        },
        color: RememberedVideoColor {
            color: VideoColorProfile::Hdr10Pq,
            view_assist: ViewAssistMode::FlatLog,
        },
        stabilization: StabilizationMode::Action,
        audio_pipeline: AudioPipelineMode::Vendor,
    };

    {
        let opened = open(dir.path());
        // По умолчанию включён только video_format (решение A2).
        assert_eq!(opened.store.remember_video_shooting(memory), RememberOutcome::Stored);
        assert_eq!(opened.store.remember_video_shooting(memory), RememberOutcome::Unchanged);
        let restored = opened.store.restored_video_shooting();
        assert_eq!(restored.format, Some(memory.format));
        assert_eq!(restored.color, None);
        assert_eq!(restored.stabilization, None);
        assert_eq!(restored.audio_pipeline, None);

        // Выключение PreserveVideoFormat сразу забывает формат.
        applied(opened.store.apply(SettingChange::PreserveVideoFormat(Preserve::Reset)));
        assert_eq!(opened.store.restored_video_shooting().format, None);
        // Включение назад не воскрешает старое значение.
        applied(opened.store.apply(SettingChange::PreserveVideoFormat(Preserve::Keep)));
        assert_eq!(opened.store.restored_video_shooting().format, None);

        // Включим все 4 и проверим сохранение на диск.
        applied(opened.store.apply(SettingChange::PreserveVideoColor(Preserve::Keep)));
        applied(
            opened
                .store
                .apply(SettingChange::PreserveVideoStabilization(Preserve::Keep)),
        );
        applied(opened.store.apply(SettingChange::PreserveVideoAudio(Preserve::Keep)));
        assert_eq!(opened.store.remember_video_shooting(memory), RememberOutcome::Stored);
        // Фото-память не затронута.
        assert_eq!(
            opened
                .store
                .remember_shooting(settings_contract::ShootingMemory::default()),
            RememberOutcome::NotPreserved
        );
    }

    let reopened = open(dir.path());
    let restored = reopened.store.restored_video_shooting();
    assert_eq!(restored.format, Some(memory.format));
    assert_eq!(restored.color, Some(memory.color));
    assert_eq!(restored.stabilization, Some(StabilizationMode::Action));
    assert_eq!(restored.audio_pipeline, Some(AudioPipelineMode::Vendor));
    // AAC формат сериализуется корректно.
    applied(reopened.store.apply(SettingChange::VideoAudioFormat(AudioFormat::Aac {
        bitrate_kbps: AacBitrateKbps::Kbps320,
    })));
}

#[test]
fn corrupt_video_fields_quarantine_settings_file() {
    let bad_cases: [(&str, &[u8]); 3] = [
        (
            "ручной битрейт 0",
            br#"{"schema_version":2,"settings":{"video":{"bitrate_preset":{"manual_mbps":0}}}}"#,
        ),
        (
            "пустой USB URI",
            br#"{"schema_version":2,"settings":{"video":{"storage":{"usb_otg_saf":""}}}}"#,
        ),
        (
            "неизвестный кодек",
            br#"{"schema_version":2,"settings":{"video":{"codec":"vp9"}}}"#,
        ),
    ];

    for (label, bytes) in bad_cases {
        let dir = TempDir::new("video-corrupt");
        fs::write(dir.path().join(FILE_NAME), bytes).expect("запись");
        let opened = open(dir.path());
        assert!(
            matches!(opened.outcome, LoadOutcome::CorruptSetAside { .. }),
            "{label}: {:?}",
            opened.outcome
        );
        assert_eq!(
            opened.store.snapshot().settings,
            settings_contract::AppSettings::default(),
            "{label}"
        );
    }
}

#[test]
fn legacy_v2_dual_cam_layout_field_loads_cleanly_without_quarantine() {
    let dir = TempDir::new("video-legacy-dual-cam-layout");
    let legacy_bytes = br#"{
        "schema_version": 2,
        "settings": {
            "video": {
                "dual_cam": {
                    "enabled": "on",
                    "layout": "two_separate_files",
                    "pip": {
                        "center_x": 0.25,
                        "center_y": 0.70,
                        "width_fraction": 0.35,
                        "window_source": "rear_in_pip"
                    }
                }
            }
        }
    }"#;
    fs::write(dir.path().join(FILE_NAME), legacy_bytes).expect("запись");

    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let dual = opened.store.snapshot().settings.video.dual_cam;
    assert_eq!(dual.enabled, DualCamToggle::On);
    assert_eq!(dual.pip.aspect, PipAspectRatio::Card3x4);
    assert!((dual.pip.center_x.value() - 0.25).abs() < 1e-5);
    assert_eq!(
        dual.pip.window_source,
        settings_contract::DualCamWindowSource::RearInPip
    );
}
