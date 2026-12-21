//! Тесты действий записи `video-budget`: расписание по долям длительности и каждое действие на искусственных
//! наблюдениях (команда ложится, результат подтверждается только наблюдением, оборванная запись — провал).

use std::sync::Arc;
use std::time::Duration;

use camera_contract::ids::LensFacing;
use render_loop::viewfinder::VideoPathPhase;

use super::super::video_ui_smoke_obs::TickObs;
use super::super::video_ui_smoke_steps_record::FRONT_HOLD;
use super::super::video_ui_smoke_test_support::{catalog_with_two_x, obs, probe};
use super::*;
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::camera_screen_source::ShutterActivity;

fn recording_obs() -> TickObs {
    obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        3,
        1,
    )
}

#[test]
fn the_schedule_spreads_actions_evenly_inside_the_recording_in_plan_order() {
    let actions = [BudgetAction::PauseResume, BudgetAction::Still, BudgetAction::Zoom];

    let schedule = schedule_of(&actions, Duration::from_secs(60));

    assert_eq!(
        schedule,
        [
            ScheduledAction {
                action: BudgetAction::PauseResume,
                due: Duration::from_secs(15)
            },
            ScheduledAction {
                action: BudgetAction::Still,
                due: Duration::from_secs(30)
            },
            ScheduledAction {
                action: BudgetAction::Zoom,
                due: Duration::from_secs(45)
            },
        ]
    );
    let single = schedule_of(&[BudgetAction::FlipFront], Duration::from_secs(10));
    assert_eq!(
        single[0].due,
        Duration::from_secs(5),
        "одно действие — ровно посередине"
    );
    assert!(schedule_of(&[], Duration::from_secs(60)).is_empty());
}

#[test]
fn pause_taps_waits_for_the_shutter_and_the_render_holds_then_resumes_and_proves_it() {
    let mut run = ActionRun::new(BudgetAction::PauseResume);
    let mut observation = recording_obs();

    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running);
    assert_eq!(
        cmds.actions,
        [ScreenAction::VideoPauseResumeTapped { at: observation.ts }]
    );

    // Команда ушла, но затвор и рендер ещё не на паузе: ждём, второго нажатия нет.
    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running);
    assert!(cmds.actions.is_empty());

    // Затвор на паузе, а рендер ещё нет: пауза не доказана.
    observation.screen.state.shutter_activity = ShutterActivity::Paused;
    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running);
    assert_eq!(run.stage_name(), "PauseResume/WaitPaused");

    // Пауза доказана обоими; держим PAUSE_HOLD, продолжение не нажимается раньше срока.
    observation.probe.as_mut().expect("probe").paused = true;
    let mut cmds = Cmds::default();
    run.poll(&observation, &mut cmds);
    assert!(cmds.actions.is_empty());
    observation.now += PAUSE_HOLD / 2;
    let mut cmds = Cmds::default();
    run.poll(&observation, &mut cmds);
    assert!(cmds.actions.is_empty(), "половина срока паузы: продолжать рано");
    observation.now += PAUSE_HOLD;
    let mut cmds = Cmds::default();
    run.poll(&observation, &mut cmds);
    assert_eq!(
        cmds.actions,
        [ScreenAction::VideoPauseResumeTapped { at: observation.ts }]
    );

    // Продолжение подтверждается только возвратом затвора и рендера.
    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running);
    observation.screen.state.shutter_activity = ShutterActivity::Recording;
    observation.probe.as_mut().expect("probe").paused = false;
    assert!(matches!(run.poll(&observation, &mut cmds), ActionPoll::Done(_)));
}

#[test]
fn still_is_done_only_when_a_new_file_appears_in_the_journal() {
    let mut run = ActionRun::new(BudgetAction::Still);
    let mut observation = recording_obs();
    observation.still_uris = vec!["content://media/external/images/media/1".to_owned()];

    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running);
    assert_eq!(
        cmds.actions,
        [ScreenAction::VideoStillShutterTapped { at: observation.ts }]
    );

    let mut cmds = Cmds::default();
    assert_eq!(
        run.poll(&observation, &mut cmds),
        ActionPoll::Running,
        "старое фото не засчитывается за новое"
    );
    assert!(cmds.actions.is_empty(), "команда фото не повторяется");

    observation
        .still_uris
        .push("content://media/external/images/media/2".to_owned());
    match run.poll(&observation, &mut cmds) {
        ActionPoll::Done(detail) => assert!(detail.contains("media/2"), "{detail}"),
        other => panic!("ожидалось Done, а не {other:?}"),
    }
}

#[test]
fn zoom_taps_the_two_x_stop_and_finishes_only_when_the_ratio_arrives_and_stops_gliding() {
    let mut run = ActionRun::new(BudgetAction::Zoom);
    let mut observation = recording_obs();
    observation.engine.catalog = catalog_with_two_x();

    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running);
    assert_eq!(
        cmds.actions,
        [ScreenAction::ZoomStopTapped {
            stop: 1,
            at: observation.ts
        }],
        "кнопка 2× — вторая на ленте"
    );

    observation.screen.state.zoom.ratio_milli = 1_500;
    observation.screen.state.zoom.gliding = true;
    let mut cmds = Cmds::default();
    assert_eq!(run.poll(&observation, &mut cmds), ActionPoll::Running, "ещё плывёт");

    observation.screen.state.zoom.ratio_milli = 2_000;
    observation.screen.state.zoom.gliding = false;
    assert!(matches!(run.poll(&observation, &mut cmds), ActionPoll::Done(_)));
}

#[test]
fn zoom_fails_loudly_when_the_catalog_has_no_two_x_stop() {
    let mut run = ActionRun::new(BudgetAction::Zoom);
    let mut observation = recording_obs();
    let mut cmds = Cmds::default();

    match run.poll(&observation, &mut cmds) {
        ActionPoll::Fail(reason) => assert!(reason.contains("нет задних камер"), "{reason}"),
        other => panic!("ожидался провал, а не {other:?}"),
    }
    assert!(cmds.actions.is_empty());

    let mut catalog = (*catalog_with_two_x()).clone();
    catalog.back.as_mut().expect("back").stops.pop();
    observation.engine.catalog = Arc::new(catalog);
    let mut run = ActionRun::new(BudgetAction::Zoom);
    match run.poll(&observation, &mut cmds) {
        ActionPoll::Fail(reason) => assert!(reason.contains("нет кнопки 2"), "{reason}"),
        other => panic!("ожидался провал, а не {other:?}"),
    }
}

#[test]
fn flip_goes_to_the_front_holds_then_returns_and_each_side_is_proved_by_screen_and_engine() {
    let mut run = ActionRun::new(BudgetAction::FlipFront);
    let mut observation = recording_obs();

    let mut cmds = Cmds::default();
    run.poll(&observation, &mut cmds);
    assert_eq!(cmds.actions, [ScreenAction::FlipCameraRequested { at: observation.ts }]);

    // Экран уже на фронталке, движок ещё нет: переворот не доказан.
    observation.screen.state.zoom.facing = LensFacing::Front;
    let mut cmds = Cmds::default();
    run.poll(&observation, &mut cmds);
    assert!(cmds.actions.is_empty());
    assert_eq!(run.stage_name(), "FlipFront/WaitFront");

    observation.engine_facing = Some(LensFacing::Front);
    run.poll(&observation, &mut cmds);
    assert_eq!(run.stage_name(), "FlipFront/FrontHeld");
    observation.now += FRONT_HOLD / 2;
    run.poll(&observation, &mut cmds);
    assert!(cmds.actions.is_empty(), "на фронталке держим FRONT_HOLD");
    observation.now += FRONT_HOLD;
    run.poll(&observation, &mut cmds);
    assert_eq!(cmds.actions, [ScreenAction::FlipCameraRequested { at: observation.ts }]);

    observation.screen.state.zoom.facing = LensFacing::Back;
    assert_eq!(
        run.poll(&observation, &mut cmds),
        ActionPoll::Running,
        "движок ещё на фронталке"
    );
    observation.engine_facing = Some(LensFacing::Back);
    assert!(matches!(run.poll(&observation, &mut cmds), ActionPoll::Done(_)));
}

#[test]
fn a_recording_that_dies_during_any_action_fails_the_action_with_the_stage_in_the_reason() {
    for action in [
        BudgetAction::PauseResume,
        BudgetAction::Still,
        BudgetAction::Zoom,
        BudgetAction::FlipFront,
    ] {
        let mut run = ActionRun::new(action);
        let mut dead = recording_obs();
        dead.screen.state.video_recorder_recording = false;
        dead.screen.state.video_recorder_phase = VideoRecorderPhase::Idle;
        let mut cmds = Cmds::default();

        match run.poll(&dead, &mut cmds) {
            ActionPoll::Fail(reason) => assert!(reason.contains("запись оборвалась"), "{action:?}: {reason}"),
            other => panic!("{action:?}: ожидался провал, а не {other:?}"),
        }
        assert!(cmds.actions.is_empty(), "{action:?}: после обрыва команд нет");
    }
}

/// Наблюдение с рекордером в заданном состоянии (признак «пишет» согласован с состоянием, как у настоящего экрана).
fn obs_with_recorder(phase: VideoRecorderPhase) -> TickObs {
    let mut observation = recording_obs();
    observation.screen.state.video_recorder_phase = phase;
    observation.screen.state.video_recorder_recording = phase == VideoRecorderPhase::Recording;
    observation
}

#[test]
fn a_paused_recorder_is_not_a_broken_recording_while_the_pause_action_is_running() {
    let mut run = ActionRun::new(BudgetAction::PauseResume);
    let mut cmds = Cmds::default();
    run.poll(&recording_obs(), &mut cmds); // нажали паузу: стадия WaitPaused

    // Рекордер встал на паузу, затвор и рендер пока не подтвердили: это ожидание, а не провал.
    let polled = run.poll(&obs_with_recorder(VideoRecorderPhase::Paused), &mut Cmds::default());

    assert_eq!(polled, ActionPoll::Running, "пауза внутри действия паузы — норма");
}

#[test]
fn a_recorder_that_goes_idle_or_fails_during_the_pause_is_still_a_broken_recording() {
    for phase in [
        VideoRecorderPhase::Idle,
        VideoRecorderPhase::Stopping,
        VideoRecorderPhase::Failed,
    ] {
        let mut run = ActionRun::new(BudgetAction::PauseResume);
        run.poll(&recording_obs(), &mut Cmds::default());

        match run.poll(&obs_with_recorder(phase), &mut Cmds::default()) {
            ActionPoll::Fail(reason) => assert!(reason.contains("запись оборвалась"), "{phase:?}: {reason}"),
            other => panic!("{phase:?}: ожидался провал, а не {other:?}"),
        }
    }
}

#[test]
fn a_pause_nobody_asked_for_fails_every_other_action_and_the_pause_action_before_its_tap() {
    for action in [BudgetAction::Still, BudgetAction::Zoom, BudgetAction::FlipFront] {
        let mut run = ActionRun::new(action);
        match run.poll(&obs_with_recorder(VideoRecorderPhase::Paused), &mut Cmds::default()) {
            ActionPoll::Fail(reason) => assert!(
                reason.contains("на паузе, которую сценарий не просил"),
                "{action:?}: {reason}"
            ),
            other => panic!("{action:?}: ожидался провал, а не {other:?}"),
        }
    }
    let run = ActionRun::new(BudgetAction::PauseResume);
    assert!(
        !run.pause_is_expected(),
        "до нажатия паузы рекордеру на паузе быть не положено"
    );
}

#[test]
fn an_action_before_the_recording_runs_while_the_recorder_idles_and_is_proved_by_the_screen() {
    let mut run = ActionRun::before_recording(BudgetAction::Zoom, ActionRules::default());
    let mut observation = obs_with_recorder(VideoRecorderPhase::Idle);
    observation.engine.catalog = catalog_with_two_x();

    let mut cmds = Cmds::default();
    assert_eq!(
        run.poll(&observation, &mut cmds),
        ActionPoll::Running,
        "простой рекордера — норма до записи"
    );
    assert_eq!(
        cmds.actions,
        [ScreenAction::ZoomStopTapped {
            stop: 1,
            at: observation.ts
        }]
    );
    observation.screen.state.zoom.ratio_milli = 2_000;
    observation.screen.state.zoom.gliding = false;
    assert!(matches!(run.poll(&observation, &mut cmds), ActionPoll::Done(_)));
}

#[test]
fn a_recording_that_started_before_the_actions_were_done_fails_the_action_before_the_recording() {
    for phase in [VideoRecorderPhase::Recording, VideoRecorderPhase::Paused] {
        let mut run = ActionRun::before_recording(BudgetAction::Zoom, ActionRules::default());
        let mut cmds = Cmds::default();

        match run.poll(&obs_with_recorder(phase), &mut cmds) {
            ActionPoll::Fail(reason) => assert!(reason.contains("запись началась раньше срока"), "{phase:?}: {reason}"),
            other => panic!("{phase:?}: ожидался провал, а не {other:?}"),
        }
        assert!(cmds.actions.is_empty(), "{phase:?}: команд после провала нет");
    }
}

#[test]
fn the_same_idle_recorder_is_a_broken_recording_for_an_action_during_the_recording() {
    // Охрана обратного смысла: простой — норма только ДО записи; внутри записи он по-прежнему обрыв.
    let mut run = ActionRun::new(BudgetAction::Zoom);

    match run.poll(&obs_with_recorder(VideoRecorderPhase::Idle), &mut Cmds::default()) {
        ActionPoll::Fail(reason) => assert!(reason.contains("запись оборвалась"), "{reason}"),
        other => panic!("ожидался провал, а не {other:?}"),
    }
}
