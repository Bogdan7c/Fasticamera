//! Правила «умолчание + быстрый выбор» видео на чистых значениях (без файла): что меняет каждое
//! намерение и чего оно НЕ трогает (решение владельца 09.12.2026).

use settings_contract::*;

#[test]
fn live_choice_does_not_touch_the_default_and_default_choice_moves_both() {
    let mut settings = AppSettings::default();
    // `Horizon` в 4K доступен только до 30 к/с (решение 10.12.2026): живой формат — 4K30.
    settings.choose_video_live(VideoQuickChoice::Fps(VideoFps::Fps30));
    settings.choose_video_live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon));
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Horizon);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Standard);

    settings.choose_video_default(VideoQuickChoice::Stabilization(StabilizationMode::Off));
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Off);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Off);
    // Другие группы не тронуты.
    assert_eq!(settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(settings.video_defaults.resolution, VideoResolution::Uhd4K);
    assert_eq!(
        settings.video.fps,
        VideoFps::Fps30,
        "частота живого значения не тронута"
    );
    assert_eq!(
        settings.video_defaults.fps,
        VideoFps::Fps60,
        "частота умолчания не тронута"
    );
}

#[test]
fn launch_resets_only_reset_groups_and_always_turns_the_torch_off() {
    let mut settings = AppSettings::default();
    settings.preserve.video_format = Preserve::Keep;
    settings.preserve.video_color = Preserve::Reset;
    settings.preserve.video_stabilization = Preserve::Reset;
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P720));
    settings.choose_video_live(VideoQuickChoice::ColorMode(VideoColorMode::Log));
    settings.choose_video_live(VideoQuickChoice::ViewAssist(ViewAssistMode::Rec709Preview));
    settings.choose_video_live(VideoQuickChoice::Stabilization(StabilizationMode::Action));
    settings.video.torch = TorchVideoMode::Auto;

    settings.prepare_video_for_launch();

    assert_eq!(settings.video.resolution, VideoResolution::P720, "Keep: формат остался");
    assert_eq!(
        settings.video.color,
        VideoColorProfile::Sdr8Rec709,
        "Reset: цвет из умолчания"
    );
    assert_eq!(
        settings.video.view_assist,
        ViewAssistMode::FlatLog,
        "Reset: View Assist из умолчания"
    );
    assert_eq!(
        settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "Reset: стабилизация"
    );
    assert_eq!(settings.video.torch, TorchVideoMode::Off);
}

#[test]
fn hdr_standard_moves_only_hdr_profiles_and_old_pq_files_become_the_preference() {
    let mut settings = AppSettings::default();
    settings.choose_video_default(VideoQuickChoice::ColorMode(VideoColorMode::Hdr));
    settings.choose_video_live(VideoQuickChoice::ColorMode(VideoColorMode::Log));
    settings.choose_hdr_standard(HdrStandard::Pq);
    assert_eq!(settings.video_defaults.color, VideoColorProfile::Hdr10Pq);
    assert_eq!(
        settings.video.color,
        VideoColorProfile::LogAcescct,
        "LOG не превращается в HDR"
    );

    // Файл без предпочтения (старая схема), где живой цвет уже PQ: запуск делает PQ предпочтением.
    let mut legacy = AppSettings::default();
    legacy.preserve.video_color = Preserve::Keep;
    legacy.video.color = VideoColorProfile::Hdr10Pq;
    legacy.prepare_video_for_launch();
    assert_eq!(legacy.video.hdr_standard, HdrStandard::Pq);
}

#[test]
fn quality_of_the_inactive_audio_format_is_remembered_without_switching() {
    let mut video = VideoSettings::default();
    video.choose_wav_depth(PcmBitDepth::Bits16);
    assert_eq!(
        video.audio.format,
        AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps256
        },
        "активный AAC не тронут"
    );
    video.choose_audio_format_kind(AudioFormatKind::WavLpcm);
    assert_eq!(
        video.audio.format,
        AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits16
        }
    );
}

#[test]
fn quick_and_default_changes_report_the_settings_page_item() {
    assert_eq!(
        SettingChange::VideoQuick(VideoQuickChoice::ColorMode(VideoColorMode::Hdr)).item(),
        SettingItem::VideoColorProfile
    );
    assert_eq!(
        SettingChange::VideoDefault(VideoQuickChoice::Fps(VideoFps::Fps24)).item(),
        SettingItem::VideoFps
    );
    assert_eq!(
        SettingChange::VideoHdrStandard(HdrStandard::Pq).item(),
        SettingItem::VideoColorProfile
    );
    assert_eq!(
        SettingChange::VideoWavBitDepth(PcmBitDepth::Bits16).item(),
        SettingItem::VideoAudioFormat
    );
    assert_eq!(
        VideoQuickChoice::ViewAssist(ViewAssistMode::FlatLog).group(),
        VideoQuickGroup::Color
    );
}

#[test]
fn choosing_the_already_current_default_leaves_the_diverged_live_value_untouched() {
    let mut settings = AppSettings::default();
    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
    settings.choose_video_default(VideoQuickChoice::Fps(VideoFps::Fps30));
    settings.choose_video_default(VideoQuickChoice::ColorMode(VideoColorMode::Log));
    settings.choose_video_default(VideoQuickChoice::Stabilization(StabilizationMode::Action));
    // На экране съёмки выбрано другое, чем умолчание.
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::Uhd4K));
    settings.choose_video_live(VideoQuickChoice::Fps(VideoFps::Fps24));
    settings.choose_video_live(VideoQuickChoice::ColorMode(VideoColorMode::Sdr));
    settings.choose_video_live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon));
    let before = settings.clone();

    let repeated = [
        VideoQuickChoice::Resolution(VideoResolution::P1080),
        VideoQuickChoice::Fps(VideoFps::Fps30),
        VideoQuickChoice::ColorMode(VideoColorMode::Log),
        VideoQuickChoice::Stabilization(StabilizationMode::Action),
    ];
    for choice in repeated {
        assert!(settings.video_default_holds(choice), "{choice:?}: умолчание уже такое");
        settings.choose_video_default(choice);
    }

    assert_eq!(settings, before, "повторный выбор текущего умолчания ничего не меняет");
    assert_eq!(settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(settings.video.fps, VideoFps::Fps24);
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Horizon);
}

#[test]
fn choosing_a_different_default_still_moves_the_live_value_with_it() {
    let mut settings = AppSettings::default();
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P720));
    assert!(!settings.video_default_holds(VideoQuickChoice::Resolution(VideoResolution::P1080)));
    settings.choose_video_default(VideoQuickChoice::Resolution(VideoResolution::P1080));
    assert_eq!(settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(settings.video.resolution, VideoResolution::P1080);
}
