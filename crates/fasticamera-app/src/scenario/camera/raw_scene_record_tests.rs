//! Тесты шага «запись сцены»: нажатия, старт, держание, стоп, конец сцены сам по себе и провалы. Наблюдения собраны
//! руками, каталог сцен — настоящий (во временной папке), сцены в нём — настоящие, записанные писателем формата.

use std::time::{Duration, Instant};

use render_loop::viewfinder::VideoPathPhase;

use super::super::raw_scene_test_support::ScenesRoot;
use super::super::video_budget_actions::ActionRules;
use super::super::video_ui_smoke_test_support::{armed_obs, obs, probe};
use super::*;
use crate::camera_screen_recorder_phase::VideoRecorderPhase;
use crate::video_budget_config::BudgetAction;

const DURATION: Duration = Duration::from_millis(2_000);

fn plan(actions: &[BudgetAction]) -> SceneRunPlan {
    SceneRunPlan {
        duration: DURATION,
        pre_record: Duration::ZERO,
        actions: actions.to_vec(),
        action_rules: ActionRules::default(),
        skipped: Vec::new(),
    }
}

/// Шаг над пустым каталогом сцен и слот, куда он кладёт итог.
fn step_with(root: &ScenesRoot, actions: &[BudgetAction]) -> (SceneRecord, SceneRunSlot) {
    let slot = SceneRunSlot::default();
    let watch = SceneDirectoryWatch::begin(root.path()).expect("каталог читается");
    (SceneRecord::new(plan(actions), watch, slot.clone()), slot)
}

/// Наблюдение «сцена идёт»: затвор и рекордер пишут, рендер остаётся взведённым (кодера у сцены нет).
fn recording(accepted: u64) -> TickObs {
    obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Armed, 5),
        3,
        accepted,
    )
}

/// Наблюдение «покой»: затвор и рекордер свободны.
fn at_rest() -> TickObs {
    armed_obs()
}

fn later(base: &TickObs, offset: Duration) -> TickObs {
    TickObs {
        now: base.now + offset,
        ..base.clone()
    }
}

fn poll(step: &mut SceneRecord, observation: &TickObs) -> (Poll, Cmds) {
    let mut cmds = Cmds::default();
    let verdict = step.poll(observation, &mut cmds);
    (verdict, cmds)
}

/// Ведёт шаг до стадии «держим запись»: взвод, нажатие, подтверждённый старт. Возвращает момент старта.
fn drive_to_hold(step: &mut SceneRecord) -> Instant {
    let armed = armed_obs();
    assert_eq!(poll(step, &armed).0, Poll::Wait, "взвод подтверждён");
    let (_, cmds) = poll(step, &armed);
    assert_eq!(
        cmds.actions,
        [ScreenAction::ShutterTapped { at: armed.ts }],
        "Record нажат ровно раз"
    );
    let started = recording(1);
    assert_eq!(poll(step, &started).0, Poll::Wait);
    assert_eq!(step.stage(), "Hold");
    started.now
}

#[test]
fn a_scene_is_pressed_held_stopped_and_found_in_the_catalog() {
    let root = ScenesRoot::new("record-happy");
    let (mut step, slot) = step_with(&root, &[]);
    let started_at = drive_to_hold(&mut step);
    // Настоящий порядок: служба сцены создаёт ПАПКУ при старте, закрытый манифест появляется только при остановке.
    let scene_directory = root.path().join("20261218-scene");
    std::fs::create_dir_all(&scene_directory).expect("папка идущей сцены");

    // Пока время не вышло, стоп не нажимается.
    let (verdict, cmds) = poll(&mut step, &later(&recording(1), Duration::from_millis(500)));
    assert_eq!((verdict, cmds.actions.len()), (Poll::Wait, 0));

    // Время вышло: переход к стопу, следующий опрос нажимает стоп.
    let held = TickObs {
        now: started_at + DURATION + Duration::from_millis(10),
        ..recording(1)
    };
    poll(&mut step, &held);
    let (_, cmds) = poll(&mut step, &held);
    assert_eq!(
        cmds.actions,
        [ScreenAction::ShutterTapped { at: held.ts }],
        "стоп нажат ровно раз"
    );

    // Папка уже есть, но затвор ещё пишет: это не конец, шаг не пройден (иначе он объявил бы «закрыта» идущую сцену).
    assert_eq!(poll(&mut step, &held).0, Poll::Wait);
    // Служба сцены закрыла сцену (манифест записан), затвор и рекордер вернулись в покой: шаг пройден.
    root.write_plain("20261218-scene", 4);
    let Poll::Done(detail) = poll(&mut step, &at_rest()).0 else {
        panic!("шаг должен быть пройден, когда затвор и рекордер в покое, а папка сцены есть");
    };
    assert!(detail.contains("20261218-scene"), "{detail}");

    let facts = slot.take().expect("итог лёг в слот");
    assert_eq!(facts.stop, Some(StopOrigin::PressedByScenario));
    assert!(
        facts.recorded_ms >= 2_000,
        "держали не меньше плана: {}",
        facts.recorded_ms
    );
    assert_eq!(
        facts.new_scene.map(|scene| scene.name),
        Some("20261218-scene".to_owned())
    );
}

#[test]
fn a_refused_start_fails_the_step_and_names_the_counters() {
    let root = ScenesRoot::new("record-refused");
    let (mut step, slot) = step_with(&root, &[]);
    let armed = armed_obs();
    poll(&mut step, &armed);
    poll(&mut step, &armed);
    let mut refused = at_rest();
    refused.screen.video.refused = 1;

    let (verdict, _) = poll(&mut step, &refused);

    let Poll::Fail(reason) = verdict else {
        panic!("отказ рекордера должен провалить шаг")
    };
    assert!(reason.contains("отказов +1"), "{reason}");
    let facts = slot.take().expect("факты провала лежат в слоте");
    assert_eq!((facts.stop, facts.recorded_ms, facts.new_scene), (None, 0, None));
}

#[test]
fn a_start_failure_event_without_a_command_answer_is_named_as_such() {
    let root = ScenesRoot::new("record-start-failed");
    let (mut step, _slot) = step_with(&root, &[]);
    let armed = armed_obs();
    poll(&mut step, &armed);
    poll(&mut step, &armed);
    // StartFailed приходит одним автоматическим концом: запись не идёт, счётчик команд не менялся.
    let mut failed_start = at_rest();
    failed_start.screen.video.automatic_stops = 1;

    let Poll::Fail(reason) = poll(&mut step, &failed_start).0 else {
        panic!("автоматический конец при старте должен провалить шаг");
    };

    assert!(reason.contains("StartFailed"), "{reason}");
}

#[test]
fn a_running_scene_without_an_accepted_start_command_is_a_failure() {
    let root = ScenesRoot::new("record-unaccepted");
    let (mut step, _slot) = step_with(&root, &[]);
    let armed = armed_obs();
    poll(&mut step, &armed);
    poll(&mut step, &armed);

    let Poll::Fail(reason) = poll(&mut step, &recording(0)).0 else {
        panic!("запись без подтверждённой команды — расхождение");
    };

    assert!(reason.contains("accepted"), "{reason}");
}

#[test]
fn a_scene_that_ends_by_itself_during_the_hold_is_a_legal_end_not_a_broken_recording() {
    let root = ScenesRoot::new("record-ends-itself");
    let (mut step, slot) = step_with(&root, &[]);
    let started_at = drive_to_hold(&mut step);
    // Служба сцены кончила запись сама (предел объёма): затвор в покое, рекордер Idle, папка есть.
    root.write_ending("20261218-limit", 4, raw_series::scene::SceneEnding::SizeLimit);
    let ended = TickObs {
        now: started_at + Duration::from_millis(700),
        ..at_rest()
    };

    let (verdict, cmds) = poll(&mut step, &ended);
    assert_eq!(verdict, Poll::Wait, "конец сам по себе не провал шага");
    assert!(cmds.actions.is_empty(), "стоп не нажимается: нажимать нечего");
    assert_eq!(step.stage(), "WaitEnded");
    let Poll::Done(_) = poll(&mut step, &ended).0 else {
        panic!("шаг пройден, когда папка найдена");
    };

    let facts = slot.take().expect("слот");
    assert_eq!(facts.stop, Some(StopOrigin::EndedByRecorder));
    assert_eq!(facts.recorded_ms, 700);
}

#[test]
fn an_unrequested_pause_fails_the_hold() {
    let root = ScenesRoot::new("record-stray-pause");
    let (mut step, _slot) = step_with(&root, &[]);
    drive_to_hold(&mut step);
    let mut paused = recording(1);
    paused.screen.state.video_recorder_phase = VideoRecorderPhase::Paused;

    let Poll::Fail(reason) = poll(&mut step, &paused).0 else {
        panic!("посторонняя пауза должна провалить шаг");
    };

    assert!(reason.contains("пауз"), "{reason}");
}

#[test]
fn two_new_directories_name_neither_as_the_scene_of_this_run() {
    let root = ScenesRoot::new("record-ambiguous");
    let (mut step, slot) = step_with(&root, &[]);
    let started_at = drive_to_hold(&mut step);
    root.write_plain("scene-a", 2);
    root.write_plain("scene-b", 2);
    let ended = TickObs {
        now: started_at + Duration::from_millis(300),
        ..at_rest()
    };
    poll(&mut step, &ended);

    let Poll::Fail(reason) = poll(&mut step, &ended).0 else {
        panic!("две новые папки — неоднозначность");
    };

    assert!(reason.contains("scene-a") && reason.contains("scene-b"), "{reason}");
    assert_eq!(
        slot.take().expect("слот").new_scene,
        None,
        "ни одну из них нельзя называть своей"
    );
}

#[test]
fn no_new_directory_after_the_end_fails_after_the_wait_limit() {
    let root = ScenesRoot::new("record-no-directory");
    let (mut step, _slot) = step_with(&root, &[]);
    let started_at = drive_to_hold(&mut step);
    let ended = TickObs {
        now: started_at + Duration::from_millis(300),
        ..at_rest()
    };
    poll(&mut step, &ended);
    assert_eq!(
        poll(&mut step, &ended).0,
        Poll::Wait,
        "сразу после конца папки может ещё не быть"
    );

    let Poll::Fail(reason) = poll(&mut step, &later(&ended, END_TIMEOUT + Duration::from_secs(1))).0 else {
        panic!("папка не появилась — провал");
    };

    assert!(reason.contains("новой папки"), "{reason}");
}

#[test]
fn a_recorder_that_pauses_during_a_scene_fails_the_step_because_nobody_asked_for_it() {
    let root = ScenesRoot::new("record-unexpected-pause");
    let (mut step, _slot) = step_with(&root, &[]);
    let started_at = drive_to_hold(&mut step);
    let mut observation = recording(1);
    observation.now = started_at + Duration::from_millis(500);
    observation.screen.state.shutter_activity = ShutterActivity::Paused;
    observation.screen.state.video_recorder_phase = VideoRecorderPhase::Paused;

    let Poll::Fail(reason) = poll(&mut step, &observation).0 else {
        panic!("пауза в сцене — провал шага");
    };

    assert!(reason.contains("на паузе"), "{reason}");
}
