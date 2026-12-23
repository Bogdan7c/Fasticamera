//! Старт белой в повторе записанной сцены (`WhiteStart::ContinuesScene`, sim-11) и признак «указание из ответа».

use std::time::Duration;

use camera_contract::white::{WhiteRequestId, WhiteTransition};

use super::white_follow_support::*;
use super::white_support::*;
use super::*;
use crate::white::{ContinuedWhite, WhiteFollowPacing, WhiteMemoryLoad, WhiteResumeRule, WhiteStart};

/// Переход последнего указания у продолжаемой белой в этих проверках.
const RECORDED_TRANSITION: WhiteTransition = WhiteTransition::Over(Duration::from_millis(300));

fn continued(pacing: WhiteFollowPacing) -> WhiteStart {
    WhiteStart::ContinuesScene(ContinuedWhite {
        pacing,
        transition: RECORDED_TRANSITION,
    })
}

/// Движок сцены: в памяти белая 5000 К от источника, слежение включено; приложение вышло на передний план.
fn scene_rig(start: WhiteStart) -> FollowRig {
    let mut config = CameraEngineConfig::default();
    config.three_a.white.resume_rule = WhiteResumeRule::TakeFromSource;
    let (mut white, outside) = white_wiring(remembered_source(5_000.0));
    white.remembered_follow = followed();
    white.start = start;
    let wiring = ThreeAWiring::vendor(&config.three_a).with_white(white);
    let mut rig = Rig::over_fake_with_wiring(config, AppPresence::Background, FakeBackendControl::new(), wiring);
    rig.engine.load_catalog(rig.now);
    rig.pump();
    let mut scene = FollowRig::over((rig, outside));
    scene.rig.send(CameraCommand::EnterForeground);
    scene.rig.start_streaming_on_wide();
    scene
}

#[test]
fn a_continued_scene_neither_asks_nor_hides_on_its_first_foreground() {
    let scene = scene_rig(continued(WhiteFollowPacing::ByInterval));
    assert_eq!(scene.request(), None, "кадров ещё не было — спрашивать нечего");
    assert_eq!(scene.rig.held(), phone(setting(5_000.0, 0.0)), "белая сцены на месте");
    assert_eq!(
        scene.outside.directive().transition,
        RECORDED_TRANSITION,
        "указание несёт записанный переход"
    );

    // Тот же старт приложения открывает белую заново: заявка есть сразу.
    let launch = scene_rig(WhiteStart::AppLaunch);
    assert!(launch.request().is_some());
}

#[test]
fn a_scene_without_a_recorded_white_opens_as_a_launch_does() {
    let (mut launched, launched_outside) = white_rig();
    let (mut white, outside) = white_wiring(WhiteMemoryLoad::NothingRemembered);
    white.start = continued(WhiteFollowPacing::ByInterval);
    let config = CameraEngineConfig::default();
    let wiring = ThreeAWiring::vendor(&config.three_a).with_white(white);
    let mut rig = Rig::over_fake_with_wiring(config, AppPresence::Background, FakeBackendControl::new(), wiring);
    rig.engine.load_catalog(rig.now);
    rig.pump();
    rig.send(CameraCommand::EnterForeground);
    launched.send(CameraCommand::EnterForeground);
    assert_eq!(
        outside.directive().request,
        launched_outside.directive().request,
        "заявка открытия та же, что при запуске"
    );
    assert!(outside.directive().request.is_some());
    assert_eq!(
        outside.directive().transition,
        launched_outside.directive().transition,
        "продолжать нечего — переход тоже обычный"
    );
}

#[test]
fn a_later_return_of_a_continued_scene_is_an_ordinary_one() {
    let mut scene = scene_rig(continued(WhiteFollowPacing::ByInterval));
    scene.rig.send(CameraCommand::EnterBackground);
    scene.rig.send(CameraCommand::EnterForeground);
    assert!(scene.request().is_some(), "повторный выход на передний план спрашивает");
}

#[test]
fn the_pacing_decides_how_soon_the_next_question_is_asked() {
    for (pacing, asked_at_once) in [
        (WhiteFollowPacing::ByInterval, false),
        (WhiteFollowPacing::AsSoonAsAnswered, true),
    ] {
        let mut scene = scene_rig(continued(pacing));
        scene.frames(1);
        scene.answer(setting(4_000.0, 0.0));
        scene.frames(1);
        assert_eq!(scene.request().is_some(), asked_at_once, "{pacing:?}");
    }
}

#[test]
fn a_directive_names_the_answer_it_came_from_until_the_hand_takes_over() {
    let mut scene = scene_rig(continued(WhiteFollowPacing::ByInterval));
    assert_eq!(scene.outside.directive().from_answer, None);
    scene.frames(1);
    let asked = scene.request().expect("слежение спросило").id;
    scene.answer(setting(4_000.0, 0.0));
    assert_eq!(scene.outside.directive().from_answer, Some(asked));
    assert_eq!(asked, WhiteRequestId(1));

    assert_eq!(
        scene.rig.send(CameraCommand::SetWhite {
            setting: setting(3_000.0, 0.0),
            transition: WhiteTransition::Immediate,
        }),
        CommandOutcome::Accepted
    );
    assert_eq!(scene.outside.directive().from_answer, None, "белая теперь не из ответа");
}
