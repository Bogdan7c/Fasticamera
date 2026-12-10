//! Правило «`Horizon` в `4K` — только до `30 к/с`» (решение владельца 10.12.2026) на чистых значениях:
//! что держит инвариант на каждом пути записи и чего правило НЕ трогает.

use settings_contract::*;

fn settings_at(resolution: VideoResolution, fps: VideoFps) -> AppSettings {
    let mut settings = AppSettings::default();
    settings.choose_video_default(VideoQuickChoice::Resolution(resolution));
    settings.choose_video_default(VideoQuickChoice::Fps(fps));
    settings
}

#[test]
fn live_format_change_moves_horizon_to_standard_only_when_the_new_format_forbids_it() {
    let mut settings = settings_at(VideoResolution::Uhd4K, VideoFps::Fps30);
    settings.choose_video_live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon));
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Horizon);

    // 1080p60 — Horizon допустим: режим остался.
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P1080));
    settings.choose_video_live(VideoQuickChoice::Fps(VideoFps::Fps60));
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Horizon);

    // Снова 4K (при 60 к/с): Horizon уходит.
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::Uhd4K));
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Standard);
}

#[test]
fn other_modes_survive_any_format_change() {
    let mut settings = AppSettings::default();
    for mode in [StabilizationMode::Off, StabilizationMode::Action] {
        settings.choose_video_live(VideoQuickChoice::Stabilization(mode));
        for resolution in [VideoResolution::Uhd4K, VideoResolution::P1080, VideoResolution::P720] {
            settings.choose_video_live(VideoQuickChoice::Resolution(resolution));
            for fps in VideoFps::STANDARD_ALL {
                settings.choose_video_live(VideoQuickChoice::Fps(fps));
                assert_eq!(settings.video.stabilization.mode, mode, "{resolution:?} {fps:?}");
            }
        }
    }
}

#[test]
fn unavailability_is_judged_by_the_format_of_each_set() {
    let mut settings = AppSettings::default();
    let horizon = VideoQuickChoice::Stabilization(StabilizationMode::Horizon);
    // Оба набора на заводском 4K60: оба отказывают с одной причиной.
    assert_eq!(
        settings.video_live_choice_unavailability(horizon),
        Some(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K)
    );
    assert_eq!(
        settings.video_default_choice_unavailability(horizon),
        Some(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K)
    );

    // Живой формат ушёл на 1080p, умолчания остались 4K60: наборы судятся по разному.
    settings.choose_video_live(VideoQuickChoice::Resolution(VideoResolution::P1080));
    assert_eq!(settings.video_live_choice_unavailability(horizon), None);
    assert_eq!(
        settings.video_default_choice_unavailability(horizon),
        Some(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K)
    );

    // Выборы формата и цвета правило не ограничивает никогда.
    for choice in [
        VideoQuickChoice::Resolution(VideoResolution::Uhd4K),
        VideoQuickChoice::Fps(VideoFps::Fps60),
        VideoQuickChoice::ColorMode(VideoColorMode::Log),
        VideoQuickChoice::ViewAssist(ViewAssistMode::Rec709Preview),
        VideoQuickChoice::Stabilization(StabilizationMode::Action),
    ] {
        assert_eq!(settings.video_live_choice_unavailability(choice), None, "{choice:?}");
        assert_eq!(settings.video_default_choice_unavailability(choice), None, "{choice:?}");
    }
}

#[test]
fn launch_normalises_both_sets_even_for_a_kept_group_with_a_reset_format() {
    let mut settings = AppSettings::default();
    // Стабилизация помнится, формат сбрасывается к умолчанию (4K60): Horizon из живого набора не имеет права остаться.
    settings.preserve.video_stabilization = Preserve::Keep;
    settings.preserve.video_format = Preserve::Reset;
    settings.video.stabilization.mode = StabilizationMode::Horizon;
    settings.video.resolution = VideoResolution::P1080;
    settings.video_defaults.stabilization = StabilizationMode::Horizon;

    settings.prepare_video_for_launch();

    assert_eq!(
        settings.video.resolution,
        VideoResolution::Uhd4K,
        "формат сброшен к умолчанию"
    );
    assert_eq!(settings.video.stabilization.mode, StabilizationMode::Standard);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Standard);
}
