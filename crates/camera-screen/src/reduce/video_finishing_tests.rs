//! Тесты краёв сверки затвора: пауза до подтверждения старта, тап по записи сразу после стопа и баннеры
//! взвода превью (исходы взвода и снятия никогда не поднимают баннер).

use video_contract::{RecordingState, StorageAvailability, StorageDestination};

use crate::action::ScreenAction;
use crate::look_view::ProblemKind;
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::shutter::ShutterState;
use crate::test_support::{Screen, at_ms};
use crate::video::{
    CheckedStorage, VideoAlert, VideoCommandId, VideoCommandKind, VideoCommandOutcome, VideoCommandProblem,
    VideoCommandSubmission, VideoCommandWatermark, VideoFacts, VideoFactsSnapshot, VideoRecorderEvent,
    VideoRecorderUpdate, VideoSnapshotSequence,
};

fn video_screen() -> Screen {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFactsChanged(facts(RecordingState::Idle, 0)));
    screen
}

fn facts(recording_state: RecordingState, recorded_duration_us: u64) -> VideoFacts {
    VideoFacts {
        recording_state,
        recorded_duration_us,
        storage: Some(CheckedStorage {
            destination: StorageDestination::DefaultMediaStore,
            availability: StorageAvailability::Ready {
                free_bytes: 16 * 1024 * 1024 * 1024,
                total_bytes: 64 * 1024 * 1024 * 1024,
                label: "DCIM/Camera".into(),
                is_removable_usb: false,
            },
        }),
        ..VideoFacts::default()
    }
}

fn id(raw: u64) -> VideoCommandId {
    VideoCommandId::from_raw(raw)
}

fn submitted(screen: &mut Screen, kind: VideoCommandKind, raw: u64) {
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind,
        submission: VideoCommandSubmission::Submitted { id: id(raw) },
    });
}

fn update(events: Vec<VideoRecorderEvent>, snapshot: Option<VideoFactsSnapshot>) -> ScreenAction {
    ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate { events, snapshot })
}

fn snapshot(sequence: u64, through: u64, state: RecordingState, duration_us: u64) -> VideoFactsSnapshot {
    VideoFactsSnapshot {
        sequence: VideoSnapshotSequence::from_raw(sequence),
        processed_through: VideoCommandWatermark::through(id(through)),
        facts: facts(state, duration_us),
    }
}

fn finished(raw: u64, kind: VideoCommandKind, outcome: VideoCommandOutcome) -> VideoRecorderEvent {
    VideoRecorderEvent::CommandFinished {
        id: id(raw),
        kind,
        outcome,
    }
}

fn banner_kind(screen: &Screen) -> Option<ProblemKind> {
    screen.state.look().banner().map(|banner| banner.kind.clone())
}

#[test]
fn pause_tapped_before_start_is_confirmed_still_shows_the_recorded_time_from_the_service() {
    let mut screen = video_screen();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    submitted(&mut screen, VideoCommandKind::StartRecording, 1);
    // Пауза нажата, пока старт ещё подтверждается: локальные часы не запускались и не останавливались.
    screen.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(1_500) });
    submitted(&mut screen, VideoCommandKind::PauseRecording, 2);
    assert!(matches!(screen.state.shutter, ShutterState::Paused { .. }));

    screen.step(update(
        vec![
            finished(1, VideoCommandKind::StartRecording, VideoCommandOutcome::Accepted),
            finished(2, VideoCommandKind::PauseRecording, VideoCommandOutcome::Accepted),
        ],
        Some(snapshot(1, 2, RecordingState::Paused, 3_000_000)),
    ));

    assert!(matches!(screen.state.shutter, ShutterState::Paused { .. }));
    assert_eq!(
        screen.state.video().displayed_duration_us(at_ms(9_000)),
        3_000_000,
        "на паузе таймер показывает записанное рекордером, а не 00:00:00 и не бежит дальше"
    );
}

#[test]
fn idle_screen_with_stale_facts_of_a_finished_recording_still_shows_zero() {
    let mut screen = video_screen();
    screen.step(update(
        Vec::new(),
        Some(snapshot(1, 0, RecordingState::Idle, 7_000_000)),
    ));
    assert_eq!(screen.state.video().displayed_duration_us(at_ms(2_000)), 0);
}

#[test]
fn record_tap_right_after_stop_is_rejected_with_a_saving_notice_instead_of_silence() {
    let mut screen = video_screen();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    submitted(&mut screen, VideoCommandKind::StartRecording, 1);
    screen.step(update(
        vec![finished(
            1,
            VideoCommandKind::StartRecording,
            VideoCommandOutcome::Accepted,
        )],
        Some(snapshot(1, 1, RecordingState::Recording, 500_000)),
    ));
    // Стоп: затвор сразу свободен, а снимок службы ещё говорит «идёт запись» (файл дописывается).
    screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });
    submitted(&mut screen, VideoCommandKind::StopRecording, 2);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert_eq!(banner_kind(&screen), None);

    let outcome = screen.step(ScreenAction::ShutterTapped { at: at_ms(2_100) });

    assert!(matches!(
        outcome.outcome,
        ActionOutcome::Rejected(Rejection::VideoStillBusy)
    ));
    assert_eq!(
        banner_kind(&screen),
        Some(ProblemKind::Video(VideoAlert::RecorderBusy)),
        "тап по записи пока сохраняется прошлый ролик отвечает плашкой, а не молчит"
    );
    assert_eq!(screen.state.shutter, ShutterState::Idle, "новая запись не началась");
}

#[test]
fn arming_outcomes_never_raise_a_banner_even_when_the_problem_has_one() {
    let mut screen = video_screen();
    // Взвод и снятие уже ушли с экрана при входе в VIDEO; подставляем номера по ним.
    for (raw, kind, problem) in [
        (10, VideoCommandKind::ArmPreview, VideoCommandProblem::RecorderBusy),
        (11, VideoCommandKind::DisarmPreview, VideoCommandProblem::RecorderBusy),
        (
            12,
            VideoCommandKind::ArmPreview,
            VideoCommandProblem::PreviewLockedByRecording,
        ),
        (
            13,
            VideoCommandKind::ArmPreview,
            VideoCommandProblem::PlatformFailed { detail: "x".into() },
        ),
    ] {
        submitted(&mut screen, kind, raw);
        screen.step(update(
            vec![finished(raw, kind, VideoCommandOutcome::Refused(problem))],
            None,
        ));
        assert_eq!(banner_kind(&screen), None, "исход взвода {raw} поднял плашку");
    }
}
