//! Пауза превью ради раздачи сцен в редьюсере (FR106): пожелание камеры как функция ВСЕХ причин, три «занятых»
//! положения (съёмка, отсчёт, запись и её дописывание), охрана затвора и путь в настройки под паузой.

use settings_contract::PausePreviewSwitch;
use video_contract::{RecordingState, StorageAvailability, StorageDestination, VideoStopReason};

use crate::action::{KeyPhase, ScreenAction};
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, Rejection};
use crate::settings::TimerSetting;
use crate::settings_view::{CameraActivityWish, SceneSharingSwitch, SettingsPage};
use crate::shutter::{ShotRequestId, ShutterState};
use crate::test_support::{Screen, at_ms};
use crate::tools::{ToolId, ToolOption};
use crate::video::{
    CheckedStorage, VideoCommandId, VideoCommandKind, VideoCommandOutcome, VideoCommandSubmission,
    VideoCommandWatermark, VideoFacts, VideoFactsSnapshot, VideoRecorderEvent, VideoRecorderUpdate,
    VideoSnapshotSequence,
};

fn sharing(switch: SceneSharingSwitch) -> ScreenAction {
    ScreenAction::SceneSharingSwitchRestored(switch)
}

fn pause_fact(switch: PausePreviewSwitch) -> ScreenAction {
    ScreenAction::PausePreviewFactChanged(switch)
}

/// Экран, где раздача включена и тумблер «Pause Preview» действует: камера свободна, ждёт паузы.
fn screen_asked_to_pause() -> Screen {
    let mut screen = Screen::ready();
    screen.step(sharing(SceneSharingSwitch::On));
    screen.step(pause_fact(PausePreviewSwitch::On));
    screen
}

fn wish(screen: &Screen) -> CameraActivityWish {
    screen.state.camera_activity_wish()
}

fn open_settings_page(screen: &mut Screen) {
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    let opened = screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    assert_eq!(opened.outcome, ActionOutcome::Applied);
}

fn close_settings_page(screen: &mut Screen) {
    while screen.state.is_settings_page_open() {
        screen.step(ScreenAction::SettingsBackRequested);
    }
}

fn select_timer(screen: &mut Screen, timer: TimerSetting) {
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Timer));
    screen.step(ScreenAction::SubmenuOptionSelected(ToolOption::Timer(timer)));
    screen.step(ScreenAction::ControlsMenuCloseRequested);
}

fn video_facts(recording_state: RecordingState) -> VideoFacts {
    VideoFacts {
        recording_state,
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

// ---------------------------------------------------------------- причины паузы

#[test]
fn the_pause_needs_the_sharing_intent_and_the_effective_switch_together() {
    // Пока приложение не сообщило факт о тумблере, пауза не просится даже при включённой раздаче.
    let mut screen = Screen::ready();
    screen.step(sharing(SceneSharingSwitch::On));
    assert_eq!(wish(&screen), CameraActivityWish::Live, "факта о тумблере нет");

    screen.step(pause_fact(PausePreviewSwitch::On));
    assert_eq!(wish(&screen), CameraActivityWish::PausedForSharing);
    assert!(screen.state.is_preview_paused_for_sharing());

    // Тумблер выключили (факт приложения) — раздача идёт, а камера живая.
    screen.step(pause_fact(PausePreviewSwitch::Off));
    assert_eq!(wish(&screen), CameraActivityWish::Live);

    // Тумблер включён, раздача выключена — тоже живая: пауза ради раздачи без раздачи не нужна.
    let mut only_switch = Screen::ready();
    only_switch.step(pause_fact(PausePreviewSwitch::On));
    assert_eq!(wish(&only_switch), CameraActivityWish::Live);
    assert!(!only_switch.state.is_preview_paused_for_sharing());
}

#[test]
fn the_pause_follows_the_sharing_intent_not_the_server_status() {
    let mut screen = screen_asked_to_pause();
    for status in [
        crate::settings_view::SceneSharingStatus::Starting,
        crate::settings_view::SceneSharingStatus::NoNetwork,
        crate::settings_view::SceneSharingStatus::Failed,
    ] {
        screen.step(ScreenAction::SceneSharingStatusChanged(status.clone()));
        assert_eq!(wish(&screen), CameraActivityWish::PausedForSharing, "статус {status:?}");
    }
}

#[test]
fn removing_one_reason_never_lifts_the_other() {
    let mut screen = screen_asked_to_pause();
    open_settings_page(&mut screen);
    assert_eq!(
        wish(&screen),
        CameraActivityWish::PausedForSettings,
        "страница перекрывает раздачу"
    );
    assert!(
        !screen.state.is_preview_paused_for_sharing(),
        "под страницей надпись и вид затвора не меняются"
    );

    // Закрыли страницу под включённой раздачей: пауза остаётся, причина другая.
    close_settings_page(&mut screen);
    assert_eq!(wish(&screen), CameraActivityWish::PausedForSharing);

    // Выключили раздачу под открытой страницей: пауза остаётся по причине страницы.
    open_settings_page(&mut screen);
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    let tapped = screen.step(ScreenAction::SceneSharingTapped);
    assert_eq!(
        tapped.outcome,
        ActionOutcome::Applied,
        "тумблер раздачи на странице Debug нажимается"
    );
    assert_eq!(wish(&screen), CameraActivityWish::PausedForSettings);
    close_settings_page(&mut screen);
    assert_eq!(wish(&screen), CameraActivityWish::Live, "причин не осталось");
}

#[test]
fn the_menu_and_the_way_into_settings_stay_open_under_the_pause() {
    let mut screen = screen_asked_to_pause();

    let menu = screen.step(ScreenAction::ControlsMenuOpenRequested);
    assert_eq!(menu.outcome, ActionOutcome::Applied, "меню открывается под паузой");
    assert_eq!(wish(&screen), CameraActivityWish::PausedForSharing);

    let settings = screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    assert_eq!(
        settings.outcome,
        ActionOutcome::Applied,
        "путь в настройки открыт: раздачу можно выключить"
    );
    assert_eq!(screen.state.settings_view().route().current(), Some(SettingsPage::Main));
}

// ---------------------------------------------------------------- охрана затвора

#[test]
fn the_shutter_volume_keys_and_quicktake_are_rejected_under_the_pause_and_start_nothing() {
    let mut screen = screen_asked_to_pause();
    let attempts = [
        ScreenAction::ShutterTapped { at: at_ms(1_000) },
        ScreenAction::VolumeKey {
            phase: KeyPhase::Pressed,
            at: at_ms(1_100),
        },
        ScreenAction::QuickTakeBegan { at: at_ms(1_200) },
    ];
    for action in attempts {
        let transition = screen.step(action.clone());
        assert_eq!(
            transition.outcome,
            ActionOutcome::Rejected(Rejection::PreviewPausedForSharing),
            "{action:?}"
        );
        assert!(transition.effects.is_empty(), "{action:?}: ни снимка, ни записи");
    }
    assert_eq!(screen.state.shutter(), ShutterState::Idle);
    assert_eq!(
        screen.state.rejections().get(Rejection::PreviewPausedForSharing),
        3,
        "каждый отказ сосчитан"
    );
}

#[test]
fn the_shutter_works_again_when_sharing_or_the_switch_goes_off() {
    for lift in [sharing(SceneSharingSwitch::Off), pause_fact(PausePreviewSwitch::Off)] {
        let mut screen = screen_asked_to_pause();
        screen.step(lift.clone());
        let tap = screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });
        assert_eq!(tap.outcome, ActionOutcome::Applied, "после {lift:?}");
        assert!(
            matches!(screen.state.shutter(), ShutterState::Capturing { .. }),
            "снимок запрошен: {lift:?}"
        );
    }
}

// ---------------------------------------------------------------- камера занята: паузу не ставим

#[test]
fn a_shot_in_flight_keeps_the_camera_live_and_the_pause_comes_after_the_frames_are_captured() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(matches!(screen.state.shutter(), ShutterState::Capturing { .. }));

    screen.step(sharing(SceneSharingSwitch::On));
    screen.step(pause_fact(PausePreviewSwitch::On));
    assert_eq!(wish(&screen), CameraActivityWish::Live, "кадры ещё не захвачены");
    assert!(!screen.state.is_preview_paused_for_sharing());
    let second = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_050) });
    assert_eq!(
        second.outcome,
        ActionOutcome::Rejected(Rejection::ShutterBusy),
        "занятость отвечает сама, охрана паузы её не подменяет"
    );

    screen.step(ScreenAction::CaptureSecured {
        request: ShotRequestId(1),
    });
    assert_eq!(
        wish(&screen),
        CameraActivityWish::PausedForSharing,
        "кадры захвачены — пауза встала"
    );
}

#[test]
fn a_countdown_keeps_the_camera_live_so_it_can_be_cancelled_and_the_pause_follows_the_cancel() {
    let mut screen = Screen::ready();
    select_timer(&mut screen, TimerSetting::Seconds3);
    screen.step(ScreenAction::ShutterTapped { at: at_ms(10_000) });
    assert!(matches!(screen.state.shutter(), ShutterState::Countdown { .. }));

    screen.step(sharing(SceneSharingSwitch::On));
    screen.step(pause_fact(PausePreviewSwitch::On));
    assert_eq!(wish(&screen), CameraActivityWish::Live, "идёт обратный отсчёт");

    let cancel = screen.step(ScreenAction::ShutterTapped { at: at_ms(11_000) });
    assert_eq!(
        cancel.outcome,
        ActionOutcome::Applied,
        "отмену таймера охрана не глотает"
    );
    assert_eq!(screen.state.shutter(), ShutterState::Idle);
    assert_eq!(wish(&screen), CameraActivityWish::PausedForSharing);
}

#[test]
fn every_unfinished_recorder_state_keeps_the_camera_live() {
    let cases = [
        (RecordingState::Recording, true),
        (RecordingState::Paused, true),
        // Затвор уходит в `Idle` РАНЬШЕ службы: пока файл дописывается, камеру останавливать нельзя.
        (RecordingState::Stopping, true),
        (RecordingState::Idle, false),
        (RecordingState::Failed(VideoStopReason::UserStopped), false),
    ];
    for (state, keeps_live) in cases {
        let mut screen = screen_asked_to_pause();
        screen.step(ScreenAction::VideoFactsChanged(video_facts(state.clone())));
        let expected = if keeps_live {
            CameraActivityWish::Live
        } else {
            CameraActivityWish::PausedForSharing
        };
        assert_eq!(wish(&screen), expected, "состояние записи {state:?}");
    }

    // Служба сказала «Idle» после дописывания — пауза встаёт сама.
    let mut screen = screen_asked_to_pause();
    screen.step(ScreenAction::VideoFactsChanged(video_facts(RecordingState::Stopping)));
    assert_eq!(wish(&screen), CameraActivityWish::Live);
    screen.step(ScreenAction::VideoFactsChanged(video_facts(RecordingState::Idle)));
    assert_eq!(wish(&screen), CameraActivityWish::PausedForSharing);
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

/// Снимок службы записи: состояние `state`, команды обработаны до номера `through`.
fn recorder_update(
    sequence: u64,
    through: u64,
    state: RecordingState,
    accepted: &[(u64, VideoCommandKind)],
) -> ScreenAction {
    ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: accepted
            .iter()
            .map(|(raw, kind)| VideoRecorderEvent::CommandFinished {
                id: id(*raw),
                kind: *kind,
                outcome: VideoCommandOutcome::Accepted,
            })
            .collect(),
        snapshot: Some(VideoFactsSnapshot {
            sequence: VideoSnapshotSequence::from_raw(sequence),
            processed_through: VideoCommandWatermark::through(id(through)),
            facts: video_facts(state),
        }),
    })
}

#[test]
fn a_recording_stays_live_through_stop_and_finishing_and_only_then_the_pause_stands() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    screen.step(ScreenAction::VideoFactsChanged(video_facts(RecordingState::Idle)));
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    submitted(&mut screen, VideoCommandKind::StartRecording, 1);
    screen.step(recorder_update(
        1,
        1,
        RecordingState::Recording,
        &[(1, VideoCommandKind::StartRecording)],
    ));
    assert!(screen.state.shutter().is_video_active(), "запись идёт");

    screen.step(sharing(SceneSharingSwitch::On));
    screen.step(pause_fact(PausePreviewSwitch::On));
    assert_eq!(wish(&screen), CameraActivityWish::Live, "идёт запись");

    // Стоп: затвор свободен СРАЗУ, а служба ещё дописывает файл — именно здесь пауза оборвала бы финализацию.
    let stop = screen.step(ScreenAction::ShutterTapped { at: at_ms(2_000) });
    assert_eq!(stop.outcome, ActionOutcome::Applied, "«стоп» охрана не глотает");
    submitted(&mut screen, VideoCommandKind::StopRecording, 2);
    assert_eq!(
        screen.state.shutter(),
        ShutterState::Idle,
        "затвор свободен раньше службы"
    );
    assert_eq!(wish(&screen), CameraActivityWish::Live, "служба ещё пишет");
    screen.step(recorder_update(
        2,
        2,
        RecordingState::Stopping,
        &[(2, VideoCommandKind::StopRecording)],
    ));
    assert_eq!(screen.state.shutter(), ShutterState::Idle);
    assert_eq!(wish(&screen), CameraActivityWish::Live, "файл дописывается");

    screen.step(recorder_update(3, 2, RecordingState::Idle, &[]));
    assert_eq!(
        wish(&screen),
        CameraActivityWish::PausedForSharing,
        "служба закончила: пауза встала сама"
    );
}
