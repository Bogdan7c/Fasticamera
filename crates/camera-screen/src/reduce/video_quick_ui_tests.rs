//! Быстрые ручки экрана VIDEO (поповер формата, View Assist) меняют **живые** значения:
//! экран шлёт только `SettingChange::VideoQuick`, умолчания `Settings` не трогаются (решение 09.12.2026, пункт A).

use settings_contract::{HdrStandard, SettingChange, VideoQuickChoice};
use video_contract::{VideoColorMode, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode};

use crate::action::ScreenAction;
use crate::effect::{Effect, VideoScreenIntent};
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, NoChangeReason};
use crate::state::PanelState;
use crate::test_support::{Screen, settings_facts};

/// Все изменения настроек, которые выдал шаг экрана.
fn setting_changes(effects: &[Effect]) -> Vec<SettingChange> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Settings(change) => Some(change.clone()),
            _ => None,
        })
        .collect()
}

fn video_with_open_popover() -> Screen {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFormatPillTapped);
    assert_eq!(screen.state.panel, PanelState::VideoFormatPopover);
    screen
}

#[test]
fn format_popover_resolution_and_fps_emit_live_quick_choices_only() {
    let mut screen = video_with_open_popover();

    let resolution = screen.step(ScreenAction::VideoResolutionSelected(VideoResolution::P1080));
    assert_eq!(resolution.outcome, ActionOutcome::Applied);
    assert_eq!(
        setting_changes(&resolution.effects),
        vec![SettingChange::VideoQuick(VideoQuickChoice::Resolution(
            VideoResolution::P1080
        ))]
    );

    let fps = screen.step(ScreenAction::VideoFpsSelected(VideoFps::Fps24));
    assert_eq!(
        setting_changes(&fps.effects),
        vec![SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps24))]
    );
}

#[test]
fn format_popover_color_sends_mode_and_respects_preferred_hdr_standard() {
    let mut screen = video_with_open_popover();
    // Живой цвет — HDR с предпочтённым стандартом PQ.
    screen.step(settings_facts(|settings| {
        settings.video.hdr_standard = HdrStandard::Pq;
        settings.video.color = VideoColorProfile::Hdr10Pq;
    }));

    // Тап «HDR» при уже включённом HDR другого стандарта — тот же режим: изменения нет (без вечного повтора).
    let same_mode = screen.step(ScreenAction::VideoColorProfileSelected(VideoColorProfile::Hdr10Hlg));
    assert_eq!(
        same_mode.outcome,
        ActionOutcome::NoChange(NoChangeReason::ValueUnchanged)
    );
    assert!(setting_changes(&same_mode.effects).is_empty());

    // Смена режима уходит режимом, а не профилем: стандарт HDR выбирает `Settings`.
    let log = screen.step(ScreenAction::VideoColorProfileSelected(VideoColorProfile::LogAcescct));
    assert_eq!(
        setting_changes(&log.effects),
        vec![SettingChange::VideoQuick(VideoQuickChoice::ColorMode(
            VideoColorMode::Log
        ))]
    );
}

#[test]
fn view_assist_toggle_emits_live_quick_choice_and_recorder_intent() {
    let mut screen = video_with_open_popover();
    screen.step(settings_facts(|settings| {
        settings.video.color = VideoColorProfile::LogAcescct;
        settings.video.view_assist = ViewAssistMode::FlatLog;
    }));

    let toggled = screen.step(ScreenAction::VideoViewAssistToggled);
    assert_eq!(toggled.outcome, ActionOutcome::Applied);
    assert_eq!(
        setting_changes(&toggled.effects),
        vec![SettingChange::VideoQuick(VideoQuickChoice::ViewAssist(
            ViewAssistMode::Rec709Preview
        ))]
    );
    assert!(
        toggled
            .effects
            .contains(&Effect::Video(VideoScreenIntent::SetViewAssist(
                ViewAssistMode::Rec709Preview
            )))
    );
}
