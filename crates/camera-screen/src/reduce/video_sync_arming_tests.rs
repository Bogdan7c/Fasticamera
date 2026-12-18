//! Сверка взвода превью видео на стороне экрана (D1, пакет P2): одна команда на изменение желаемого, запись
//! запирает спецификацию, выход из `VIDEO` снимает взвод, без снимка настроек — тишина.

use video_contract::{
    RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability, StorageDestination, VideoAssistantFlags,
    VideoFps,
};

use crate::action::ScreenAction;
use crate::effect::{Effect, VideoScreenIntent};
use crate::modes::CaptureMode;
use crate::test_support::{Screen, at_ms, settings_facts};
use crate::video::{
    CheckedStorage, PreviewArmCause, PreviewArmWish, VideoCommandId, VideoCommandKind, VideoCommandOutcome,
    VideoCommandProblem, VideoCommandSubmission, VideoFacts, VideoRecorderEvent, VideoRecorderUpdate,
};

fn arming_intents(effects: &[Effect]) -> Vec<VideoScreenIntent> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Video(intent @ (VideoScreenIntent::ArmPreview(_) | VideoScreenIntent::DisarmPreview)) => {
                Some(intent.clone())
            }
            _ => None,
        })
        .collect()
}

fn storage_ready() -> VideoFacts {
    VideoFacts {
        recording_state: RecordingState::Idle,
        recorded_duration_us: 0,
        storage: Some(CheckedStorage {
            destination: StorageDestination::DefaultMediaStore,
            availability: StorageAvailability::Ready {
                free_bytes: 16 * 1024 * 1024 * 1024,
                total_bytes: 64 * 1024 * 1024 * 1024,
                label: "Internal".into(),
                is_removable_usb: false,
            },
        }),
        space_estimate: Some(RecordingSpaceEstimate {
            free_bytes: 16 * 1024 * 1024 * 1024,
            reserve_bytes: 1024 * 1024 * 1024,
            total_bitrate_bps: 50_000_000,
            remaining_seconds: 2400,
            status: SpaceStatus::Ok,
        }),
        video_still_in_flight: false,
        assistant_overlays: VideoAssistantFlags::default(),
        active_torch: None,
        ..VideoFacts::default()
    }
}

/// Экран с живой камерой и снимком настроек (желаемое известно).
fn screen_with_settings() -> Screen {
    let mut screen = Screen::ready();
    let first = screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps60));
    // Свежий экран заявляет своё желаемое: в PHOTO — снятие (служба не держит взвод прежнего экрана).
    assert_eq!(arming_intents(&first.effects), vec![VideoScreenIntent::DisarmPreview]);
    let again = screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps60));
    assert!(arming_intents(&again.effects).is_empty(), "заявлено один раз");
    screen
}

#[test]
fn entering_video_asks_for_one_arm_and_repeated_actions_ask_nothing_more() {
    let mut screen = screen_with_settings();
    let entered = screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(
        arming_intents(&entered.effects),
        vec![VideoScreenIntent::ArmPreview(PreviewArmCause::EnteredVideo)]
    );
    assert!(matches!(
        screen.state.video.preview_arming.requested(),
        Some(PreviewArmWish::Armed(_))
    ));
    for frame in 1..=5 {
        let tick = screen.step(ScreenAction::Tick(at_ms(frame * 16)));
        assert!(
            arming_intents(&tick.effects).is_empty(),
            "тик {frame} не шлёт повторный взвод"
        );
    }
}

#[test]
fn without_a_settings_snapshot_the_screen_does_not_arm_under_factory_defaults() {
    let mut screen = Screen::ready();
    let entered = screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert!(arming_intents(&entered.effects).is_empty());
    // Снимок пришёл — теперь желаемое известно, и взвод уходит ровно один раз.
    let snapshot = screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps30));
    assert_eq!(
        arming_intents(&snapshot.effects),
        vec![VideoScreenIntent::ArmPreview(PreviewArmCause::EnteredVideo)]
    );
}

#[test]
fn a_setting_snapshot_change_while_idle_rearms_and_leaving_video_disarms() {
    let mut screen = screen_with_settings();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    let changed = screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps24));
    assert_eq!(
        arming_intents(&changed.effects),
        vec![VideoScreenIntent::ArmPreview(PreviewArmCause::SettingsChanged)]
    );
    // Изменение, не влияющее на файл (битрейт), взвод не трогает.
    let unrelated = screen.step(settings_facts(|s| {
        s.video.fps = VideoFps::Fps24;
        s.video.bitrate_preset = video_contract::BitratePreset::High;
    }));
    assert!(arming_intents(&unrelated.effects).is_empty());

    let left = screen.step(ScreenAction::ModeSelected(CaptureMode::Photo));
    assert_eq!(arming_intents(&left.effects), vec![VideoScreenIntent::DisarmPreview]);
    assert_eq!(
        screen.state.video.preview_arming.requested(),
        Some(PreviewArmWish::Disarmed)
    );
}

#[test]
fn recording_locks_the_spec_and_the_change_goes_out_right_after_stop() {
    let mut screen = screen_with_settings();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFactsChanged(storage_ready()));
    let start = screen.step(ScreenAction::ShutterTapped { at: at_ms(100) });
    assert!(
        start
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Video(VideoScreenIntent::StartRecording(_))))
    );
    // Старт получил номер и подтверждение рекордера (иначе экран ждёт старта и спецификация заперта и так).
    let start_id = VideoCommandId::from_raw(1);
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Submitted { id: start_id },
    });
    screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id: start_id,
            kind: VideoCommandKind::StartRecording,
            outcome: VideoCommandOutcome::Accepted,
        }],
        snapshot: None,
    }));

    let during = screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps30));
    assert!(
        arming_intents(&during.effects).is_empty(),
        "во время записи взвод заперт"
    );

    let stop = screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });
    let intents: Vec<_> = stop
        .effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Video(intent) => Some(intent.clone()),
            _ => None,
        })
        .collect();
    assert!(
        matches!(intents.first(), Some(VideoScreenIntent::StopRecording(_))),
        "{intents:?}"
    );
    assert_eq!(
        intents.last(),
        Some(&VideoScreenIntent::ArmPreview(PreviewArmCause::RecordingFinished)),
        "перевзвод — сразу после стопа, той же порцией эффектов"
    );
}

#[test]
fn rotating_the_phone_in_video_never_touches_the_arming_but_a_real_setting_change_still_rearms_once() {
    use shell_contract::orientation::DeviceOrientation;
    let mut screen = screen_with_settings();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    let key_before = screen.state.video.preview_arming.requested();
    assert!(
        matches!(key_before, Some(PreviewArmWish::Armed(_))),
        "после входа в VIDEO взвод заявлен: {key_before:?}"
    );

    // Все четыре ориентации, несколько поворотов подряд (в том числе обратно в исходную): ни одной команды взвода.
    let rotations = [
        DeviceOrientation::LandscapeLeft,
        DeviceOrientation::PortraitUpsideDown,
        DeviceOrientation::LandscapeRight,
        DeviceOrientation::Portrait,
        DeviceOrientation::LandscapeLeft,
    ];
    for orientation in rotations {
        let rotated = screen.step(ScreenAction::DeviceOrientationChanged(orientation));
        assert!(
            arming_intents(&rotated.effects).is_empty(),
            "поворот в {orientation:?} не должен ни взводить, ни снимать превью: {:?}",
            rotated.effects
        );
        assert_eq!(
            screen.state.video.preview_arming.requested(),
            key_before,
            "ключ взвода не меняется от поворота ({orientation:?})"
        );
    }

    // Контроль: тест не проходит «потому что команд нет вообще» — реальная правка настройки перевзводит ровно раз.
    let changed = screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps24));
    assert_eq!(
        arming_intents(&changed.effects),
        vec![VideoScreenIntent::ArmPreview(PreviewArmCause::SettingsChanged)]
    );
    // ...и поворот после этого снова тих.
    let after = screen.step(ScreenAction::DeviceOrientationChanged(
        DeviceOrientation::LandscapeRight,
    ));
    assert!(arming_intents(&after.effects).is_empty());
}

#[test]
fn a_failed_arm_is_counted_without_a_banner_and_not_retried_by_itself() {
    let mut screen = screen_with_settings();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    let id = VideoCommandId::from_raw(4);
    screen.step(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::ArmPreview,
        submission: VideoCommandSubmission::Submitted { id },
    });
    assert!(screen.state.video.preview_arming.is_awaiting());
    let failed = screen.step(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id,
            kind: VideoCommandKind::ArmPreview,
            outcome: VideoCommandOutcome::Failed(VideoCommandProblem::PreviewArmFailed {
                detail: "камера не идёт потоком".to_owned(),
            }),
        }],
        snapshot: None,
    }));
    assert!(!screen.state.video.preview_arming.is_awaiting());
    assert_eq!(screen.state.video.preview_arming.failures(), 1);
    assert!(screen.state.look.banner().is_none(), "баннера нет: экран не пишет");
    assert!(
        arming_intents(&failed.effects).is_empty(),
        "повтора нет без изменения желаемого"
    );
}
