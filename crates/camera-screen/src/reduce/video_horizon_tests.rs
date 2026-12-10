//! Факты стабилизатора для индикатора уровня: принимаются только в «VIDEO + Horizon», дебаунс живёт по времени
//! действий экрана и сбрасывается выходом из режима, сменой стабилизации и потерей фактов.

use video_contract::StabilizationMode;

use crate::action::ScreenAction;
use crate::level_horizon::{HorizonLevelStatus, HorizonLeveling, HorizonReferenceState, VideoHorizonFacts};
use crate::modes::CaptureMode;
use crate::test_support::{Screen, at_ms, settings_facts};

/// Факты с остатком `residual_deg` градусов (0 — «ровно»).
fn facts(residual_deg: f32) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: 0.2,
        display_zoom: 1.0,
        file_tilt_rad: Some(residual_deg.to_radians()),
        leveling: if residual_deg == 0.0 {
            HorizonLeveling::Level
        } else {
            HorizonLeveling::AtLimit {
                residual_roll_rad: residual_deg.to_radians(),
            }
        },
        reference: HorizonReferenceState::Available,
    }
}

fn send(screen: &mut Screen, facts: Option<VideoHorizonFacts>, milliseconds: i64) {
    screen.step(ScreenAction::VideoHorizonFactsChanged {
        facts,
        at: at_ms(milliseconds),
    });
}

fn status(screen: &Screen) -> Option<HorizonLevelStatus> {
    screen
        .state
        .video()
        .horizon_level()
        .reading()
        .map(|reading| reading.status)
}

/// Экран в режиме VIDEO со стабилизацией `mode`.
fn video_screen_with(mode: StabilizationMode) -> Screen {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| settings.video.stabilization.mode = mode));
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen
}

#[test]
fn facts_are_accepted_in_video_horizon_and_drive_the_reading() {
    let mut screen = video_screen_with(StabilizationMode::Horizon);
    assert!(screen.state.is_horizon_level_mode());
    send(&mut screen, Some(facts(0.0)), 0);
    assert_eq!(status(&screen), Some(HorizonLevelStatus::Level));
    let reading = screen.state.video().horizon_level().reading().expect("факты приняты");
    assert!((reading.counter_rotation_rad - 0.2).abs() < 1e-6);
}

#[test]
fn facts_outside_video_horizon_are_ignored() {
    // VIDEO, но стабилизация Standard.
    let mut standard = video_screen_with(StabilizationMode::Standard);
    assert!(!standard.state.is_horizon_level_mode());
    send(&mut standard, Some(facts(0.0)), 0);
    assert_eq!(status(&standard), None);

    // Horizon в настройках, но режим PHOTO.
    let mut photo = Screen::ready();
    photo.step(settings_facts(|settings| {
        settings.video.stabilization.mode = StabilizationMode::Horizon
    }));
    assert!(!photo.state.is_horizon_level_mode());
    send(&mut photo, Some(facts(0.0)), 0);
    assert_eq!(status(&photo), None);
}

#[test]
fn a_single_bad_frame_is_held_and_a_sustained_one_enters_at_limit_by_ticks_alone() {
    let mut screen = video_screen_with(StabilizationMode::Horizon);
    send(&mut screen, Some(facts(2.0)), 0);
    assert_eq!(
        status(&screen),
        Some(HorizonLevelStatus::Level),
        "один кадр — не предел"
    );
    // Новых фактов нет, идёт только время экрана: удержание досчитывается.
    screen.step(ScreenAction::Tick(at_ms(299)));
    assert_eq!(status(&screen), Some(HorizonLevelStatus::Level));
    screen.step(ScreenAction::Tick(at_ms(300)));
    assert_eq!(status(&screen), Some(HorizonLevelStatus::AtLimit));
}

#[test]
fn losing_the_facts_resets_the_debounce_and_the_next_hold_starts_from_scratch() {
    let mut screen = video_screen_with(StabilizationMode::Horizon);
    send(&mut screen, Some(facts(2.0)), 0);
    screen.step(ScreenAction::Tick(at_ms(250)));
    send(&mut screen, None, 260);
    assert_eq!(status(&screen), None, "фактов нет — рисовать нечего");
    // Новые факты после потери: 300 мс отсчитываются заново, а не с метки 0.
    send(&mut screen, Some(facts(2.0)), 270);
    screen.step(ScreenAction::Tick(at_ms(560)));
    assert_eq!(status(&screen), Some(HorizonLevelStatus::Level));
    screen.step(ScreenAction::Tick(at_ms(570)));
    assert_eq!(status(&screen), Some(HorizonLevelStatus::AtLimit));
}

#[test]
fn leaving_video_and_switching_the_stabilization_off_horizon_reset_the_debounce() {
    let mut screen = video_screen_with(StabilizationMode::Horizon);
    send(&mut screen, Some(facts(2.0)), 0);
    screen.step(ScreenAction::Tick(at_ms(400)));
    assert_eq!(status(&screen), Some(HorizonLevelStatus::AtLimit));

    // Выход в PHOTO.
    screen.step(ScreenAction::ModeSelected(CaptureMode::Photo));
    assert_eq!(status(&screen), None);
    // Возврат в VIDEO: «предел» не воскресает, начинается с чистого листа.
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(status(&screen), None);
    send(&mut screen, Some(facts(0.0)), 500);
    assert_eq!(status(&screen), Some(HorizonLevelStatus::Level));

    // Смена стабилизации с Horizon на Standard.
    screen.step(settings_facts(|settings| {
        settings.video.stabilization.mode = StabilizationMode::Standard
    }));
    assert_eq!(status(&screen), None);
}

#[test]
fn a_missing_reference_is_shown_at_once_as_its_own_state() {
    let mut screen = video_screen_with(StabilizationMode::Horizon);
    send(&mut screen, Some(facts(0.0)), 0);
    send(
        &mut screen,
        Some(VideoHorizonFacts {
            counter_rotation_rad: 0.0,
            display_zoom: 1.0,
            file_tilt_rad: None,
            leveling: HorizonLeveling::Level,
            reference: HorizonReferenceState::Missing,
        }),
        16,
    );
    assert_eq!(status(&screen), Some(HorizonLevelStatus::NoReference));
}

#[test]
fn facts_add_no_effects_and_do_not_touch_the_preview_arming() {
    let mut screen = video_screen_with(StabilizationMode::Horizon);
    let transition = screen.step(ScreenAction::VideoHorizonFactsChanged {
        facts: Some(facts(2.0)),
        at: at_ms(0),
    });
    assert!(transition.effects.is_empty(), "{:?}", transition.effects);
}
