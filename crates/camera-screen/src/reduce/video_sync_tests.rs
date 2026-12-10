//! Тесты сверки затвора с правдой службы видеозаписи (контракт W1): номер команды, исходы, концы записи,
//! водяной знак снимков и готовность носителя.

use shell_contract::haptics::HapticPattern;
use video_contract::{
    RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability, StorageDestination, UriRef,
};

use crate::action::ScreenAction;
use crate::effect::{Effect, VideoScreenIntent};
use crate::look_view::ProblemKind;
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::shutter::ShutterState;
use crate::test_support::{Screen, at_ms, settings_facts};
use crate::video::{
    CheckedStorage, RecordingEndCause, RecordingEndResult, VideoAlert, VideoCommandId, VideoCommandKind,
    VideoCommandOutcome, VideoCommandProblem, VideoCommandSubmission, VideoCommandWatermark, VideoFacts,
    VideoFactsSnapshot, VideoRecorderEvent, VideoRecorderUpdate, VideoSnapshotSequence, VideoStartReadiness,
    VideoSubmitRejection,
};

/// Экран в `VIDEO` с готовым штатным носителем.
fn video_screen() -> Screen {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFactsChanged(facts_with(
        RecordingState::Idle,
        ready_dcim(),
    )));
    screen
}

fn ready_dcim() -> Option<StorageAvailability> {
    Some(StorageAvailability::Ready {
        free_bytes: 16 * 1024 * 1024 * 1024,
        total_bytes: 64 * 1024 * 1024 * 1024,
        label: "DCIM/Camera".into(),
        is_removable_usb: false,
    })
}

fn facts_with(recording_state: RecordingState, storage: Option<StorageAvailability>) -> VideoFacts {
    VideoFacts {
        recording_state,
        storage: storage.map(|availability| CheckedStorage {
            destination: StorageDestination::DefaultMediaStore,
            availability,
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

fn snapshot(sequence: u64, through: u64, state: RecordingState, duration_us: u64) -> ScreenAction {
    let mut facts = facts_with(state, ready_dcim());
    facts.recorded_duration_us = duration_us;
    ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: Vec::new(),
        snapshot: Some(VideoFactsSnapshot {
            sequence: VideoSnapshotSequence::from_raw(sequence),
            processed_through: VideoCommandWatermark::through(id(through)),
            facts,
        }),
    })
}

fn finished(raw: u64, kind: VideoCommandKind, outcome: VideoCommandOutcome) -> ScreenAction {
    ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id: id(raw),
            kind,
            outcome,
        }],
        snapshot: None,
    })
}

fn banner(screen: &Screen) -> Option<(u64, ProblemKind)> {
    screen
        .state
        .look()
        .banner()
        .map(|banner| (banner.number, banner.kind.clone()))
}

/// Тап по затвору + выданный номер старта + подтверждение старта.
fn start_and_accept(screen: &mut Screen, raw: u64) {
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    submitted(screen, VideoCommandKind::StartRecording, raw);
    screen.step(finished(
        raw,
        VideoCommandKind::StartRecording,
        VideoCommandOutcome::Accepted,
    ));
}

#[test]
fn timer_waits_for_accepted_start_and_then_runs() {
    let mut screen = video_screen();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    submitted(&mut screen, VideoCommandKind::StartRecording, 1);
    assert!(screen.state.video().is_start_pending(), "затвор «запускается»");
    // Прошло 2 с, а рекордер ещё не подтвердил: таймер стоит на нуле.
    screen.step(ScreenAction::Tick(at_ms(3_000)));
    assert_eq!(screen.state.video().displayed_duration_us(at_ms(3_000)), 0);

    screen.step(finished(
        1,
        VideoCommandKind::StartRecording,
        VideoCommandOutcome::Accepted,
    ));
    assert!(!screen.state.video().is_start_pending());
    assert!(
        screen.state.video().displayed_duration_us(at_ms(4_000)) >= 900_000,
        "после Accepted таймер идёт"
    );
}

#[test]
fn stale_recording_snapshot_after_optimistic_pause_and_stop_does_not_flip_shutter() {
    let mut screen = video_screen();
    start_and_accept(&mut screen, 1);
    screen.step(snapshot(1, 1, RecordingState::Recording, 500_000));

    screen.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(2_000) });
    submitted(&mut screen, VideoCommandKind::PauseRecording, 2);
    // Снимок снят ДО исполнения паузы (водяной знак 1): затвор остаётся на паузе.
    screen.step(snapshot(2, 1, RecordingState::Recording, 900_000));
    assert!(matches!(screen.state.shutter, ShutterState::Paused { .. }));
    // Свежий снимок с паузой — правда.
    screen.step(snapshot(3, 2, RecordingState::Paused, 1_000_000));
    assert!(matches!(screen.state.shutter, ShutterState::Paused { .. }));

    screen.step(ScreenAction::ShutterTapped { at: at_ms(3_000) });
    submitted(&mut screen, VideoCommandKind::StopRecording, 3);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    // Запоздалый «идёт запись» (водяной знак 2) не возвращает затвор в запись.
    screen.step(snapshot(4, 2, RecordingState::Recording, 1_100_000));
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert_eq!(screen.state.video().displayed_duration_us(at_ms(3_500)), 0);

    // Снимок старее уже применённого игнорируется целиком.
    screen.step(snapshot(3, 3, RecordingState::Recording, 0));
    assert_eq!(screen.state.shutter, ShutterState::Idle);
}

#[test]
fn refused_start_shows_reason_banner_every_time_and_never_runs_timer() {
    let mut screen = video_screen();
    let mut numbers = Vec::new();
    for raw in [1, 2] {
        screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
        submitted(&mut screen, VideoCommandKind::StartRecording, raw);
        let out = screen.step(finished(
            raw,
            VideoCommandKind::StartRecording,
            VideoCommandOutcome::Refused(VideoCommandProblem::UsbStorageMissing),
        ));
        assert_eq!(screen.state.shutter, ShutterState::Idle, "отказ откатывает затвор");
        assert_eq!(screen.state.video().displayed_duration_us(at_ms(5_000)), 0);
        assert!(out.effects.contains(&Effect::Haptic(HapticPattern::Error)));
        let (number, kind) = banner(&screen).expect("баннер отказа");
        assert_eq!(kind, ProblemKind::Video(VideoAlert::UsbStorageMissing));
        numbers.push(number);
    }
    assert!(
        numbers[1] > numbers[0],
        "второй одинаковый отказ — второй баннер: {numbers:?}"
    );
}

#[test]
fn automatic_recording_end_resets_shutter_and_names_the_cause() {
    let mut screen = video_screen();
    start_and_accept(&mut screen, 1);
    assert!(screen.state.shutter.is_video_active());

    let out = screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::RecordingEnded {
            cause: RecordingEndCause::UsbDisconnected,
            result: RecordingEndResult::Saved { media_uri: None },
        }],
        snapshot: None,
    }));
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert_eq!(
        banner(&screen).map(|(_, kind)| kind),
        Some(ProblemKind::Video(VideoAlert::StoppedUsbDisconnected))
    );
    assert!(out.effects.contains(&Effect::Haptic(HapticPattern::Error)));
}

#[test]
fn user_stop_saved_raises_no_banner_but_lost_file_does() {
    let mut screen = video_screen();
    start_and_accept(&mut screen, 1);
    screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });
    screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::RecordingEnded {
            cause: RecordingEndCause::UserStop,
            result: RecordingEndResult::Saved { media_uri: None },
        }],
        snapshot: None,
    }));
    assert_eq!(banner(&screen), None);

    screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::RecordingEnded {
            cause: RecordingEndCause::UserStop,
            result: RecordingEndResult::Lost { detail: "moov".into() },
        }],
        snapshot: None,
    }));
    assert_eq!(
        banner(&screen).map(|(_, kind)| kind),
        Some(ProblemKind::Video(VideoAlert::RecordingLost))
    );
}

#[test]
fn rejected_submission_reverts_start_and_reports_recorder_unavailable() {
    let mut screen = video_screen();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Rejected {
            reason: VideoSubmitRejection::WorkerStopped,
        },
    });
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert!(!screen.state.video().is_start_pending());
    assert_eq!(
        banner(&screen).map(|(_, kind)| kind),
        Some(ProblemKind::Video(VideoAlert::RecorderUnavailable))
    );
}

#[test]
fn fresh_screen_adopts_recording_started_by_previous_screen() {
    let mut screen = video_screen();
    screen.step(snapshot(7, 5, RecordingState::Recording, 4_000_000));
    assert!(matches!(screen.state.shutter, ShutterState::Recording { .. }));
    assert!(
        screen.state.video().displayed_duration_us(screen.state.last_time) >= 4_000_000,
        "таймер продолжает уже записанное"
    );
}

#[test]
fn usb_destination_with_unknown_availability_is_checking_but_dcim_is_allowed() {
    let usb = StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/1".to_owned()).expect("uri"));
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| settings.video.storage = usb));
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(
        screen.state.effective_video_summary().start_readiness,
        VideoStartReadiness::Blocked(VideoAlert::StorageChecking)
    );
    let attempt = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert_eq!(attempt.outcome, ActionOutcome::Rejected(Rejection::StorageUnavailable));
    assert!(!attempt.effects.iter().any(|e| matches!(e, Effect::Video(_))));
    assert_eq!(
        banner(&screen).map(|(_, kind)| kind),
        Some(ProblemKind::Video(VideoAlert::StorageChecking))
    );

    let mut dcim = Screen::ready();
    dcim.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(
        dcim.state.effective_video_summary().start_readiness,
        VideoStartReadiness::Ready,
        "DCIM при неизвестной доступности не блокируется: решит проверка при старте"
    );
    let start = dcim.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(
        start
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Video(VideoScreenIntent::StartRecording(_))))
    );
}

#[test]
fn below_hard_stop_blocks_start_with_storage_full_text() {
    let mut screen = video_screen();
    let mut full = facts_with(RecordingState::Idle, ready_dcim());
    full.space_estimate = Some(RecordingSpaceEstimate {
        free_bytes: 512 * 1024 * 1024,
        reserve_bytes: 1024 * 1024 * 1024,
        total_bitrate_bps: 50_000_000,
        remaining_seconds: 0,
        status: SpaceStatus::BelowHardStop,
    });
    screen.step(ScreenAction::VideoFactsChanged(full));
    assert!(!screen.state.effective_video_summary().can_start_recording());
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert_eq!(
        banner(&screen).map(|(_, kind)| kind),
        Some(ProblemKind::Video(VideoAlert::StorageFull))
    );
    assert_eq!(
        crate::widget::problem_banner::problem_text(&ProblemKind::Video(VideoAlert::StorageFull)),
        "STORAGE FULL"
    );
}

#[test]
fn pause_tapped_before_start_is_accepted_does_not_run_the_timer() {
    let mut screen = video_screen();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    submitted(&mut screen, VideoCommandKind::StartRecording, 1);
    screen.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(1_050) });
    submitted(&mut screen, VideoCommandKind::PauseRecording, 2);
    screen.step(finished(
        1,
        VideoCommandKind::StartRecording,
        VideoCommandOutcome::Accepted,
    ));
    assert!(matches!(screen.state.shutter, ShutterState::Paused { .. }));
    assert_eq!(
        screen.state.video().displayed_duration_us(at_ms(9_000)),
        0,
        "на паузе часы не идут, даже если старт подтвердился позже"
    );

    // «Продолжить» и свежий снимок с записью — часы пошли.
    screen.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(9_000) });
    submitted(&mut screen, VideoCommandKind::ResumeRecording, 3);
    screen.step(snapshot(1, 3, RecordingState::Recording, 100_000));
    assert!(matches!(screen.state.shutter, ShutterState::Recording { .. }));
    assert!(screen.state.video().displayed_duration_us(at_ms(10_000)) >= 100_000);
}

#[test]
fn quicktake_from_photo_is_submitted_even_while_usb_is_unchecked() {
    let usb = StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/1".to_owned()).expect("uri"));
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| settings.video.storage = usb));
    assert_eq!(
        screen.state.effective_video_summary().start_readiness,
        VideoStartReadiness::Blocked(VideoAlert::StorageChecking),
        "в PHOTO носитель не опрашивается — доступность неизвестна"
    );
    // В PHOTO носитель не опрашивается, поэтому QuickTake решает проверка при старте в службе.
    let hold = screen.step(ScreenAction::VolumeKey {
        phase: crate::action::KeyPhase::Repeated,
        at: at_ms(1_000),
    });
    assert!(hold.effects.contains(&Effect::Video(VideoScreenIntent::StartRecording(
        crate::effect::VideoRecordingKind::QuickTake
    ))));
    submitted(&mut screen, VideoCommandKind::StartRecording, 1);
    screen.step(finished(
        1,
        VideoCommandKind::StartRecording,
        VideoCommandOutcome::Refused(VideoCommandProblem::UsbStorageMissing),
    ));
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert_eq!(
        banner(&screen).map(|(_, kind)| kind),
        Some(ProblemKind::Video(VideoAlert::UsbStorageMissing))
    );
}

#[test]
fn top_bar_and_start_readiness_ignore_storage_facts_of_another_destination() {
    let usb = StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/1".to_owned()).expect("uri"));
    let folder = StorageDestination::CustomSafFolder(UriRef::try_from("content://f/b".to_owned()).expect("uri"));
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| settings.video.storage = usb.clone()));
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));

    // Готовый DCIM — факт другого места: USB всё ещё «проверяется», старт закрыт.
    screen.step(ScreenAction::VideoFactsChanged(facts_with(
        RecordingState::Idle,
        ready_dcim(),
    )));
    let summary = screen.state.effective_video_summary();
    assert_eq!(
        summary.start_readiness,
        VideoStartReadiness::Blocked(VideoAlert::StorageChecking)
    );
    assert_eq!(summary.storage_badge.as_ref().map(|badge| badge.text()), Some("USB …"));

    // Проверка самого USB: отключён.
    let usb_off = VideoFacts {
        storage: Some(CheckedStorage {
            destination: usb,
            availability: StorageAvailability::ExternalStorageUnavailable {
                reason: "отключён".into(),
            },
        }),
        ..VideoFacts::default()
    };
    screen.step(ScreenAction::VideoFactsChanged(usb_off));
    assert_eq!(
        screen.state.effective_video_summary().start_readiness,
        VideoStartReadiness::Blocked(VideoAlert::UsbStorageMissing)
    );

    // Сменили место на папку: «USB OFF» прежнего места её не блокирует и не красит плашку.
    screen.step(settings_facts(|settings| settings.video.storage = folder));
    let summary = screen.state.effective_video_summary();
    assert_eq!(summary.start_readiness, VideoStartReadiness::Ready);
    assert_eq!(summary.storage_badge, None);
}
