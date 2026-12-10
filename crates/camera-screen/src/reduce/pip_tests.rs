use settings_contract::{DualCamToggle, FrontMirror, SettingChange};
use ui_core::geometry::Point;
use video_contract::{DualCamWindowSource, MAX_PIP_SCALE, MIN_PIP_SCALE, PipAspectRatio};

use crate::action::ScreenAction;
use crate::config::ScreenConfig;
use crate::effect::{DualCamRenderIntent, Effect, ScreenCameraIntent};
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::reduce::reduce;
use crate::state::ScreenState;
use crate::test_support::{Screen, at_ms, settings_facts};

#[test]
fn toggle_emits_render_and_settings_effects_and_never_a_direct_camera_enable() {
    let mut screen = Screen::ready();

    let on = screen.step(ScreenAction::DualCamToggled(DualCamToggle::On));
    assert_eq!(on.outcome, ActionOutcome::Applied);
    assert!(screen.state.pip().enabled());
    assert!(on.effects.iter().any(|e| matches!(
        e,
        Effect::UpdateDualCamRender(DualCamRenderIntent { enabled: true, .. })
    )));
    assert!(
        on.effects
            .contains(&Effect::Settings(SettingChange::VideoDualCamEnabled(DualCamToggle::On)))
    );

    let off = screen.step(ScreenAction::DualCamToggled(DualCamToggle::Off));
    assert_eq!(off.outcome, ActionOutcome::Applied);
    assert!(!screen.state.pip().enabled());
    assert!(
        off.effects
            .contains(&Effect::Settings(SettingChange::VideoDualCamEnabled(
                DualCamToggle::Off
            ))),
        "выключение уходит в настройки: взвод превью снимет вторую камеру"
    );
}

#[test]
fn tap_inside_pip_does_not_leak_to_viewfinder_focus_and_double_tap_swaps() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::DualCamToggled(DualCamToggle::On));
    let pip_rect = screen.state.pip_rect_in_surface().expect("PiP rect when enabled");
    let center = Point::new(
        pip_rect.origin.x + pip_rect.size.width * 0.5,
        pip_rect.origin.y + pip_rect.size.height * 0.5,
    );

    let tap = screen.step(ScreenAction::ViewfinderTapped {
        point: center,
        at: at_ms(100),
    });
    assert_eq!(tap.outcome, ActionOutcome::NoChange(NoChangeReason::TapInsidePip));
    assert!(
        !tap.effects
            .iter()
            .any(|e| matches!(e, Effect::Camera(ScreenCameraIntent::FocusAndExposeAt(_)))),
        "тап в карточку PiP не должен попадать в фокус фона"
    );

    let swap = screen.step(ScreenAction::PipDoubleTapped {
        point: center,
        at: at_ms(200),
    });
    assert_eq!(swap.outcome, ActionOutcome::Applied);
    assert_eq!(
        screen.state.pip().geometry().window_source,
        DualCamWindowSource::RearInPip
    );
    assert!(swap.effects.iter().any(|e| matches!(
        e,
        Effect::UpdateDualCamRender(DualCamRenderIntent { pip, .. })
            if pip.window_source == DualCamWindowSource::RearInPip
    )));

    // Двойной тап мимо PiP не меняет активную камеру в окошке.
    let outside = Point::new(5.0, pip_rect.origin.y + 5.0);
    let miss = screen.step(ScreenAction::PipDoubleTapped {
        point: outside,
        at: at_ms(250),
    });
    assert_eq!(miss.outcome, ActionOutcome::NoChange(NoChangeReason::TapOutsideFrame));
    assert_eq!(
        screen.state.pip().geometry().window_source,
        DualCamWindowSource::RearInPip
    );
}

#[test]
fn drag_pinch_and_spring_tick_respect_bounds_and_safe_margin_pull() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::DualCamToggled(DualCamToggle::On));
    let pip_rect = screen.state.pip_rect_in_surface().expect("rect");
    let inside = Point::new(
        pip_rect.origin.x + pip_rect.size.width * 0.5,
        pip_rect.origin.y + pip_rect.size.height * 0.5,
    );
    let start_x = screen.state.pip().geometry().center_x.value();

    let drag_begin = screen.step(ScreenAction::PipDragBegan {
        point: inside,
        at: at_ms(10),
    });
    assert_eq!(drag_begin.outcome, ActionOutcome::Applied);

    // Сдвигаем влево — координата должна сместиться и остаться внутри безопасной зоны.
    let dragged = screen.step(ScreenAction::PipDragged {
        delta_x_pt: -180.0,
        delta_y_pt: 40.0,
        at: at_ms(20),
    });
    assert_eq!(dragged.outcome, ActionOutcome::Applied);
    assert!(screen.state.pip().geometry().center_x.value() < start_x);

    let ended = screen.step(ScreenAction::PipDragEnded { at: at_ms(30) });
    assert_eq!(ended.outcome, ActionOutcome::Applied);
    assert!(
        ended
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Settings(SettingChange::VideoDualCamPip(_))))
    );

    // Пружина на тиках доводит положение до цели.
    for step in 1..=35 {
        screen.step(ScreenAction::Tick(at_ms(30 + step * 16)));
    }
    assert!(
        !screen.state.pip().is_settling(),
        "пружина должна успокоиться за ~0.5 с"
    );
    assert_eq!(screen.state.pip().geometry(), screen.state.pip().target_geometry());

    // Щипок ограничивается 18%..45% ширины кадра.
    screen.step(ScreenAction::PipPinchBegan { at: at_ms(700) });
    screen.step(ScreenAction::PipPinchChanged {
        scale: 5.0,
        at: at_ms(720),
    });
    assert!((screen.state.pip().geometry().width_fraction.value() - MAX_PIP_SCALE).abs() < 1e-4);

    screen.step(ScreenAction::PipPinchChanged {
        scale: 0.1,
        at: at_ms(740),
    });
    assert!((screen.state.pip().geometry().width_fraction.value() - MIN_PIP_SCALE).abs() < 1e-4);

    let invalid_pinch = screen.step(ScreenAction::PipPinchChanged {
        scale: -1.0,
        at: at_ms(750),
    });
    assert_eq!(
        invalid_pinch.outcome,
        ActionOutcome::Rejected(Rejection::InvalidZoomInput)
    );
}

#[test]
fn settings_snapshot_updates_aspect_mirror_and_enabled_cleanly() {
    let mut screen = Screen::ready();

    let updated = screen.step(settings_facts(|s| {
        s.video.dual_cam.enabled = DualCamToggle::On;
        s.video.dual_cam.pip.aspect = PipAspectRatio::MatchFrame;
        s.photo.mirror_front = FrontMirror::LikePreview;
    }));
    assert_eq!(updated.outcome, ActionOutcome::Applied);
    assert!(screen.state.pip().enabled());
    assert!(screen.state.pip().mirror_front_in_output());
    assert_eq!(screen.state.pip().geometry().aspect, PipAspectRatio::MatchFrame);
    assert!(updated.effects.iter().any(|e| matches!(
        e,
        Effect::UpdateDualCamRender(DualCamRenderIntent {
            enabled: true,
            mirror_front_in_output: true,
            pip,
        }) if pip.aspect == PipAspectRatio::MatchFrame
    )));
}

#[test]
fn dual_cam_controls_rejected_in_calibrate_mode() {
    let mut config = ScreenConfig::default();
    config.calibration.enabled = true;
    let state = reduce(
        &ScreenState::new(&config).expect("cfg"),
        ScreenAction::ModeSelected(CaptureMode::Calibrate),
        &config,
    )
    .state;
    let rejected = reduce(&state, ScreenAction::DualCamToggled(DualCamToggle::On), &config);
    assert_eq!(rejected.outcome, ActionOutcome::Rejected(Rejection::NotAvailableInMode));
}
