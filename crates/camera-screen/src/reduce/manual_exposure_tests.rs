//! Тесты редьюсера ручной выдержки и ISO (сессия 08e):
//! открытие/закрытие карточки в `PHOTO` и `CALIBRATE`, взаимное исключение панелей,
//! намерения `AdjustExposure`, подавление EV/«солнца» в полном `M` при сохранённом AF,
//! отказ при `Unavailable`.

use std::num::NonZeroU64;

use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso, ManualExposureAdjustment};

use crate::action::ScreenAction;
use crate::calibration::SectionCard;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::facts::CameraFacts;
use crate::focus::FocusIndicator;
use crate::manual_exposure_facts::{ManualExposureFacts, ManualExposureRanges, ManualExposureSupport};
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::state::PanelState;
use crate::test_support::{Screen, at_ms, live_facts};
use crate::tools::ToolId;

fn tap_centre() -> ui_core::geometry::Point {
    ui_core::geometry::Point::new(220.0, 400.0)
}

fn shutter(ns: u64) -> ExposureTime {
    ExposureTime::from_nonzero_nanos(NonZeroU64::new(ns).expect("ненулевая выдержка"))
}

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ненулевой ISO")
}

fn ranges() -> ManualExposureRanges {
    ManualExposureRanges {
        min_shutter: shutter(100_000),
        max_shutter: shutter(1_000_000_000),
        min_iso: iso(100),
        max_iso: iso(6400),
    }
}

fn manual_facts(shutter_ctrl: Control<ExposureTime>, iso_ctrl: Control<Iso>) -> CameraFacts {
    CameraFacts {
        manual_exposure: ManualExposureFacts {
            shutter_control: shutter_ctrl,
            iso_control: iso_ctrl,
            live_shutter: Some(shutter(16_666_667)),
            live_iso: Some(iso(400)),
            support: ManualExposureSupport::Supported(ranges()),
        },
        ..live_facts()
    }
}

fn camera_intents(effects: &[Effect]) -> Vec<ScreenCameraIntent> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Camera(intent) => Some(*intent),
            _ => None,
        })
        .collect()
}

#[test]
fn photo_button_toggles_manual_exposure_card_and_is_blocked_while_controls_menu_is_open() {
    let mut screen = Screen::ready();
    let t1 = screen.step(ScreenAction::ManualExposureButtonTapped);
    assert_eq!(t1.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.panel(), PanelState::Submenu(ToolId::ManualExposure));

    let t2 = screen.step(ScreenAction::ManualExposureButtonTapped);
    assert_eq!(t2.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.panel(), PanelState::Closed);

    assert_eq!(
        screen.step(ScreenAction::ControlsMenuOpenRequested).outcome,
        ActionOutcome::Applied
    );
    let blocked = screen.step(ScreenAction::ManualExposureButtonTapped);
    assert_eq!(blocked.outcome, ActionOutcome::Rejected(Rejection::PanelBlocksAction));
}

#[test]
fn calibrate_button_toggles_section_card_and_excludes_presets_and_white() {
    let mut screen = Screen::ready();
    assert_eq!(
        screen.step(ScreenAction::ModeSelected(CaptureMode::Calibrate)).outcome,
        ActionOutcome::Applied
    );
    assert_eq!(
        screen.step(ScreenAction::ControlsMenuOpenRequested).outcome,
        ActionOutcome::Applied
    );
    assert_eq!(screen.state.calibration().card(), SectionCard::Presets);

    assert_eq!(
        screen.step(ScreenAction::ManualExposureButtonTapped).outcome,
        ActionOutcome::Rejected(Rejection::PanelBlocksAction)
    );
    assert_eq!(
        screen.step(ScreenAction::ControlsMenuCloseRequested).outcome,
        ActionOutcome::Applied
    );
    assert_eq!(screen.state.calibration().card(), SectionCard::Closed);

    assert_eq!(
        screen.step(ScreenAction::ManualExposureButtonTapped).outcome,
        ActionOutcome::Applied
    );
    assert_eq!(screen.state.calibration().card(), SectionCard::ManualExposure);

    assert_eq!(
        screen.step(ScreenAction::WhiteButtonTapped).outcome,
        ActionOutcome::Rejected(Rejection::PanelBlocksAction)
    );
    assert_eq!(screen.state.calibration().card(), SectionCard::ManualExposure);

    assert_eq!(
        screen.step(ScreenAction::ManualExposureButtonTapped).outcome,
        ActionOutcome::Applied
    );
    assert_eq!(screen.state.calibration().card(), SectionCard::Closed);
}

#[test]
fn dragging_shutter_and_iso_clamps_to_camera_range_and_auto_pills_reset_axes_independently() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::CameraFactsChanged(manual_facts(
        Control::Auto,
        Control::Auto,
    )));
    screen.step(ScreenAction::ManualExposureButtonTapped);

    // Сверх максимума зажимается к 1 s.
    let s = screen.step(ScreenAction::ManualShutterDragged(shutter(4_000_000_000)));
    assert_eq!(s.outcome, ActionOutcome::Applied);
    assert_eq!(
        camera_intents(&s.effects),
        vec![ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter {
            value: Control::Manual(shutter(1_000_000_000)),
        })]
    );

    // Ниже минимума ISO зажимается к 100.
    let i = screen.step(ScreenAction::ManualIsoDragged(iso(25)));
    assert_eq!(i.outcome, ActionOutcome::Applied);
    assert_eq!(
        camera_intents(&i.effects),
        vec![ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Iso {
            value: Control::Manual(iso(100)),
        })]
    );

    let sa = screen.step(ScreenAction::ManualShutterAutoTapped);
    assert_eq!(
        camera_intents(&sa.effects),
        vec![ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Shutter {
            value: Control::Auto,
        })]
    );

    let ia = screen.step(ScreenAction::ManualIsoAutoTapped);
    assert_eq!(
        camera_intents(&ia.effects),
        vec![ScreenCameraIntent::AdjustExposure(ManualExposureAdjustment::Iso {
            value: Control::Auto,
        })]
    );

    // Долгое нажатие на каплю сбрасывает обе оси в AUTO даже при закрытой карточке.
    screen.step(ScreenAction::ManualExposureButtonTapped);
    assert_eq!(screen.state.panel(), PanelState::Closed);
    let lp = screen.step(ScreenAction::ManualExposureButtonLongPressed);
    assert_eq!(lp.outcome, ActionOutcome::Applied);
    assert!(
        camera_intents(&lp.effects).contains(&ScreenCameraIntent::AdjustExposure(
            ManualExposureAdjustment::ResetToAuto
        ))
    );
}

#[test]
fn drag_without_open_card_or_without_manual_support_is_rejected() {
    let mut screen = Screen::ready();
    let closed = screen.step(ScreenAction::ManualShutterDragged(shutter(10_000_000)));
    assert_eq!(closed.outcome, ActionOutcome::Rejected(Rejection::OptionNotInSubmenu));

    // Карточка открыта, но support == Unavailable (CameraFacts::STARTING).
    screen.step(ScreenAction::ManualExposureButtonTapped);
    let no_support = screen.step(ScreenAction::ManualShutterDragged(shutter(10_000_000)));
    assert_eq!(
        no_support.outcome,
        ActionOutcome::Rejected(Rejection::ExposureUnsupported)
    );
    let no_support_iso = screen.step(ScreenAction::ManualIsoDragged(iso(400)));
    assert_eq!(
        no_support_iso.outcome,
        ActionOutcome::Rejected(Rejection::ExposureUnsupported)
    );
}

#[test]
fn full_manual_mode_blocks_ev_drag_and_sun_hold_while_keeping_af_tap_and_long_press_intact() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::CameraFactsChanged(manual_facts(
        Control::Manual(shutter(10_000_000)),
        Control::Manual(iso(800)),
    )));
    assert!(screen.state.camera_facts().manual_exposure.is_fully_manual());

    let bias = ExposureBias::from_ev(1.0).expect("1 EV");
    let drag_ev = screen.step(ScreenAction::ExposureDragged {
        requested: bias,
        at: at_ms(10),
    });
    assert_eq!(drag_ev.outcome, ActionOutcome::Rejected(Rejection::ExposureUnsupported));
    assert!(camera_intents(&drag_ev.effects).is_empty());

    let sun_hold = screen.step(ScreenAction::FocusSunHeld { at: at_ms(20) });
    assert_eq!(
        sun_hold.outcome,
        ActionOutcome::Rejected(Rejection::ExposureUnsupported)
    );

    // Тап и долгое нажатие по кадру по-прежнему управляют AF и AE/AF Lock.
    let af_tap = screen.step(ScreenAction::ViewfinderTapped {
        point: tap_centre(),
        at: at_ms(30),
    });
    assert_eq!(af_tap.outcome, ActionOutcome::Applied);
    assert!(matches!(screen.state.focus().indicator(), FocusIndicator::Shown { .. }));
    assert!(matches!(
        camera_intents(&af_tap.effects).as_slice(),
        [ScreenCameraIntent::FocusAndExposeAt(_)]
    ));

    let af_lock = screen.step(ScreenAction::ViewfinderLongPressed {
        point: tap_centre(),
        at: at_ms(40),
    });
    assert_eq!(af_lock.outcome, ActionOutcome::Applied);
    assert!(matches!(
        camera_intents(&af_lock.effects).as_slice(),
        [ScreenCameraIntent::LockFocusAndExposureAt(_)]
    ));
}
