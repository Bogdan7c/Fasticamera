//! `Horizon` в `4K` — только до `30 к/с` (решение 10.12.2026) на уровне экрана: недоступный выбор получает отказ, а
//! автоматический переход на `Standard` после смены формата сопровождается плашкой.

use settings_contract::{SettingChange, VideoQuickChoice};
use video_contract::{StabilizationMode, VideoFps, VideoResolution};

use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::look_view::ProblemKind;
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::test_support::{Screen, settings_facts};
use crate::tools::{ToolId, ToolOption};
use crate::video::VideoAlert;

/// Экран VIDEO с открытой карточкой STAB и снимком настроек `4K` на `fps` со стабилизацией `mode`.
fn stab_card_at(fps: VideoFps, mode: StabilizationMode) -> Screen {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| {
        settings.video.resolution = VideoResolution::Uhd4K;
        settings.video.fps = fps;
        settings.video.stabilization.mode = mode;
    }));
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Stabilization));
    screen
}

fn settings_changes(effects: &[Effect]) -> Vec<SettingChange> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Settings(change) => Some(change.clone()),
            _ => None,
        })
        .collect()
}

fn video_alert(screen: &Screen) -> Option<VideoAlert> {
    match screen.state.look().banner().map(|banner| &banner.kind) {
        Some(ProblemKind::Video(alert)) => Some(*alert),
        _ => None,
    }
}

#[test]
fn horizon_tap_in_4k60_is_rejected_and_nothing_goes_to_the_settings_owner() {
    let mut screen = stab_card_at(VideoFps::Fps60, StabilizationMode::Standard);
    let step = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(
        StabilizationMode::Horizon,
    )));
    assert_eq!(
        step.outcome,
        ActionOutcome::Rejected(Rejection::StabilizationUnavailableForFormat)
    );
    assert!(settings_changes(&step.effects).is_empty(), "{:?}", step.effects);
    assert_eq!(
        screen
            .state
            .rejections()
            .get(Rejection::StabilizationUnavailableForFormat),
        1,
        "отказ посчитан"
    );
}

#[test]
fn horizon_tap_in_4k30_goes_to_the_settings_owner() {
    let mut screen = stab_card_at(VideoFps::Fps30, StabilizationMode::Standard);
    let step = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(
        StabilizationMode::Horizon,
    )));
    assert_eq!(step.outcome, ActionOutcome::Applied);
    assert_eq!(
        settings_changes(&step.effects),
        vec![SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Horizon
        ))]
    );
}

#[test]
fn other_modes_stay_selectable_in_4k60() {
    let mut screen = stab_card_at(VideoFps::Fps60, StabilizationMode::Standard);
    for mode in [StabilizationMode::Off, StabilizationMode::Action] {
        let step = screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Stabilization(mode)));
        assert_eq!(step.outcome, ActionOutcome::Applied, "{mode:?}");
    }
}

#[test]
fn a_format_change_that_moves_horizon_to_standard_raises_the_notice() {
    let mut screen = stab_card_at(VideoFps::Fps30, StabilizationMode::Horizon);
    assert_eq!(video_alert(&screen), None);

    // Владелец настроек принял 4K60 и сам перевёл стабилизацию на Standard.
    screen.step(settings_facts(|settings| {
        settings.video.resolution = VideoResolution::Uhd4K;
        settings.video.fps = VideoFps::Fps60;
        settings.video.stabilization.mode = StabilizationMode::Standard;
    }));
    assert_eq!(video_alert(&screen), Some(VideoAlert::HorizonUnavailableUsingStandard));
    assert_eq!(
        crate::widget::problem_banner::problem_text(&ProblemKind::Video(VideoAlert::HorizonUnavailableUsingStandard)),
        "HORIZON NEEDS 30 FPS: USING STANDARD"
    );
}

#[test]
fn a_manual_mode_change_or_a_harmless_format_change_raises_no_notice() {
    let mut screen = stab_card_at(VideoFps::Fps30, StabilizationMode::Horizon);
    // Человек сам выбрал Action на том же формате.
    screen.step(settings_facts(|settings| {
        settings.video.fps = VideoFps::Fps30;
        settings.video.stabilization.mode = StabilizationMode::Action;
    }));
    assert_eq!(video_alert(&screen), None, "ручной выбор режима — не перевод");

    // Формат сменился на 1080p60, Horizon там допустим и остался.
    let mut screen = stab_card_at(VideoFps::Fps30, StabilizationMode::Horizon);
    screen.step(settings_facts(|settings| {
        settings.video.resolution = VideoResolution::P1080;
        settings.video.fps = VideoFps::Fps60;
        settings.video.stabilization.mode = StabilizationMode::Horizon;
    }));
    assert_eq!(
        video_alert(&screen),
        None,
        "формат допускает Horizon: переводить нечего"
    );
}

#[test]
fn no_notice_while_the_settings_page_is_open() {
    let mut screen = stab_card_at(VideoFps::Fps30, StabilizationMode::Horizon);
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    assert!(screen.state.is_settings_page_open());

    screen.step(settings_facts(|settings| {
        settings.video.resolution = VideoResolution::Uhd4K;
        settings.video.fps = VideoFps::Fps60;
        settings.video.stabilization.mode = StabilizationMode::Standard;
    }));
    assert_eq!(video_alert(&screen), None, "перевод случился на странице настроек");
}
