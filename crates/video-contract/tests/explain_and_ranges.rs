//! Объяснение «выбрано → применится» для подписей экрана, зажим числового ввода и
//! словарь цвета / Auto Low Light FPS (решения владельца 09.12.2026).

#![allow(clippy::expect_used)]

use video_contract::{
    AudioGainDb, BitrateLimitOutcome, BitratePreset, BitratePresetOutcome, HdrStandard, HdrStandardOfProfile,
    HorizonBehavior, LowLightFpsFloor, ManualBitrateMbps, PresetFallbackReason, RangeClamp, StabilizationMode,
    StabilizationSensitivity, VideoBitrateKbps, VideoCodec, VideoColorMode, VideoColorProfile, VideoDeviceLimits,
    VideoFps, VideoProfileRequest, VideoResolution, explain_video_profile, resolve_video_profile,
};

fn kbps(value: u32) -> VideoBitrateKbps {
    VideoBitrateKbps::new_kbps(value).expect("допустимый битрейт")
}

fn request(
    resolution: VideoResolution,
    fps: VideoFps,
    color: VideoColorProfile,
    preset: BitratePreset,
) -> VideoProfileRequest {
    VideoProfileRequest {
        resolution,
        fps,
        color,
        codec: VideoCodec::Hevc,
        bitrate_preset: preset,
        ..VideoProfileRequest::default()
    }
}

#[test]
fn social_preset_works_on_1080p_sdr_and_falls_back_to_standard_on_4k_hdr() {
    let limits = VideoDeviceLimits::oneplus_cph2447();

    let sdr = explain_video_profile(
        &request(
            VideoResolution::P1080,
            VideoFps::Fps30,
            VideoColorProfile::Sdr8Rec709,
            BitratePreset::Social,
        ),
        &limits,
    );
    assert_eq!(sdr.bitrate.selected_preset, BitratePreset::Social);
    assert_eq!(sdr.bitrate.preset, BitratePresetOutcome::AsSelected);
    assert_eq!(sdr.bitrate.applied_kbps, kbps(12_000));
    assert_eq!(sdr.bitrate.limit, BitrateLimitOutcome::WithinDeviceLimit);

    let hdr_request = request(
        VideoResolution::Uhd4K,
        VideoFps::Fps60,
        VideoColorProfile::Hdr10Hlg,
        BitratePreset::Social,
    );
    let hdr = explain_video_profile(&hdr_request, &limits);
    assert_eq!(hdr.bitrate.selected_preset, BitratePreset::Social);
    assert_eq!(
        hdr.bitrate.preset,
        BitratePresetOutcome::FellBack {
            effective: BitratePreset::Standard,
            reason: PresetFallbackReason::SocialOnlyFor1080pSdr,
        }
    );
    assert_eq!(hdr.bitrate.applied_kbps, kbps(60_000), "таблица Standard 4K60 10-бит");
    // Объяснение не расходится с тем, что получит кодер.
    let resolved = resolve_video_profile(&hdr_request, &limits);
    assert_eq!(resolved.effective_bitrate_preset, BitratePreset::Standard);
    assert_eq!(resolved.bitrate_kbps, hdr.bitrate.applied_kbps);
}

#[test]
fn manual_220_at_1080p24_is_clamped_to_the_device_cap() {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let manual = ManualBitrateMbps::try_from(220).expect("220");
    let explained = explain_video_profile(
        &request(
            VideoResolution::P1080,
            VideoFps::Fps24,
            VideoColorProfile::Sdr8Rec709,
            BitratePreset::ManualMbps(manual),
        ),
        &limits,
    );
    assert_eq!(explained.bitrate.preset, BitratePresetOutcome::AsSelected);
    assert_eq!(explained.bitrate.requested_kbps, kbps(220_000));
    assert_eq!(explained.bitrate.device_cap_kbps, kbps(50_000));
    assert_eq!(
        explained.bitrate.applied_kbps,
        kbps(50_000),
        "кодер получит потолок, а не 220"
    );
    assert_eq!(explained.bitrate.limit, BitrateLimitOutcome::ClampedToDeviceLimit);
}

#[test]
fn horizon_lock_is_leveling_in_4k_and_full_lock_in_1080p() {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let horizon_at = |resolution| {
        explain_video_profile(
            &VideoProfileRequest {
                resolution,
                fps: VideoFps::Fps30,
                stabilization: StabilizationMode::Horizon,
                ..VideoProfileRequest::default()
            },
            &limits,
        )
        .horizon
    };
    let uhd = horizon_at(VideoResolution::Uhd4K);
    assert_eq!(uhd.selected, StabilizationMode::Horizon);
    assert_eq!(uhd.effective, HorizonBehavior::Leveling);
    let full_hd = horizon_at(VideoResolution::P1080);
    assert_eq!(full_hd.effective, HorizonBehavior::Full360Lock);
}

#[test]
fn keyboard_numbers_are_clamped_to_the_nearest_edge_and_report_it() {
    let above = ManualBitrateMbps::clamped_from(500);
    assert_eq!(above.value, ManualBitrateMbps::MAX);
    assert_eq!(above.value.value(), 220);
    assert_eq!(above.clamp, RangeClamp::LoweredToMaximum);
    assert!(above.was_clamped());

    let below = ManualBitrateMbps::clamped_from(0);
    assert_eq!(below.value.value(), 1);
    assert_eq!(below.clamp, RangeClamp::RaisedToMinimum);

    let inside = ManualBitrateMbps::clamped_from(75);
    assert_eq!(inside.value.value(), 75);
    assert_eq!(inside.clamp, RangeClamp::WithinRange);
    assert!(!inside.was_clamped());

    let sensitivity = StabilizationSensitivity::clamped_from(150);
    assert_eq!(sensitivity.value.value(), 100);
    assert_eq!(sensitivity.clamp, RangeClamp::LoweredToMaximum);
    assert_eq!(
        StabilizationSensitivity::clamped_from(-5).value,
        StabilizationSensitivity::MIN
    );

    let gain = AudioGainDb::clamped_from(-40);
    assert_eq!(gain.value.value(), -24);
    assert_eq!(gain.clamp, RangeClamp::RaisedToMinimum);
    assert_eq!(AudioGainDb::clamped_from(30).value, AudioGainDb::MAX);
    assert_eq!(AudioGainDb::clamped_from(6).value.value(), 6);
}

#[test]
fn low_light_floor_halves_within_the_family_and_24_never_drops() {
    assert_eq!(
        VideoFps::Fps60.low_light_floor(),
        LowLightFpsFloor::DropTo { floor_fps: 30 }
    );
    assert_eq!(
        VideoFps::Fps50.low_light_floor(),
        LowLightFpsFloor::DropTo { floor_fps: 25 }
    );
    assert_eq!(
        VideoFps::Fps30.low_light_floor(),
        LowLightFpsFloor::DropTo { floor_fps: 24 }
    );
    assert_eq!(VideoFps::Fps24.low_light_floor(), LowLightFpsFloor::NoDrop);
}

#[test]
fn color_mode_and_hdr_standard_are_independent() {
    for standard in HdrStandard::ALL {
        let hdr = VideoColorProfile::for_mode(VideoColorMode::Hdr, standard);
        assert_eq!(hdr.mode(), VideoColorMode::Hdr);
        assert_eq!(hdr.hdr_standard(), HdrStandardOfProfile::Hdr(standard));
        assert_eq!(
            VideoColorProfile::for_mode(VideoColorMode::Sdr, standard),
            VideoColorProfile::Sdr8Rec709
        );
        assert_eq!(
            VideoColorProfile::for_mode(VideoColorMode::Log, standard),
            VideoColorProfile::LogAcescct
        );
    }
    assert_eq!(
        VideoColorProfile::LogAcescct.hdr_standard(),
        HdrStandardOfProfile::NotHdr
    );
}
