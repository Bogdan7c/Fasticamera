//! RAW-сцена в сверке затвора с службой видеозаписи (`sim-04`): когда запись — это сцена, чем кончается сцена,
//! что делает кнопка снимка во время сцены (FR90) и что готовность не слепнет на устаревшем снимке.

use shell_contract::haptics::HapticPattern;
use video_contract::RecordingState;

use crate::action::ScreenAction;
use crate::effect::{Effect, VideoScreenIntent};
use crate::look_view::ProblemKind;
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::shutter::ShutterState;
use crate::test_support::{Screen, at_ms};
use crate::video::{
    RawSceneEndReason, RawSceneFacts, RawScenePhase, RawSceneReadiness, VideoAlert, VideoCommandId, VideoCommandKind,
    VideoCommandOutcome, VideoCommandSubmission, VideoCommandWatermark, VideoFacts, VideoFactsSnapshot,
    VideoRecorderEvent, VideoRecorderUpdate, VideoSnapshotSequence,
};

const USEFUL_CAPACITY_US: u64 = 16_000_000;

/// Факты покоя: кнопка записи взведена на сцену или нет.
fn idle_facts(readiness: RawSceneReadiness) -> VideoFacts {
    VideoFacts {
        raw_scene_readiness: readiness,
        ..VideoFacts::default()
    }
}

fn armed() -> RawSceneReadiness {
    RawSceneReadiness::Armed {
        useful_capacity_us: USEFUL_CAPACITY_US,
    }
}

/// Факты идущей сцены: запись у службы идёт как обычная, поверх — этап сцены.
fn scene_facts(phase: RawScenePhase) -> VideoFacts {
    VideoFacts {
        recording_state: RecordingState::Recording,
        raw_scene_readiness: armed(),
        raw_scene: Some(RawSceneFacts {
            phase,
            useful_remaining_us: USEFUL_CAPACITY_US,
        }),
        ..VideoFacts::default()
    }
}

fn video_screen(readiness: RawSceneReadiness) -> Screen {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFactsChanged(idle_facts(readiness)));
    screen
}

fn id(raw: u64) -> VideoCommandId {
    VideoCommandId::from_raw(raw)
}

/// Нажатие записи, выданный номер старта и подтверждение старта службой.
fn start_and_accept(screen: &mut Screen, raw: u64) {
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Submitted { id: id(raw) },
    });
    screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id: id(raw),
            kind: VideoCommandKind::StartRecording,
            outcome: VideoCommandOutcome::Accepted,
        }],
        snapshot: None,
    }));
}

/// Экран, на котором идёт сцена: взведено, записано, подтверждено, факты сцены пришли.
fn screen_recording_a_scene() -> Screen {
    let mut screen = video_screen(armed());
    start_and_accept(&mut screen, 1);
    screen.step(ScreenAction::VideoFactsChanged(scene_facts(RawScenePhase::WarmingUp {
        remaining_us: 3_000_000,
    })));
    assert!(screen.state.shutter.is_video_active());
    screen
}

fn scene_ended(reason: RawSceneEndReason) -> ScreenAction {
    ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::RawSceneEnded { reason }],
        snapshot: None,
    })
}

fn banner_kind(screen: &Screen) -> Option<ProblemKind> {
    screen.state.look().banner().map(|banner| banner.kind.clone())
}

#[test]
fn a_record_press_on_an_armed_button_is_a_scene_from_the_first_moment_and_ordinary_video_is_not() {
    let mut armed_screen = video_screen(armed());
    assert!(
        !armed_screen.state.raw_scene_in_progress(),
        "взведено, но запись не нажата — сцены ещё нет"
    );
    armed_screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(
        armed_screen.state.raw_scene_in_progress(),
        "нажали запись на взведённой кнопке: сцена, ещё до фактов сцены (кнопка снимка не мигнёт)"
    );

    let mut ordinary = video_screen(RawSceneReadiness::NotArmed);
    ordinary.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(ordinary.state.shutter.is_video_active());
    assert!(!ordinary.state.raw_scene_in_progress(), "обычное видео — не сцена");
}

#[test]
fn the_still_photo_is_refused_during_a_scene_and_still_works_in_ordinary_video() {
    let mut scene = screen_recording_a_scene();
    let refused = scene.step(ScreenAction::VideoStillShutterTapped { at: at_ms(2_000) });
    assert_eq!(
        refused.outcome,
        ActionOutcome::Rejected(Rejection::NotAvailableDuringRawScene)
    );
    assert!(
        !refused
            .effects
            .contains(&Effect::Video(VideoScreenIntent::CaptureVideoStill)),
        "снимок во время сцены не заказывается"
    );

    let mut ordinary = video_screen(RawSceneReadiness::NotArmed);
    start_and_accept(&mut ordinary, 1);
    let accepted = ordinary.step(ScreenAction::VideoStillShutterTapped { at: at_ms(2_000) });
    assert_eq!(accepted.outcome, ActionOutcome::Applied);
    assert!(
        accepted
            .effects
            .contains(&Effect::Video(VideoScreenIntent::CaptureVideoStill)),
        "во время обычного видео снимок как был"
    );
}

#[test]
fn the_pause_is_refused_during_a_scene_without_pausing_anything_and_still_works_in_ordinary_video() {
    let mut scene = screen_recording_a_scene();
    let before = scene.state.shutter;
    let refused = scene.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(2_000) });
    assert_eq!(
        refused.outcome,
        ActionOutcome::Rejected(Rejection::NotAvailableDuringRawScene)
    );
    assert!(
        !refused
            .effects
            .contains(&Effect::Video(VideoScreenIntent::PauseRecording)),
        "пауза во время сцены не заказывается (FR92)"
    );
    assert_eq!(scene.state.shutter, before, "затвор остался в записи, а не на паузе");

    let mut ordinary = video_screen(RawSceneReadiness::NotArmed);
    start_and_accept(&mut ordinary, 1);
    let accepted = ordinary.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(2_000) });
    assert_eq!(accepted.outcome, ActionOutcome::Applied);
    assert!(
        accepted
            .effects
            .contains(&Effect::Video(VideoScreenIntent::PauseRecording)),
        "в обычном видео пауза как была"
    );
    assert!(matches!(ordinary.state.shutter, ShutterState::Paused { .. }));
}

#[test]
fn every_scene_end_has_the_decided_banner_haptic_and_shutter() {
    use RawSceneEndReason::*;
    // (причина, баннер, вибро): нормальный конец — предупреждающий, сбои — вибро ошибки.
    let cases = [
        (SizeLimit, VideoAlert::RawSceneSizeLimit, HapticPattern::Warning),
        (OutOfSpace, VideoAlert::RawSceneOutOfSpace, HapticPattern::Error),
        (RecorderLost, VideoAlert::RawSceneFramesLost, HapticPattern::Error),
        (WriteFailed, VideoAlert::RawSceneWriteFailed, HapticPattern::Error),
        (CameraInterrupted, VideoAlert::RawSceneCameraLost, HapticPattern::Error),
        (AppPaused, VideoAlert::RawSceneAppInBackground, HapticPattern::Error),
        (StartFailed, VideoAlert::RawSceneNotStarted, HapticPattern::Error),
    ];
    for (reason, alert, haptic) in cases {
        let mut screen = screen_recording_a_scene();

        let out = screen.step(scene_ended(reason));

        assert_eq!(screen.state.shutter, ShutterState::Idle, "{reason:?}: затвор в покой");
        assert_eq!(
            banner_kind(&screen),
            Some(ProblemKind::Video(alert)),
            "{reason:?}: причина на баннере"
        );
        assert!(
            out.effects.contains(&Effect::Haptic(haptic)),
            "{reason:?}: вибро {haptic:?}"
        );
    }
}

#[test]
fn a_stop_by_the_person_ends_the_scene_quietly_without_a_banner() {
    let mut screen = screen_recording_a_scene();
    // Стоп человека: затвор сразу свободен, потом приходит событие конца.
    screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });
    assert_eq!(screen.state.shutter, ShutterState::Idle);

    let out = screen.step(scene_ended(RawSceneEndReason::Stopped));

    assert_eq!(banner_kind(&screen), None, "стоп по кнопке баннера не даёт");
    assert!(
        !out.effects.iter().any(|effect| matches!(effect, Effect::Haptic(_))),
        "и вибро не даёт"
    );
    assert_eq!(screen.state.shutter, ShutterState::Idle);
}

#[test]
fn a_scene_that_never_started_rolls_the_optimistic_shutter_back_and_stops_waiting_for_the_start() {
    let mut screen = video_screen(armed());
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Submitted { id: id(1) },
    });
    assert!(screen.state.video().is_start_pending());

    screen.step(scene_ended(RawSceneEndReason::StartFailed));

    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert!(
        !screen.state.video().is_start_pending(),
        "подтверждения старта сцены, которая не началась, не будет"
    );
    assert_eq!(
        banner_kind(&screen),
        Some(ProblemKind::Video(VideoAlert::RawSceneNotStarted))
    );
}

#[test]
fn readiness_follows_a_snapshot_that_is_stale_for_the_shutter_but_scene_facts_wait_for_a_fresh_one() {
    let mut screen = screen_recording_a_scene();
    // Команда отправлена (номер 2; кнопки паузы в сцене нет, но сверка снимка от этого не зависит); снимок снят ДО её
    // исполнения (водяной знак 1) — устаревший для затвора.
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::PauseRecording,
        submission: VideoCommandSubmission::Submitted { id: id(2) },
    });
    let stale_facts = VideoFacts {
        raw_scene_readiness: RawSceneReadiness::NotArmed,
        raw_scene: None,
        ..scene_facts(RawScenePhase::Recording)
    };

    screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: Vec::new(),
        snapshot: Some(VideoFactsSnapshot {
            sequence: VideoSnapshotSequence::from_raw(5),
            processed_through: VideoCommandWatermark::through(id(1)),
            facts: stale_facts,
        }),
    }));

    let facts = screen.state.video().facts();
    assert_eq!(
        facts.raw_scene_readiness,
        RawSceneReadiness::NotArmed,
        "готовность — свойство покоя, как носитель: берётся и из устаревшего снимка"
    );
    assert!(
        facts.raw_scene.is_some(),
        "факты сцены — как состояние записи: устаревший снимок их не стирает"
    );
}
