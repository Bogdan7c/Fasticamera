//! Матрица тестов детерминированного резолвера `resolve_video_profile`.

#![allow(clippy::expect_used)]

use video_contract::{
    AacBitrateKbps, AudioFormat, AudioPipelineMode, BitratePreset, ContainerFormat, DualCamToggle, HorizonBehavior,
    ManualBitrateMbps, PcmBitDepth, ProfileAdjustment, SlowMoBehavior, StabilizationMode, VideoBitrateKbps,
    VideoCameraRole, VideoCaptureKind, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest,
    VideoResolution, ViewAssistMode, container_for_audio, resolve_video_profile,
};

fn default_request() -> VideoProfileRequest {
    VideoProfileRequest::default()
}

#[test]
fn ten_bit_profiles_upgrade_h264_to_hevc_and_sdr8_keeps_h264() {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    for color in [
        VideoColorProfile::Hdr10Hlg,
        VideoColorProfile::Hdr10Pq,
        VideoColorProfile::LogAcescct,
    ] {
        let resolved = resolve_video_profile(
            &VideoProfileRequest {
                codec: VideoCodec::H264,
                color,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(resolved.codec, VideoCodec::Hevc, "{color:?} требует HEVC Main 10");
        assert_eq!(
            resolved.adjustments,
            vec![ProfileAdjustment::CodecUpgradedToHevcFor10Bit],
            "{color:?}"
        );
    }

    let sdr = resolve_video_profile(
        &VideoProfileRequest {
            codec: VideoCodec::H264,
            color: VideoColorProfile::Sdr8Rec709,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(sdr.codec, VideoCodec::H264);
    assert!(sdr.adjustments.is_empty());
}

#[test]
fn front_camera_limits_50_and_60_fps_to_30_while_keeping_24_and_30() {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    for fps in [VideoFps::Fps24, VideoFps::Fps30] {
        let resolved = resolve_video_profile(
            &VideoProfileRequest {
                camera: VideoCameraRole::Front,
                fps,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(resolved.capture_fps, fps);
        assert_eq!(resolved.output_fps, fps);
        assert!(resolved.adjustments.is_empty());
    }

    for fps in [VideoFps::Fps50, VideoFps::Fps60] {
        let resolved = resolve_video_profile(
            &VideoProfileRequest {
                camera: VideoCameraRole::Front,
                fps,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(resolved.capture_fps, VideoFps::Fps30);
        assert_eq!(resolved.output_fps, VideoFps::Fps30);
        assert_eq!(
            resolved.adjustments,
            vec![ProfileAdjustment::FpsLimitedByCamera {
                requested: fps,
                effective: VideoFps::Fps30,
            }]
        );
    }
}

#[test]
fn dual_cam_records_only_24_or_30_fps_at_every_resolution_with_front_paired_at_capture_fps() {
    // Решение владельца 09.12.2026: Dual-Cam пишет только 24/30 fps при любом разрешении, обе камеры на одной частоте.
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let resolutions = [VideoResolution::P720, VideoResolution::P1080, VideoResolution::Uhd4K];

    for resolution in resolutions {
        // 50 / 60 / 120 честно ограничиваются до 30 с корректировкой для плашки.
        for requested in [VideoFps::Fps50, VideoFps::Fps60, VideoFps::Fps120] {
            let resolved = resolve_video_profile(
                &VideoProfileRequest {
                    camera: VideoCameraRole::DualCamRearPlusFront,
                    resolution,
                    fps: requested,
                    ..default_request()
                },
                &limits,
            );
            assert_eq!(resolved.dual_cam, DualCamToggle::On);
            assert_eq!(resolved.capture_fps, VideoFps::Fps30, "{resolution:?} {requested:?}");
            assert_eq!(resolved.output_fps, VideoFps::Fps30, "{resolution:?} {requested:?}");
            assert_eq!(resolved.front_pip_fps, Some(VideoFps::Fps30));
            assert_eq!(resolved.front_pip_dimensions, Some((2304, 1728)));
            assert_eq!(
                resolved.adjustments,
                vec![ProfileAdjustment::FpsLimitedByCamera {
                    requested,
                    effective: VideoFps::Fps30,
                }],
                "{resolution:?} {requested:?}"
            );
        }

        // 24 и 30 проходят без отката, фронталка пишет на той же частоте.
        for fps in [VideoFps::Fps24, VideoFps::Fps30] {
            let resolved = resolve_video_profile(
                &VideoProfileRequest {
                    camera: VideoCameraRole::DualCamRearPlusFront,
                    resolution,
                    fps,
                    ..default_request()
                },
                &limits,
            );
            assert_eq!(resolved.dual_cam, DualCamToggle::On);
            assert_eq!(resolved.capture_fps, fps, "{resolution:?}");
            assert_eq!(resolved.output_fps, fps, "{resolution:?}");
            assert_eq!(resolved.front_pip_fps, Some(fps), "{resolution:?}");
            assert_eq!(resolved.front_pip_dimensions, Some((2304, 1728)));
            assert!(resolved.adjustments.is_empty(), "{resolution:?} {fps:?}");
        }
    }
}

#[test]
fn single_camera_profiles_have_no_front_pip() {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    for camera in [VideoCameraRole::MainRear, VideoCameraRole::Front] {
        let resolved = resolve_video_profile(
            &VideoProfileRequest {
                camera,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(resolved.dual_cam, DualCamToggle::Off);
        assert_eq!(resolved.front_pip_fps, None);
        assert_eq!(resolved.front_pip_dimensions, None);
    }
}

#[test]
fn horizon_behavior_resolves_to_leveling_in_4k_and_360_lock_in_1080p_and_720p() {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let uhd = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            stabilization: StabilizationMode::Horizon,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(uhd.horizon_behavior, HorizonBehavior::Leveling);

    for res in [VideoResolution::P1080, VideoResolution::P720] {
        let resolved = resolve_video_profile(
            &VideoProfileRequest {
                resolution: res,
                stabilization: StabilizationMode::Horizon,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(resolved.horizon_behavior, HorizonBehavior::Full360Lock, "{res:?}");
    }

    for mode in [
        StabilizationMode::Off,
        StabilizationMode::Standard,
        StabilizationMode::Action,
    ] {
        for res in VideoResolution::ALL {
            let resolved = resolve_video_profile(
                &VideoProfileRequest {
                    resolution: res,
                    stabilization: mode,
                    ..default_request()
                },
                &limits,
            );
            assert_eq!(resolved.horizon_behavior, HorizonBehavior::Disabled);
        }
    }
}

#[test]
fn social_preset_applies_strictly_to_1080p_sdr_and_falls_back_silently_elsewhere() {
    let limits = VideoDeviceLimits::oneplus_cph2447();

    for (fps, expected_kbps) in [
        (VideoFps::Fps24, 12_000),
        (VideoFps::Fps30, 12_000),
        (VideoFps::Fps50, 16_000),
        (VideoFps::Fps60, 16_000),
    ] {
        let active = resolve_video_profile(
            &VideoProfileRequest {
                resolution: VideoResolution::P1080,
                fps,
                color: VideoColorProfile::Sdr8Rec709,
                bitrate_preset: BitratePreset::Social,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(active.effective_bitrate_preset, BitratePreset::Social);
        assert_eq!(active.bitrate_kbps.as_kbps(), expected_kbps);
        assert!(active.adjustments.is_empty());
    }

    for resolution in VideoResolution::ALL {
        for color in VideoColorProfile::ALL {
            if resolution == VideoResolution::P1080 && color == VideoColorProfile::Sdr8Rec709 {
                continue;
            }
            let fallback = resolve_video_profile(
                &VideoProfileRequest {
                    resolution,
                    fps: VideoFps::Fps60,
                    color,
                    bitrate_preset: BitratePreset::Social,
                    ..default_request()
                },
                &limits,
            );
            assert_eq!(
                fallback.effective_bitrate_preset,
                BitratePreset::Standard,
                "{resolution:?} × {color:?}"
            );
            assert!(
                fallback.adjustments.is_empty(),
                "откат Social на Standard обязан идти без предупреждений: {:?}",
                fallback.adjustments
            );
        }
    }
}

#[test]
fn youtube_high_maximum_and_manual_presets_respect_tables_and_device_limits() {
    let limits = VideoDeviceLimits::oneplus_cph2447();

    let yt_4k60_hdr = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            color: VideoColorProfile::Hdr10Hlg,
            bitrate_preset: BitratePreset::YouTube,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(yt_4k60_hdr.bitrate_kbps.as_kbps(), 75_000);
    assert!(yt_4k60_hdr.adjustments.is_empty());

    let yt_720p30_hdr = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P720,
            fps: VideoFps::Fps30,
            color: VideoColorProfile::Hdr10Pq,
            bitrate_preset: BitratePreset::YouTube,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(yt_720p30_hdr.bitrate_kbps.as_kbps(), 6_500);

    // Повышенный High для 4K30 HDR и 1080p60 по решению A1.
    let high_4k30_hdr = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps30,
            color: VideoColorProfile::LogAcescct,
            bitrate_preset: BitratePreset::High,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(high_4k30_hdr.bitrate_kbps.as_kbps(), 85_000);

    let high_1080p60_hdr = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps60,
            color: VideoColorProfile::Hdr10Pq,
            bitrate_preset: BitratePreset::High,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(high_1080p60_hdr.bitrate_kbps.as_kbps(), 52_000);

    // Maximum для 4K60 HDR на CPH2447 = 80 Мбит/с (безопасный потолок запроса из сессии 00).
    let max_4k60_hdr = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            color: VideoColorProfile::Hdr10Hlg,
            bitrate_preset: BitratePreset::Maximum,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(max_4k60_hdr.bitrate_kbps.as_kbps(), 80_000);

    // Manual 150 Mbps на 4K60 HDR зажимается до 80 Мбит/с с явной причиной.
    let manual_clamped = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            color: VideoColorProfile::Hdr10Hlg,
            bitrate_preset: BitratePreset::ManualMbps(ManualBitrateMbps::try_from(150).expect("в 1..=220")),
            ..default_request()
        },
        &limits,
    );
    assert_eq!(manual_clamped.bitrate_kbps.as_kbps(), 80_000);
    assert_eq!(
        manual_clamped.adjustments,
        vec![ProfileAdjustment::BitrateClampedToDeviceLimit {
            requested_kbps: VideoBitrateKbps::new_kbps(150_000).expect("валидно"),
            clamped_kbps: VideoBitrateKbps::new_kbps(80_000).expect("валидно"),
        }]
    );
}

#[test]
fn log_acescct_bypasses_look_and_controls_view_assist_and_audio_containers() {
    let limits = VideoDeviceLimits::oneplus_cph2447();

    let log_default = resolve_video_profile(
        &VideoProfileRequest {
            color: VideoColorProfile::LogAcescct,
            view_assist: ViewAssistMode::FlatLog,
            audio_format: AudioFormat::WavLpcm {
                bits: PcmBitDepth::Bits24,
            },
            audio_pipeline: AudioPipelineMode::OwnDsp,
            ..default_request()
        },
        &limits,
    );
    assert!(log_default.bypass_look_and_tone_base);
    assert_eq!(log_default.view_assist, ViewAssistMode::FlatLog);
    assert_eq!(log_default.container, ContainerFormat::Mov);
    assert!(log_default.adjustments.is_empty());

    let log_assist = resolve_video_profile(
        &VideoProfileRequest {
            color: VideoColorProfile::LogAcescct,
            view_assist: ViewAssistMode::Rec709Preview,
            audio_format: AudioFormat::Aac {
                bitrate_kbps: AacBitrateKbps::Kbps320,
            },
            ..default_request()
        },
        &limits,
    );
    assert!(log_assist.bypass_look_and_tone_base);
    assert_eq!(log_assist.view_assist, ViewAssistMode::Rec709Preview);
    assert_eq!(log_assist.container, ContainerFormat::Mp4);

    // Вне LOG View Assist сбрасывается и Look не обходится.
    let sdr_assist = resolve_video_profile(
        &VideoProfileRequest {
            color: VideoColorProfile::Sdr8Rec709,
            view_assist: ViewAssistMode::Rec709Preview,
            ..default_request()
        },
        &limits,
    );
    assert!(!sdr_assist.bypass_look_and_tone_base);
    assert_eq!(sdr_assist.view_assist, ViewAssistMode::FlatLog);
    assert_eq!(
        sdr_assist.adjustments,
        vec![ProfileAdjustment::ViewAssistIgnoredOutsideLog]
    );
    assert_eq!(
        container_for_audio(AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits16
        }),
        ContainerFormat::Mov
    );
}

#[test]
fn slow_mo_120_fps_behaviors_and_camera_restrictions() {
    let limits = VideoDeviceLimits::oneplus_cph2447();

    for (behavior, expected_out, expected_audio) in [
        (SlowMoBehavior::Slow4xTo30Fps, VideoFps::Fps30, false),
        (SlowMoBehavior::Slow5xTo24Fps, VideoFps::Fps24, false),
        (SlowMoBehavior::FullSpeed120FpsWithAudio, VideoFps::Fps120, true),
    ] {
        let main = resolve_video_profile(
            &VideoProfileRequest {
                camera: VideoCameraRole::MainRear,
                capture_kind: VideoCaptureKind::SlowMo(behavior),
                resolution: VideoResolution::Uhd4K,
                color: VideoColorProfile::Sdr8Rec709,
                ..default_request()
            },
            &limits,
        );
        assert_eq!(main.capture_fps, VideoFps::Fps120);
        assert_eq!(main.output_fps, expected_out);
        assert_eq!(main.records_audio, expected_audio);
        assert!(main.adjustments.is_empty());
    }

    // 4K 120 fps в HDR честно откатывается на SDR 8-bit.
    let slowmo_4k_hdr = resolve_video_profile(
        &VideoProfileRequest {
            camera: VideoCameraRole::MainRear,
            capture_kind: VideoCaptureKind::SlowMo(SlowMoBehavior::Slow4xTo30Fps),
            resolution: VideoResolution::Uhd4K,
            color: VideoColorProfile::Hdr10Hlg,
            ..default_request()
        },
        &limits,
    );
    assert_eq!(slowmo_4k_hdr.color, VideoColorProfile::Sdr8Rec709);
    assert!(
        slowmo_4k_hdr
            .adjustments
            .contains(&ProfileAdjustment::SlowMoColorDowngradedToSdr8For120Fps)
    );

    // На ширике и фронталке Slow-Mo честно отклоняется.
    for camera in [VideoCameraRole::UltraWideRear, VideoCameraRole::Front] {
        let unsupported = resolve_video_profile(
            &VideoProfileRequest {
                camera,
                capture_kind: VideoCaptureKind::SlowMo(SlowMoBehavior::Slow4xTo30Fps),
                fps: VideoFps::Fps60,
                ..default_request()
            },
            &limits,
        );
        assert!(
            unsupported
                .adjustments
                .contains(&ProfileAdjustment::SlowMoUnavailableOnCamera),
            "{camera:?}"
        );
        assert!(unsupported.records_audio);
    }
}
