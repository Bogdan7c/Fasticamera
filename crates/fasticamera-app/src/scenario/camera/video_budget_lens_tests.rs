//! Тесты смены объектива посреди записи: команды ложатся в нужный момент, а результат подтверждает движок.

use std::sync::Arc;

use camera_contract::ids::CameraId;
use camera_contract::zoom::{ZoomCatalog, ZoomRatio, ZoomStop, ZoomStopKind};
use camera_core::backend_standby::StandbySlotId;
use camera_core::standby_status::StandbySlotStatus;
use render_loop::viewfinder::VideoPathPhase;

use super::super::video_ui_smoke_test_support::{catalog_with_two_x, obs, probe};
use super::*;
use crate::camera_screen_source::ShutterActivity;

/// Лента `.6 · 1 · 2`, как на телефоне.
fn catalog_with_ultra_wide() -> Arc<ZoomCatalog> {
    let mut catalog = (*catalog_with_two_x()).clone();
    catalog.back.as_mut().expect("задние").stops.insert(
        0,
        ZoomStop {
            ratio: ZoomRatio::new(0.59).expect("коэффициент"),
            kind: ZoomStopKind::Lens(LensRole::UltraWide),
        },
    );
    Arc::new(catalog)
}

/// Запись идёт, движок стоит на роли `role`.
fn obs_on(role: LensRole) -> TickObs {
    let mut observation = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        3,
        1,
    );
    observation.engine.catalog = catalog_with_ultra_wide();
    observation.engine.standby.steady_role = Some(role);
    observation
}

fn with_warm_neighbour(mut observation: TickObs) -> TickObs {
    observation.engine.standby.slots = vec![StandbySlotStatus {
        slot: StandbySlotId::new(0),
        camera: Some(CameraId::new("3").expect("идентификатор")),
        state: StandbySlotState::Ready,
    }];
    observation
}

/// Один опрос: что ответило действие и какие команды положило.
fn poll(run: &mut LensRun, observation: &TickObs) -> (ActionPoll, Vec<ScreenAction>) {
    let mut cmds = Cmds::default();
    let polled = run.poll(observation, &mut cmds);
    (polled, cmds.actions)
}

#[test]
fn a_tap_goes_to_the_ultra_wide_holds_and_returns_and_the_engine_proves_both() {
    let mut run = LensRun::for_action(BudgetAction::LensTap, NeighbourCamera::Warm).expect("меняет объектив");
    let wide = obs_on(LensRole::Wide);
    let (polled, actions) = poll(&mut run, &wide);
    assert_eq!(polled, ActionPoll::Running);
    assert_eq!(
        actions,
        [ScreenAction::ZoomStopTapped { stop: 0, at: wide.ts }],
        "кнопка .6"
    );

    // Экран уже показывает .6, а движок ещё на основной: смена не доказана.
    assert_eq!(poll(&mut run, &wide), (ActionPoll::Running, vec![]));
    assert_eq!(run.phase_name(), "WaitUltraWide");

    let mut ultra_wide = obs_on(LensRole::UltraWide);
    assert_eq!(poll(&mut run, &ultra_wide), (ActionPoll::Running, vec![]));
    ultra_wide.now += FRONT_HOLD / 2;
    assert_eq!(poll(&mut run, &ultra_wide).1, [], "на сверхширике держим паузу");
    ultra_wide.now += FRONT_HOLD;
    assert_eq!(
        poll(&mut run, &ultra_wide).1,
        [ScreenAction::ZoomStopTapped {
            stop: 1,
            at: ultra_wide.ts
        }],
        "кнопка 1"
    );
    assert!(matches!(poll(&mut run, &wide).0, ActionPoll::Done(_)));
}

#[test]
fn a_pinch_waits_for_the_warm_neighbour_and_requires_two_swaps_with_it() {
    let finished_with = |promotions: u64| {
        let mut run = LensRun::for_action(BudgetAction::LensPinch, NeighbourCamera::Warm).expect("меняет объектив");
        let wide = obs_on(LensRole::Wide);
        assert_eq!(poll(&mut run, &wide).1, [ScreenAction::ZoomPinchBegan { at: wide.ts }]);
        assert_eq!(poll(&mut run, &wide).1, [], "соседняя камера ещё холодная: щипок стоит");
        assert_eq!(run.phase_name(), "WaitWarm");

        let warm = with_warm_neighbour(obs_on(LensRole::Wide));
        assert_eq!(poll(&mut run, &warm).1, [pinch(PINCH_TO_ULTRA_WIDE, &warm)]);
        let mut ultra_wide = obs_on(LensRole::UltraWide);
        assert_eq!(poll(&mut run, &ultra_wide).1, []);
        ultra_wide.now += FRONT_HOLD;
        assert_eq!(poll(&mut run, &ultra_wide).1, [pinch(PINCH_BACK, &ultra_wide)]);

        let mut back = obs_on(LensRole::Wide);
        back.engine.standby.standby_counters.promotions = promotions;
        let (verdict, actions) = poll(&mut run, &back);
        assert_eq!(
            actions,
            [ScreenAction::ZoomPinchEnded { at: back.ts }],
            "пальцы подняты при любом исходе: иначе соседняя камера осталась бы тёплой"
        );
        verdict
    };

    assert!(matches!(finished_with(2), ActionPoll::Done(_)));
    match finished_with(1) {
        ActionPoll::Fail(reason) => assert!(reason.contains("не та дорога"), "{reason}"),
        other => panic!("один обмен — не обе смены: {other:?}"),
    }
}

#[test]
fn a_lens_change_refuses_to_start_from_another_lens_or_without_the_stop() {
    let mut run = LensRun::for_action(BudgetAction::LensTap, NeighbourCamera::Warm).expect("меняет объектив");
    assert!(matches!(
        poll(&mut run, &obs_on(LensRole::UltraWide)),
        (ActionPoll::Fail(_), actions) if actions.is_empty()
    ));

    let mut no_stop = obs_on(LensRole::Wide);
    no_stop.engine.catalog = catalog_with_two_x();
    let mut run = LensRun::for_action(BudgetAction::LensTap, NeighbourCamera::Warm).expect("меняет объектив");
    match poll(&mut run, &no_stop) {
        (ActionPoll::Fail(reason), _) => assert!(reason.contains("нет кнопки 0.6"), "{reason}"),
        other => panic!("кнопки .6 нет, а действие пошло: {other:?}"),
    }
}

#[test]
fn only_the_lens_actions_get_this_runner() {
    for action in [BudgetAction::Zoom, BudgetAction::FlipFront, BudgetAction::MeteringTap] {
        assert!(
            LensRun::for_action(action, NeighbourCamera::Warm).is_none(),
            "{action:?}"
        );
    }
}

#[test]
fn a_pinch_with_a_forbidden_warm_neighbour_does_not_wait_for_it_and_fails_if_it_was_warm_after_all() {
    let finished_with = |promotions: u64| {
        let mut run = LensRun::for_action(BudgetAction::LensPinch, NeighbourCamera::Cold).expect("меняет объектив");
        let wide = obs_on(LensRole::Wide);
        poll(&mut run, &wide);
        assert_eq!(
            poll(&mut run, &wide).1,
            [pinch(PINCH_TO_ULTRA_WIDE, &wide)],
            "ждать прогрева нечего: соседняя камера останется холодной"
        );
        let mut ultra_wide = obs_on(LensRole::UltraWide);
        poll(&mut run, &ultra_wide);
        ultra_wide.now += FRONT_HOLD;
        poll(&mut run, &ultra_wide);
        let mut back = obs_on(LensRole::Wide);
        back.engine.standby.standby_counters.promotions = promotions;
        poll(&mut run, &back).0
    };

    assert!(matches!(finished_with(0), ActionPoll::Done(_)));
    assert!(
        matches!(finished_with(1), ActionPoll::Fail(_)),
        "обмен значит, что запрет не сработал"
    );
}

/// Возврат щипка обязан пройти порог движка для холодной камеры, иначе действие ждало бы основную вечно.
#[test]
fn the_pinch_returns_beyond_the_threshold_of_a_cold_main_camera() {
    let hysteresis = f64::from(camera_core::zoom::ZoomConfig::default().switch_up_hysteresis);
    assert!(
        PINCH_BACK > f64::from(MAIN_STOP) * (1.0 + hysteresis),
        "{PINCH_BACK} против {hysteresis}"
    );
}
