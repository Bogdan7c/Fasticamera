//! Тесты действий управления кадром во время записи `video-budget`: команда ложится при начале, значение подаётся
//! после открытия карточки, а действие считается выполненным только тогда, когда ДВИЖОК показал результат (экран и
//! намерения не в счёт). Наблюдения искусственные: телефон не нужен.

use camera_contract::control::{Control, ExposureBias, ExposureTime, Iso};
use camera_contract::three_a::{AeAfLock, MeteringRegion, PointOfInterest, PointRequestId, SensorPoint};
use camera_contract::white::{WhiteConfidence, WhiteOrigin, WhiteSourceId};
use camera_core::command::CommandId;
use camera_core::white::{WhiteFollowState, WhiteRequestOutcome, WhiteTakeReport, WhiteTakeState};
use render_loop::config::LateLatchMode;
use render_loop::path_timing::VideoPathTiming;
use render_loop::viewfinder::{GpuWorkSuppression, VideoPathPhase};
use ui_core::geometry::Point;

use super::super::video_budget_actions::ActionRun;
use super::super::video_budget_obs::MeasureObs;
use super::super::video_render_integrity::RenderRecordingIntegrity;
use super::super::video_ui_smoke_obs::TickObs;
use super::super::video_ui_smoke_test_support::{obs, probe};
use super::*;
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::camera_screen_source::{PanelKind, Presence, ShutterActivity};

const FRAME_CENTER: Point = Point { x: 220.0, y: 400.0 };

/// Наблюдение «идёт запись, панели закрыты, центр кадра известен, движок в начальном состоянии».
fn recording_obs() -> TickObs {
    let mut observation = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        3,
        1,
    );
    observation.screen.state.video_recorder_phase = VideoRecorderPhase::Recording;
    observation.ui.as_mut().expect("ui").frame_center_pt = Some(FRAME_CENTER);
    observation.measure = Some(MeasureObs {
        timing: VideoPathTiming::default(),
        integrity: RenderRecordingIntegrity::default(),
        stabilizer: Default::default(),
        denoiser: Default::default(),
        three_a: Default::default(),
        control: ControlView::default(),
        gpu_work_suppression: GpuWorkSuppression::NONE,
        late_latch: LateLatchMode::Disabled,
    });
    observation
}

/// Меняет срез движка в наблюдении.
fn engine(observation: &mut TickObs) -> &mut ControlView {
    &mut observation.measure.as_mut().expect("measure").control
}

fn poll(run: &mut ActionRun, observation: &TickObs) -> (ActionPoll, Vec<ScreenAction>) {
    let mut cmds = Cmds::default();
    let result = run.poll(observation, &mut cmds);
    (result, cmds.actions)
}

fn point_request(number: u64) -> PointOfInterest {
    PointOfInterest::Point {
        region: MeteringRegion::new(SensorPoint::CENTER, 0.1).expect("область"),
        request: PointRequestId(number),
    }
}

#[test]
fn a_metering_tap_lands_on_the_frame_center_and_is_proven_only_by_a_new_engine_point() {
    let mut run = ActionRun::new(BudgetAction::MeteringTap);
    let mut observation = recording_obs();
    engine(&mut observation).point = point_request(4);

    let (first, actions) = poll(&mut run, &observation);

    assert_eq!(first, ActionPoll::Running);
    assert_eq!(
        actions,
        [ScreenAction::ViewfinderTapped {
            point: FRAME_CENTER,
            at: observation.ts
        }]
    );
    // Точка с тем же номером запроса — старая: тап не доказан, второго тапа нет.
    let (still, again) = poll(&mut run, &observation);
    assert_eq!(still, ActionPoll::Running);
    assert!(again.is_empty());
    // Экран показал индикатор фокуса, но движок точку не принял: этого мало.
    observation.screen.state.focus_indicator = Presence::Shown;
    assert_eq!(poll(&mut run, &observation).0, ActionPoll::Running);
    // Движок принял новую точку.
    engine(&mut observation).point = point_request(5);
    let (done, _) = poll(&mut run, &observation);
    assert!(matches!(done, ActionPoll::Done(text) if text.contains("запрос 5")));
}

#[test]
fn a_tap_without_a_known_frame_fails_instead_of_tapping_at_a_made_up_place() {
    let mut run = ActionRun::new(BudgetAction::MeteringTap);
    let mut observation = recording_obs();
    observation.ui.as_mut().expect("ui").frame_center_pt = None;

    let (result, actions) = poll(&mut run, &observation);

    assert!(matches!(result, ActionPoll::Fail(reason) if reason.contains("центр кадра")));
    assert!(actions.is_empty());
}

#[test]
fn lock_hold_is_a_long_press_and_lock_release_a_tap_elsewhere_each_proven_by_the_engine_lock() {
    let mut hold = ActionRun::new(BudgetAction::LockHold);
    let mut observation = recording_obs();

    let (first, actions) = poll(&mut hold, &observation);
    assert_eq!(first, ActionPoll::Running);
    assert_eq!(
        actions,
        [ScreenAction::ViewfinderLongPressed {
            point: FRAME_CENTER,
            at: observation.ts
        }]
    );
    assert_eq!(
        poll(&mut hold, &observation).0,
        ActionPoll::Running,
        "блокировки в движке ещё нет"
    );
    engine(&mut observation).lock = AeAfLock::Locked;
    assert!(matches!(poll(&mut hold, &observation).0, ActionPoll::Done(_)));

    let mut release = ActionRun::new(BudgetAction::LockRelease);
    let (first, actions) = poll(&mut release, &observation);
    assert_eq!(first, ActionPoll::Running);
    let [ScreenAction::ViewfinderTapped { point, .. }] = actions.as_slice() else {
        panic!("ждали один тап, а команды {actions:?}");
    };
    assert_ne!(*point, FRAME_CENTER, "снимающий тап лежит не в точке блокировки");
    assert_eq!(
        poll(&mut release, &observation).0,
        ActionPoll::Running,
        "движок ещё держит блокировку"
    );
    engine(&mut observation).lock = AeAfLock::Unlocked;
    assert!(matches!(poll(&mut release, &observation).0, ActionPoll::Done(_)));
}

#[test]
fn ev_shift_and_reset_tap_first_wait_for_the_focus_frame_then_pan_the_sun_and_are_proven_by_the_engine_bias() {
    let mut shift = ActionRun::new(BudgetAction::EvShift);
    let mut observation = recording_obs();

    // В записи EV двигают жестом «солнца» у рамки фокуса: сначала тап, значение — только когда рамка видна.
    let (_, actions) = poll(&mut shift, &observation);
    assert_eq!(
        actions,
        [ScreenAction::ViewfinderTapped {
            point: FRAME_CENTER,
            at: observation.ts
        }]
    );
    assert_eq!(shift.stage_name(), "EvShift/WaitIndicator");
    let (_, actions) = poll(&mut shift, &observation);
    assert!(actions.is_empty(), "рамки ещё нет: сдвиг не подаётся");
    observation.screen.state.focus_indicator = Presence::Shown;
    let (_, actions) = poll(&mut shift, &observation);
    assert_eq!(
        actions,
        [ScreenAction::ExposureDragged {
            requested: ExposureBias::from_ev(EV_SHIFT_TARGET).expect("EV"),
            at: observation.ts
        }]
    );
    // Движок на нуле: сдвиг не дошёл.
    assert_eq!(poll(&mut shift, &observation).0, ActionPoll::Running);
    engine(&mut observation).controls.exposure_bias = ExposureBias::from_ev(0.67).expect("EV");
    assert_eq!(
        poll(&mut shift, &observation).0,
        ActionPoll::Running,
        "0,67 EV — это не 1 EV"
    );
    engine(&mut observation).controls.exposure_bias = ExposureBias::from_ev(1.0).expect("EV");
    assert!(matches!(poll(&mut shift, &observation).0, ActionPoll::Done(_)));

    // Сброс — тем же жестом «солнца» в 0 (кнопки «↻» в записи нет).
    let mut reset = ActionRun::new(BudgetAction::EvReset);
    observation.screen.state.focus_indicator = Presence::Hidden;
    let (_, actions) = poll(&mut reset, &observation);
    assert!(matches!(actions.as_slice(), [ScreenAction::ViewfinderTapped { .. }]));
    observation.screen.state.focus_indicator = Presence::Shown;
    let (_, actions) = poll(&mut reset, &observation);
    assert_eq!(
        actions,
        [ScreenAction::ExposureDragged {
            requested: ExposureBias::NONE,
            at: observation.ts
        }]
    );
    assert_eq!(
        poll(&mut reset, &observation).0,
        ActionPoll::Running,
        "движок ещё на +1 EV"
    );
    engine(&mut observation).controls.exposure_bias = ExposureBias::NONE;
    assert!(matches!(poll(&mut reset, &observation).0, ActionPoll::Done(_)));
}

#[test]
fn an_action_whose_result_is_already_in_the_engine_fails_because_it_would_prove_nothing() {
    // Блокировку уже снял зум: `lock_release` не должна «подтвердиться» сама.
    let mut release = ActionRun::new(BudgetAction::LockRelease);
    let observation = recording_obs();
    let (result, actions) = poll(&mut release, &observation);
    assert!(
        matches!(&result, ActionPoll::Fail(reason) if reason.contains("уже есть")),
        "{result:?}"
    );
    assert!(actions.is_empty());

    // Ручные оси уже в авто: `auto_exposure` ничего не докажет.
    let mut auto = ActionRun::new(BudgetAction::AutoExposure);
    let (result, actions) = poll(&mut auto, &observation);
    assert!(matches!(result, ActionPoll::Fail(_)));
    assert!(actions.is_empty());
}

#[test]
fn manual_exposure_opens_the_card_first_sets_both_axes_waits_for_the_engine_and_closes_the_card() {
    let mut run = ActionRun::new(BudgetAction::ManualExposure);
    let mut observation = recording_obs();

    let (_, actions) = poll(&mut run, &observation);
    assert_eq!(
        actions,
        [ScreenAction::ManualExposureButtonTapped],
        "сначала открывается карточка"
    );
    assert_eq!(run.stage_name(), "ManualExposure/WaitCard");
    // Карточка ещё не открылась: значения не подаются.
    let (_, actions) = poll(&mut run, &observation);
    assert!(actions.is_empty());

    observation.screen.state.panel = PanelKind::Submenu;
    let (_, actions) = poll(&mut run, &observation);
    assert_eq!(
        actions,
        [
            ScreenAction::ManualShutterDragged(ExposureTime::new(Duration::from_secs(1) / 120).expect("выдержка")),
            ScreenAction::ManualIsoDragged(Iso::new(MANUAL_ISO).expect("ISO")),
        ]
    );
    // Только одна ось ручная: подтверждения нет.
    engine(&mut observation).controls.iso = Control::Manual(Iso::new(MANUAL_ISO).expect("ISO"));
    let (result, actions) = poll(&mut run, &observation);
    assert_eq!(result, ActionPoll::Running);
    assert!(actions.is_empty());
    // Обе оси ручные в движке: карточка закрывается, но действие ещё не Done.
    engine(&mut observation).controls.shutter =
        Control::Manual(ExposureTime::new(Duration::from_millis(8)).expect("выдержка"));
    let (result, actions) = poll(&mut run, &observation);
    assert_eq!(
        result,
        ActionPoll::Running,
        "пока карточка открыта, действие не закончено"
    );
    assert_eq!(actions, [ScreenAction::SubmenuBackRequested]);
    assert_eq!(run.stage_name(), "ManualExposure/WaitClosed");
    observation.screen.state.panel = PanelKind::Closed;
    let (result, _) = poll(&mut run, &observation);
    assert!(matches!(result, ActionPoll::Done(text) if text.contains("ручные выдержку и ISO")));
}

#[test]
fn auto_exposure_is_a_long_press_without_a_card_and_needs_both_axes_back_in_auto_in_the_engine() {
    let mut run = ActionRun::new(BudgetAction::AutoExposure);
    let mut observation = recording_obs();
    engine(&mut observation).controls.iso = Control::Manual(Iso::new(MANUAL_ISO).expect("ISO"));
    engine(&mut observation).controls.shutter =
        Control::Manual(ExposureTime::new(Duration::from_millis(8)).expect("выдержка"));

    let (_, actions) = poll(&mut run, &observation);
    assert_eq!(actions, [ScreenAction::ManualExposureButtonLongPressed]);
    engine(&mut observation).controls.shutter = Control::Auto;
    assert_eq!(poll(&mut run, &observation).0, ActionPoll::Running, "ISO ещё ручной");
    engine(&mut observation).controls.iso = Control::Auto;
    assert!(matches!(poll(&mut run, &observation).0, ActionPoll::Done(_)));
}

fn finished_take(command: u64, outcome: WhiteRequestOutcome) -> WhiteTakeReport {
    WhiteTakeReport {
        command: CommandId(command),
        state: WhiteTakeState::Finished(outcome),
    }
}

fn applied() -> WhiteRequestOutcome {
    WhiteRequestOutcome::Applied {
        confidence: WhiteConfidence::from_fraction(0.9),
    }
}

#[test]
fn white_phone_is_proven_only_by_a_new_applied_take_not_by_a_white_that_was_already_the_phones() {
    let mut run = ActionRun::new(BudgetAction::WhitePhone);
    let mut observation = recording_obs();
    // Белое уже от телефона, и прежний отчёт закрыт: этого мало.
    engine(&mut observation).white_origin = WhiteOrigin::Source(WhiteSourceId::PHONE);
    engine(&mut observation).last_white_take = Some(finished_take(1, applied()));

    let (_, actions) = poll(&mut run, &observation);
    assert_eq!(actions, [ScreenAction::WhiteButtonLongPressed]);
    assert_eq!(poll(&mut run, &observation).0, ActionPoll::Running, "нового отчёта нет");
    engine(&mut observation).last_white_take = Some(WhiteTakeReport {
        command: CommandId(2),
        state: WhiteTakeState::Waiting,
    });
    assert_eq!(
        poll(&mut run, &observation).0,
        ActionPoll::Running,
        "заявка выдана, ответа ещё нет"
    );
    engine(&mut observation).last_white_take = Some(finished_take(2, applied()));
    assert!(matches!(poll(&mut run, &observation).0, ActionPoll::Done(_)));
}

#[test]
fn white_phone_refused_by_the_source_fails_with_the_reason_instead_of_waiting_for_a_timeout() {
    let mut run = ActionRun::new(BudgetAction::WhitePhone);
    let mut observation = recording_obs();
    poll(&mut run, &observation);

    engine(&mut observation).last_white_take = Some(finished_take(1, WhiteRequestOutcome::Busy));

    let (result, _) = poll(&mut run, &observation);
    assert!(
        matches!(&result, ActionPoll::Fail(reason) if reason.contains("Busy")),
        "{result:?}"
    );
}

#[test]
fn white_auto_and_white_manual_open_the_white_card_and_are_proven_by_the_engine_follow_and_origin() {
    let mut auto = ActionRun::new(BudgetAction::WhiteAuto);
    let mut observation = recording_obs();

    let (_, actions) = poll(&mut auto, &observation);
    assert_eq!(actions, [ScreenAction::WhiteButtonTapped]);
    observation.screen.state.panel = PanelKind::Submenu;
    let (_, actions) = poll(&mut auto, &observation);
    assert_eq!(actions, [ScreenAction::WhiteAutoTapped]);
    assert_eq!(
        poll(&mut auto, &observation).0,
        ActionPoll::Running,
        "слежения в движке нет"
    );
    engine(&mut observation).white_follow = WhiteFollowState::Following {
        source: WhiteSourceId::PHONE,
    };
    let (_, actions) = poll(&mut auto, &observation);
    assert_eq!(actions, [ScreenAction::SubmenuBackRequested]);
    observation.screen.state.panel = PanelKind::Closed;
    assert!(matches!(poll(&mut auto, &observation).0, ActionPoll::Done(_)));

    let mut manual = ActionRun::new(BudgetAction::WhiteManual);
    let (_, actions) = poll(&mut manual, &observation);
    assert_eq!(actions, [ScreenAction::WhiteButtonTapped]);
    observation.screen.state.panel = PanelKind::Submenu;
    let (_, actions) = poll(&mut manual, &observation);
    assert_eq!(actions, [ScreenAction::WhiteLightSelected(MANUAL_WHITE_LIGHT)]);
    engine(&mut observation).white_origin = WhiteOrigin::Manual;
    let (_, actions) = poll(&mut manual, &observation);
    assert_eq!(actions, [ScreenAction::SubmenuBackRequested]);
    observation.screen.state.panel = PanelKind::Closed;
    assert!(matches!(poll(&mut manual, &observation).0, ActionPoll::Done(_)));
}

#[test]
fn an_action_started_with_an_open_panel_fails_because_a_tap_would_only_close_it() {
    let mut run = ActionRun::new(BudgetAction::MeteringTap);
    let mut observation = recording_obs();
    observation.screen.state.panel = PanelKind::Submenu;

    let (result, actions) = poll(&mut run, &observation);

    assert!(matches!(result, ActionPoll::Fail(reason) if reason.contains("панели")));
    assert!(actions.is_empty());
}

#[test]
fn without_the_engine_slice_a_control_action_fails_instead_of_confirming_nothing() {
    let mut run = ActionRun::new(BudgetAction::EvShift);
    let mut observation = recording_obs();
    observation.measure = None;

    let (result, actions) = poll(&mut run, &observation);

    assert!(matches!(result, ActionPoll::Fail(reason) if reason.contains("движка")));
    assert!(actions.is_empty());
}

#[test]
fn a_recording_that_broke_off_during_a_control_action_fails_the_action() {
    let mut run = ActionRun::new(BudgetAction::EvShift);
    let mut observation = recording_obs();
    observation.screen.state.video_recorder_phase = VideoRecorderPhase::Failed;

    let (result, _) = poll(&mut run, &observation);

    assert!(matches!(result, ActionPoll::Fail(reason) if reason.contains("запись оборвалась")));
}
