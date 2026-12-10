//! Сквозные тесты контракта W1 «экран ↔ рекордер» на продуктовом асинхронном пути: экран → порт → поток
//! службы → `ProductVideoRecorder` → фейки платформы. Каждый тест проверяет наблюдаемый итог (плашка с
//! причиной, состояние затвора, сохранённый файл, число опросов носителя), а не факт вызова.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use camera_contract::zoom::VideoLensLockPolicy;
use camera_screen::modes::CaptureMode;
use camera_screen::{KeyPhase, ScreenAction, VideoAlert};
use fasticamera::camera_screen_source::ShutterActivity;
use fasticamera::video_control::{AppPresence, VideoControlHealth, VideoControlShutdown, VideoControlTiming};
use settings_contract::{LockCameraSetting, SettingChange};
use shell_contract::saf_storage::{SafDirectoryProbe, SafStorageService};
use video_contract::{AssistantOverlayToggle, StorageDestination, UriRef, VideoAssistantFlags};

use super::fakes::SpaceAnswer;
use super::screen_stand::{ScreenStand, StandOptions};
use super::storage_fakes::{FakeSafStorageService, TEST_USB_TREE_URI};

const GIB: u64 = 1024 * 1024 * 1024;

fn usb_destination() -> StorageDestination {
    StorageDestination::UsbOtgSaf(UriRef::try_from(TEST_USB_TREE_URI.to_owned()).expect("uri"))
}

fn usb_ready() -> SafDirectoryProbe {
    SafDirectoryProbe::Ready {
        label: "SanDisk".to_owned(),
        is_removable_usb: true,
        free_bytes: 20 * GIB,
        total_bytes: 64 * GIB,
    }
}

fn usb_detached() -> SafDirectoryProbe {
    SafDirectoryProbe::VolumeDisconnected {
        reason: "USB detached".to_owned(),
    }
}

fn usb_stand(saf: &Arc<FakeSafStorageService>) -> ScreenStand {
    ScreenStand::start(StandOptions {
        storage: usb_destination(),
        saf: Some(Arc::clone(saf) as Arc<dyn SafStorageService>),
        timing: VideoControlTiming {
            recording_poll: Duration::from_millis(10),
            // Короткая перепроверка USB, чтобы «вставили флешку обратно» не ждало продуктовые 5 с.
            storage_recheck: Duration::from_millis(50),
            ..VideoControlTiming::default()
        },
        ..StandOptions::default()
    })
}

fn enter_video(stand: &mut ScreenStand) {
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
}

fn tap_shutter(stand: &mut ScreenStand) {
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
}

fn count_events(stand: &ScreenStand, event: &str) -> usize {
    stand.platform.events().iter().filter(|e| *e == event).count()
}

fn wait_recording(stand: &mut ScreenStand, what: &str) {
    stand.pump_until(what, |s| {
        s.report().state.video_recorder_recording && s.report().state.shutter_activity == ShutterActivity::Recording
    });
}

fn wait_idle_with_banner(stand: &mut ScreenStand, what: &str) -> (u64, VideoAlert) {
    stand.pump_until(what, |s| {
        s.report().state.shutter_activity == ShutterActivity::Idle && s.banner().is_some()
    });
    stand.banner().expect("плашка видео")
}

#[test]
fn refused_usb_start_names_usb_then_replug_and_dcim_switch_record() {
    let saf = Arc::new(FakeSafStorageService::new(usb_ready()));
    let mut stand = usb_stand(&saf);
    enter_video(&mut stand);
    stand.pump_until("фоновая проверка USB: готов", |s| {
        !s.report().state.video_storage_unavailable && saf.inspect_calls.load(Ordering::SeqCst) > 0
    });

    // USB выдернули после проверки: экран ещё считает носитель готовым, отказывает проверка при старте.
    saf.set_probe(usb_detached());
    tap_shutter(&mut stand);
    let (_, alert) = wait_idle_with_banner(&mut stand, "отказ старта на USB");
    assert_eq!(
        alert,
        VideoAlert::UsbStorageMissing,
        "плашка называет USB, а не «сбой записи»"
    );
    assert_eq!(count_events(&stand, "encoder:open"), 0, "кодер не открывался");
    // Отказ не «залипает»: служба перепроверила носитель и показывает USB OFF.
    stand.pump_until("бейдж USB OFF после отказа", |s| {
        s.report().state.video_storage_unavailable
    });

    // Вставили USB обратно — следующая проверка видит его, следующий старт пишет.
    saf.set_probe(usb_ready());
    stand.pump_until("перепроверка видит USB", |s| {
        !s.report().state.video_storage_unavailable
    });
    tap_shutter(&mut stand);
    wait_recording(&mut stand, "запись #1 подтверждена");
    tap_shutter(&mut stand);
    stand.pump_until("файл на USB сохранён", |s| {
        s.journal.snapshot().0.len() == 1
    });

    // Переключились на DCIM при выдернутом USB — тоже пишет (никакой блокировки до перезапуска приложения).
    saf.set_probe(usb_detached());
    let dcim_probes = stand.platform.space_queries();
    stand.store.apply(SettingChange::VideoStorageDestination(
        StorageDestination::DefaultMediaStore,
    ));
    stand.pump_until("смена носителя — опрос DCIM", |s| {
        s.platform.space_queries() > dcim_probes && !s.report().state.video_storage_unavailable
    });
    tap_shutter(&mut stand);

    wait_recording(&mut stand, "запись #2 подтверждена");
    tap_shutter(&mut stand);
    stand.pump_until("файл в DCIM сохранён", |s| {
        s.journal.snapshot().0.len() == 2
    });
}

#[test]
fn two_identical_start_failures_raise_two_banners_and_dcim_error_is_not_custom_folder() {
    let mut stand = ScreenStand::start(StandOptions::default());
    stand.platform.set_space_answer(SpaceAnswer::PlatformError);
    enter_video(&mut stand);
    stand.ui_frames(10);
    assert!(
        !stand.report().state.video_storage_unavailable,
        "сбой опроса DCIM — «неизвестно», а не «нет папки» (NO DIR)"
    );

    let mut numbers = Vec::new();
    for attempt in 0..2 {
        let before = stand.banner().map(|(number, _)| number);
        tap_shutter(&mut stand);
        stand.pump_until("новая плашка отказа", |s| {
            s.banner().map(|(n, _)| n) != before
        });
        let (number, alert) = wait_idle_with_banner(&mut stand, "затвор вернулся в покой");
        assert_eq!(alert, VideoAlert::StorageCheckFailed, "попытка {attempt}");
        assert!(
            !stand.report().state.video_recorder_recording,
            "запись не идёт — таймеру нечего считать"
        );
        numbers.push(number);
    }
    assert!(
        numbers[1] > numbers[0],
        "второй одинаковый отказ — вторая плашка: {numbers:?}"
    );
    assert_eq!(count_events(&stand, "encoder:open"), 0);
    assert_eq!(
        stand.report().effects.video.refused,
        2,
        "счётчик — по настоящим исходам"
    );
}

#[test]
fn stop_submitted_while_worker_is_busy_is_not_lost() {
    let mut stand = ScreenStand::start(StandOptions::default());
    enter_video(&mut stand);
    stand.pump_until("DCIM проверен", |s| s.platform.space_queries() > 0);
    stand.ui_frames(5);

    // Поток службы застревает в проверке места при старте.
    stand.platform.close_space_gate();
    let queries = stand.platform.space_queries();
    tap_shutter(&mut stand);
    stand.pump_until("служба занята стартом", |s| {
        s.platform.space_queries() > queries
    });
    // Стоп и ещё пачка команд, пока служба занята (прежняя очередь на 16 мест теряла бы их).
    tap_shutter(&mut stand);
    for round in 0..20 {
        let toggle = if round % 2 == 0 {
            AssistantOverlayToggle::On
        } else {
            AssistantOverlayToggle::Off
        };
        stand.send_action(ScreenAction::VideoAssistantOverlaysChanged(VideoAssistantFlags {
            focus_peaking: toggle,
            ..VideoAssistantFlags::default()
        }));
    }
    stand.platform.open_space_gate();

    stand.pump_until("старт и стоп исполнены по порядку", |s| {
        s.journal.snapshot().0.len() == 1
    });
    assert_eq!(
        count_events(&stand, "encoder:finish"),
        1,
        "стоп не потерян: файл финализирован"
    );
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
}

#[test]
fn usb_pulled_mid_recording_auto_stops_with_reason_banner_and_saves_file() {
    let saf = Arc::new(FakeSafStorageService::new(usb_ready()));
    let mut stand = usb_stand(&saf);
    enter_video(&mut stand);
    stand.pump_until("USB проверен", |_| saf.inspect_calls.load(Ordering::SeqCst) > 0);
    tap_shutter(&mut stand);
    wait_recording(&mut stand, "запись #3 подтверждена");

    stand.platform.set_space_answer(SpaceAnswer::UsbDetached);
    // Опрос места во время записи идёт раз в секунду по часам записи.
    stand.clock.advance_ms(1_100);
    let (_, alert) = wait_idle_with_banner(&mut stand, "автостоп по USB");
    assert_eq!(alert, VideoAlert::StoppedUsbDisconnected);
    assert_eq!(count_events(&stand, "encoder:finish"), 1, "файл финализирован штатно");
    assert_eq!(stand.journal.snapshot().0.len(), 1);
    assert_eq!(stand.report().effects.video.automatic_stops, 1);
}

#[test]
fn screen_reinstall_keeps_the_same_recording_and_shutdown_saves_it() {
    let mut stand = ScreenStand::start(StandOptions::default());
    stand.store.apply(SettingChange::VideoLockCamera(LockCameraSetting::On));
    enter_video(&mut stand);
    tap_shutter(&mut stand);
    wait_recording(&mut stand, "запись #4 подтверждена");
    stand
        .handle
        .wait_until_status(super::screen_stand::WAIT, |s| {
            s.lens.video_lens_lock == VideoLensLockPolicy::LockRearLens
        })
        .expect("на время записи задний объектив заблокирован");

    stand.reinstall_screen();
    stand.pump_until("свежий экран подхватил запись", |s| {
        s.report().state.shutter_activity == ShutterActivity::Recording
    });
    assert_eq!(count_events(&stand, "encoder:open"), 1, "второго рекордера нет");
    assert_eq!(count_events(&stand, "encoder:abort"), 0, "запись не оборвана");

    assert_eq!(stand.shutdown_video(), VideoControlShutdown::Finished);
    assert_eq!(
        count_events(&stand, "encoder:finish"),
        1,
        "выключение финализировало файл"
    );
    assert_eq!(count_events(&stand, "encoder:abort"), 0);
    assert_eq!(count_events(&stand, "fg:stop"), 1, "служба переднего плана снята");
    assert_eq!(stand.journal.snapshot().0.len(), 1, "файл сохранён");
    stand
        .handle
        .wait_until_status(super::screen_stand::WAIT, |s| {
            s.lens.video_lens_lock == VideoLensLockPolicy::Unlocked
        })
        .expect("блокировка объектива снята штатным путём остановки");
}

#[test]
fn storage_is_not_probed_in_photo_mode_and_rechecked_only_in_video() {
    let saf = Arc::new(FakeSafStorageService::new(usb_ready()));
    let mut stand = ScreenStand::start(StandOptions {
        storage: usb_destination(),
        saf: Some(Arc::clone(&saf) as Arc<dyn SafStorageService>),
        timing: VideoControlTiming {
            recording_poll: Duration::from_millis(10),
            storage_recheck: Duration::from_millis(20),
            ..VideoControlTiming::default()
        },
        ..StandOptions::default()
    });
    for _ in 0..30 {
        stand.ui_frames(1);
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(
        saf.inspect_calls.load(Ordering::SeqCst),
        0,
        "в PHOTO носитель не опрашивается"
    );

    enter_video(&mut stand);
    stand.pump_until("вход в VIDEO — опрос", |_| {
        saf.inspect_calls.load(Ordering::SeqCst) >= 1
    });
    stand.pump_until("редкая перепроверка USB в VIDEO", |_| {
        saf.inspect_calls.load(Ordering::SeqCst) >= 3
    });

    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Photo));
    stand.ui_frames(3);
    std::thread::sleep(Duration::from_millis(30));
    let after_leaving = saf.inspect_calls.load(Ordering::SeqCst);
    for _ in 0..20 {
        stand.ui_frames(1);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        saf.inspect_calls.load(Ordering::SeqCst),
        after_leaving,
        "после выхода в PHOTO опрос прекращён"
    );
}

#[test]
fn published_storage_facts_name_the_destination_they_checked() {
    // Отключённый USB: служба публикует проверку вместе с местом записи, и экран относит её к текущему USB.
    let saf = Arc::new(FakeSafStorageService::new(SafDirectoryProbe::VolumeDisconnected {
        reason: "том не смонтирован".to_owned(),
    }));
    let mut stand = ScreenStand::start(StandOptions {
        storage: usb_destination(),
        saf: Some(Arc::clone(&saf) as Arc<dyn SafStorageService>),
        ..StandOptions::default()
    });
    assert!(
        !stand.report().state.video_storage_unavailable,
        "до проверки носитель не известен"
    );
    enter_video(&mut stand);
    stand.pump_until(
        "проверка USB отнесена к текущему месту записи",
        |s| s.report().state.video_storage_unavailable,
    );
}

#[test]
fn published_recording_state_is_not_idle_until_the_file_is_saved() {
    // Это состояние читает порядок паузы маршрутизатора: камера отпускается только на `Idle`.
    let mut stand = ScreenStand::start(StandOptions::default());
    assert_eq!(
        stand.video_service().recording_state(),
        video_contract::RecordingState::Idle
    );
    enter_video(&mut stand);
    tap_shutter(&mut stand);
    wait_recording(&mut stand, "запись идёт");
    assert_ne!(
        stand.video_service().recording_state(),
        video_contract::RecordingState::Idle,
        "файл пишется"
    );

    tap_shutter(&mut stand);
    stand.pump_until("файл сохранён", |s| s.journal.snapshot().0.len() == 1);
    stand.pump_until("служба опубликовала Idle", |s| {
        s.video_service().recording_state() == video_contract::RecordingState::Idle
    });
}

#[test]
fn below_hard_stop_blocks_start_with_storage_full_banner() {
    let mut stand = ScreenStand::start(StandOptions {
        free_bytes: GIB / 2,
        ..StandOptions::default()
    });
    enter_video(&mut stand);
    stand.pump_until("проверка DCIM", |s| s.platform.space_queries() > 0);
    stand.ui_frames(3);
    tap_shutter(&mut stand);
    let (_, alert) = wait_idle_with_banner(&mut stand, "отказ по месту");
    assert_eq!(alert, VideoAlert::StorageFull);
    assert_eq!(count_events(&stand, "encoder:open"), 0);
}

#[test]
fn worker_panic_surfaces_as_unavailable_and_rejects_commands() {
    let mut stand = ScreenStand::start(StandOptions::default());
    stand.platform.set_space_answer(SpaceAnswer::Panic);
    enter_video(&mut stand);
    let (first, alert) = wait_idle_with_banner(&mut stand, "служба упала");
    assert_eq!(alert, VideoAlert::RecorderUnavailable);
    assert_eq!(stand.video_service().health(), VideoControlHealth::Panicked);
    assert_eq!(stand.report().effects.video.control_lost, 1);

    tap_shutter(&mut stand);
    let (second, alert) = stand.banner().expect("плашка на отклонённый старт");
    assert!(second > first, "отклонённая команда — новая плашка");
    assert_eq!(alert, VideoAlert::RecorderUnavailable);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
    assert!(stand.report().effects.video.submit_rejected >= 1);
}

#[test]
fn start_queued_just_before_app_pause_is_refused_and_works_after_resume() {
    let mut stand = ScreenStand::start(StandOptions::default());
    // Служба застревает в опросе носителя при входе в VIDEO; старт встаёт в очередь за ним.
    stand.platform.close_space_gate();
    enter_video(&mut stand);
    stand.pump_until("служба занята опросом носителя", |s| {
        s.platform.space_queries() > 0
    });
    tap_shutter(&mut stand);
    stand.video_service().set_app_presence(AppPresence::Background);
    stand.platform.open_space_gate();

    let (_, alert) = wait_idle_with_banner(&mut stand, "старт из фона отклонён");
    assert_eq!(
        alert,
        VideoAlert::AppInBackground,
        "видео со свёрнутого экрана не пишется"
    );
    assert_eq!(count_events(&stand, "encoder:open"), 0);

    stand.video_service().set_app_presence(AppPresence::Foreground);
    tap_shutter(&mut stand);
    wait_recording(&mut stand, "после возвращения запись идёт");
    tap_shutter(&mut stand);
    stand.pump_until("файл сохранён", |s| s.journal.snapshot().0.len() == 1);
}

#[test]
fn stale_recording_snapshot_after_pause_tap_does_not_flip_shutter_on_the_real_path() {
    let mut stand = ScreenStand::start(StandOptions::default());
    enter_video(&mut stand);
    tap_shutter(&mut stand);
    wait_recording(&mut stand, "запись идёт");

    // 1. Поток службы застревает в опросе места во время записи (снимок «идёт запись» ещё не опубликован).
    stand.platform.close_space_gate();
    let queries = stand.platform.space_queries();
    stand.clock.advance_ms(1_100);
    stand.pump_until("служба застряла в опросе места", |s| {
        s.platform.space_queries() > queries
    });

    // 2. Пользователь жмёт паузу: затвор оптимистично на паузе, команда в очереди за опросом.
    stand.render.close_pause_gate();
    let pause = stand.pause_center_pt();
    stand.tap(pause);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Paused);

    // 3. Опрос завершается и публикует снимок «идёт запись», снятый ДО паузы; затем служба застревает в паузе.
    let arrivals = stand.render.pause_arrivals();
    stand.platform.open_space_gate();
    stand.pump_until(
        "служба дошла до паузы (устаревший снимок уже опубликован)",
        |s| s.render.pause_arrivals() > arrivals,
    );
    for _ in 0..20 {
        stand.ui_frames(1);
        assert_eq!(
            stand.report().state.shutter_activity,
            ShutterActivity::Paused,
            "устаревший снимок «идёт запись» не возвращает затвор из паузы"
        );
    }

    // 4. Пауза исполнена — свежий снимок подтверждает паузу; стоп сохраняет файл.
    stand.render.open_pause_gate();
    stand.pump_until("рекордер на паузе", |s| {
        !s.report().state.video_recorder_recording
    });
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Paused);
    tap_shutter(&mut stand);
    stand.pump_until("файл сохранён", |s| s.journal.snapshot().0.len() == 1);
}

#[test]
fn quicktake_from_photo_to_detached_usb_names_usb_and_opens_no_encoder() {
    let saf = Arc::new(FakeSafStorageService::new(usb_detached()));
    let mut stand = usb_stand(&saf);
    let at = stand.at_now();
    stand.send_action(ScreenAction::VolumeKey {
        phase: KeyPhase::Repeated,
        at,
    });
    let (_, alert) = wait_idle_with_banner(&mut stand, "отказ QuickTake на USB");
    assert_eq!(alert, VideoAlert::UsbStorageMissing);
    assert_eq!(count_events(&stand, "encoder:open"), 0);
    let at = stand.at_now();
    stand.send_action(ScreenAction::VolumeKey {
        phase: KeyPhase::Released,
        at,
    });
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
}
