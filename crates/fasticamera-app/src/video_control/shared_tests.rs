//! Граничные тесты общего состояния службы: номера команд, подключение экрана, порядок событий, снимки.

use std::time::Duration;

use camera_screen::video::PreviewArmCause;
use camera_screen::{
    RecordingEndCause, RecordingEndResult, VideoCommandId, VideoCommandKind, VideoCommandOutcome,
    VideoCommandSubmission, VideoCommandWatermark, VideoFacts, VideoRecorderEvent, VideoRecordingKind,
    VideoScreenIntent, VideoSubmitRejection,
};
use video_contract::{RecordingState, VideoStopReason};

use super::*;

fn stop() -> VideoScreenIntent {
    VideoScreenIntent::StopRecording(VideoStopReason::UserStopped)
}

fn accepted(raw: u64) -> VideoRecorderEvent {
    VideoRecorderEvent::CommandFinished {
        id: VideoCommandId::from_raw(raw),
        kind: VideoCommandKind::StopRecording,
        outcome: VideoCommandOutcome::Accepted,
    }
}

#[test]
fn commands_get_increasing_ids_and_are_never_dropped() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    let ids: Vec<_> = (0..100)
        .map(|_| shared.submit(screen, stop(), &VideoPortContext::default()))
        .collect();
    assert_eq!(
        ids[0],
        VideoCommandSubmission::Submitted {
            id: VideoCommandId::from_raw(1)
        }
    );
    assert_eq!(
        ids[99],
        VideoCommandSubmission::Submitted {
            id: VideoCommandId::from_raw(100)
        }
    );

    let mut seen = SeenGenerations::default();
    let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
    assert_eq!(
        inbox.commands.len(),
        100,
        "неограниченная очередь: ни одна команда не потеряна"
    );
    assert!(
        inbox.context_change.is_some(),
        "начальный контекст применяется первым пробуждением"
    );
}

#[test]
fn replaced_screen_is_detached_and_new_screen_gets_last_snapshot() {
    let shared = ControlShared::new(VideoPortContext::default());
    let old_screen = shared.attach_screen();
    let recording = VideoFacts {
        recording_state: RecordingState::Recording,
        ..VideoFacts::default()
    };
    shared.publish(Vec::new(), recording.clone(), VideoCommandWatermark::NOTHING_PROCESSED);
    assert!(shared.take_updates(old_screen).snapshot.is_some());

    let new_screen = shared.attach_screen();
    assert_eq!(
        shared.submit(old_screen, stop(), &VideoPortContext::default()),
        VideoCommandSubmission::Rejected {
            reason: VideoSubmitRejection::ScreenDetached
        }
    );
    assert!(shared.take_updates(old_screen).is_empty(), "прежний экран молчит");
    let update = shared.take_updates(new_screen);
    assert_eq!(
        update.snapshot.map(|snapshot| snapshot.facts),
        Some(recording),
        "свежий экран сразу узнаёт об идущей записи"
    );
}

#[test]
fn identical_events_are_not_deduplicated_and_snapshot_sequence_grows_only_on_change() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    let ended = VideoRecorderEvent::RecordingEnded {
        cause: RecordingEndCause::UsbDisconnected,
        result: RecordingEndResult::Saved { media_uri: None },
    };
    shared.publish(
        vec![ended.clone()],
        VideoFacts::default(),
        VideoCommandWatermark::NOTHING_PROCESSED,
    );
    shared.publish(
        vec![ended.clone()],
        VideoFacts::default(),
        VideoCommandWatermark::NOTHING_PROCESSED,
    );
    let update = shared.take_updates(screen);
    assert_eq!(
        update.events,
        vec![ended.clone(), ended],
        "одинаковые события — оба доставлены"
    );
    let first = update.snapshot.expect("первый снимок").sequence;

    // Тот же снимок без изменений — нового номера нет.
    shared.publish(
        Vec::new(),
        VideoFacts::default(),
        VideoCommandWatermark::NOTHING_PROCESSED,
    );
    assert!(shared.take_updates(screen).snapshot.is_none());

    // Сменился только водяной знак (исполнена команда) — новый снимок с большим номером.
    shared.publish(
        vec![accepted(1)],
        VideoFacts::default(),
        VideoCommandWatermark::through(VideoCommandId::from_raw(1)),
    );
    let update = shared.take_updates(screen);
    assert_eq!(update.events, vec![accepted(1)]);
    let next = update.snapshot.expect("новый снимок");
    assert!(next.sequence > first);
    assert!(next.processed_through.covers(VideoCommandId::from_raw(1)));
}

#[test]
fn panicked_worker_rejects_commands_and_reports_control_lost_once() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    shared.mark_panicked(RecordingAtPanic::NotActiveOrUnknown);
    assert_eq!(shared.health(), VideoControlHealth::Panicked);
    assert_eq!(
        shared.submit(screen, stop(), &VideoPortContext::default()),
        VideoCommandSubmission::Rejected {
            reason: VideoSubmitRejection::WorkerStopped
        }
    );
    assert_eq!(
        shared.take_updates(screen).events,
        vec![VideoRecorderEvent::ControlLost]
    );
    assert!(shared.take_updates(screen).events.is_empty());
}

#[test]
fn detaching_current_screen_stops_storage_watch_and_presence_is_a_slot() {
    let context = VideoPortContext {
        screen_mode: ScreenVideoMode::VideoMode,
        ..VideoPortContext::default()
    };
    let shared = ControlShared::new(context.clone());
    let screen = shared.attach_screen();
    let mut seen = SeenGenerations::default();
    let _initial = shared.wait_for_work(&mut seen, Duration::ZERO);

    shared.set_presence(AppPresence::Background);
    shared.set_presence(AppPresence::Background);
    let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
    assert_eq!(inbox.presence, AppPresence::Background);

    // Смена контекста (поворот в момент ухода) присутствие НЕ меняет: опрос в фоне не включается.
    shared.update_context(screen, &VideoPortContext::default());
    let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
    assert_eq!(inbox.presence, AppPresence::Background);

    // Команда пользователя после ухода в фон — признак возвращения (запасной путь к `app_resumed`).
    shared.submit(screen, stop(), &VideoPortContext::default());
    let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
    assert_eq!(inbox.presence, AppPresence::Foreground);

    // Экран вернул режим VIDEO, затем ушёл.
    shared.update_context(screen, &context);
    let _video_again = shared.wait_for_work(&mut seen, Duration::ZERO);

    shared.detach_screen(screen);
    let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
    assert_eq!(
        inbox.context_change.map(|context| context.screen_mode),
        Some(ScreenVideoMode::OtherMode),
        "без экрана носитель не опрашивается"
    );
}

fn arm() -> VideoScreenIntent {
    VideoScreenIntent::ArmPreview(PreviewArmCause::EnteredVideo)
}

fn quicktake_start() -> VideoScreenIntent {
    VideoScreenIntent::StartRecording(VideoRecordingKind::QuickTake)
}

#[test]
fn preview_hold_is_visible_from_submit_time_and_survives_the_workers_iteration_end() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    assert_eq!(shared.preview_hold(), PreviewHold::Released);

    // Вход в VIDEO и тут же «Домой»: команда ещё в очереди, а порядок паузы уже спрашивает про камеру.
    shared.submit(screen, arm(), &VideoPortContext::default());
    assert_eq!(
        shared.preview_hold(),
        PreviewHold::Held,
        "заявка видна с момента постановки"
    );

    // Рабочий поток заканчивает прошлую итерацию («не взведено») и не стирает заявку, которая ещё в очереди.
    shared.publish_preview_hold(false);
    assert_eq!(shared.preview_hold(), PreviewHold::Held);

    // Команду забрали и исполняют: камера по-прежнему занята, хотя в очереди её уже нет.
    let mut seen = SeenGenerations::default();
    let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
    assert_eq!(inbox.commands.len(), 1);
    assert_eq!(
        shared.preview_hold(),
        PreviewHold::Held,
        "исполнение взвода держит камеру"
    );

    // Взвод не удался: конец итерации честно говорит «не держу».
    shared.publish_preview_hold(false);
    assert_eq!(shared.preview_hold(), PreviewHold::Released);
}

#[test]
fn quicktake_start_holds_the_camera_while_standard_start_and_stop_do_not() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    shared.submit(
        screen,
        VideoScreenIntent::StartRecording(VideoRecordingKind::Standard),
        &VideoPortContext::default(),
    );
    shared.submit(screen, stop(), &VideoPortContext::default());
    assert_eq!(
        shared.preview_hold(),
        PreviewHold::Released,
        "обычный старт не взводит камеру сам: она уже взведена превью"
    );

    shared.submit(screen, quicktake_start(), &VideoPortContext::default());
    assert_eq!(
        shared.preview_hold(),
        PreviewHold::Held,
        "разовый старт QuickTake взводит камеру внутри итерации"
    );

    let mut seen = SeenGenerations::default();
    shared.wait_for_work(&mut seen, Duration::ZERO);
    shared.publish_preview_hold(true);
    assert_eq!(
        shared.preview_hold(),
        PreviewHold::Held,
        "после взвода держит рабочий поток"
    );
    shared.publish_preview_hold(false);
    assert_eq!(shared.preview_hold(), PreviewHold::Released);
}

#[test]
fn automatic_commands_do_not_bring_the_app_back_from_background_but_user_commands_do() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    let mut seen = SeenGenerations::default();
    let _initial = shared.wait_for_work(&mut seen, Duration::ZERO);
    shared.set_presence(AppPresence::Background);
    let _background = shared.wait_for_work(&mut seen, Duration::ZERO);

    // Поворот телефона в момент ухода в фон шлёт «взвести превью»; фонарик и помощники — тоже автоматика.
    for intent in [
        arm(),
        VideoScreenIntent::DisarmPreview,
        VideoScreenIntent::SetTorch(video_contract::TorchVideoMode::On),
        VideoScreenIntent::SetAssistantOverlays(video_contract::VideoAssistantFlags::default()),
        VideoScreenIntent::StopRecording(VideoStopReason::CameraStreamError {
            detail: "потеряна живая камера".to_owned(),
        }),
    ] {
        shared.submit(screen, intent, &VideoPortContext::default());
        let inbox = shared.wait_for_work(&mut seen, Duration::ZERO);
        assert_eq!(
            inbox.presence,
            AppPresence::Background,
            "автоматика не возвращает приложение из фона"
        );
    }

    // Тап по затвору — человек смотрит на экран.
    shared.submit(
        screen,
        VideoScreenIntent::StartRecording(VideoRecordingKind::Standard),
        &VideoPortContext::default(),
    );
    assert_eq!(
        shared.wait_for_work(&mut seen, Duration::ZERO).presence,
        AppPresence::Foreground
    );
}

#[test]
fn panic_during_recording_reports_a_lost_file_idles_the_published_state_and_drops_the_hold() {
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    shared.publish(
        Vec::new(),
        VideoFacts {
            recording_state: RecordingState::Recording,
            ..VideoFacts::default()
        },
        VideoCommandWatermark::NOTHING_PROCESSED,
    );
    shared.publish_preview_hold(true);
    assert_eq!(shared.published_recording_state(), RecordingState::Recording);
    let _ = shared.take_updates(screen);

    shared.mark_panicked(RecordingAtPanic::NotActiveOrUnknown);

    let update = shared.take_updates(screen);
    assert_eq!(update.events[0], VideoRecorderEvent::ControlLost);
    assert!(
        matches!(
            &update.events[1],
            VideoRecorderEvent::RecordingEnded {
                cause: RecordingEndCause::ControlLost,
                result: RecordingEndResult::Lost { .. },
            }
        ),
        "{:?}",
        update.events
    );
    assert_eq!(
        shared.published_recording_state(),
        RecordingState::Idle,
        "порядок паузы не должен ждать файл, который уже никто не допишет"
    );
    assert_eq!(
        update.snapshot.map(|snapshot| snapshot.facts.recording_state),
        Some(RecordingState::Idle)
    );
    assert_eq!(shared.preview_hold(), PreviewHold::Released);
}

#[test]
fn panic_in_the_iteration_that_started_the_recording_is_still_reported_when_the_recorder_says_so() {
    // Снимок службы ещё «Idle» (запись началась в той же итерации), но рекордер знает, что запись шла.
    let shared = ControlShared::new(VideoPortContext::default());
    let screen = shared.attach_screen();
    shared.mark_panicked(RecordingAtPanic::Active);
    let events = shared.take_updates(screen).events;
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(matches!(events[1], VideoRecorderEvent::RecordingEnded { .. }));
}
