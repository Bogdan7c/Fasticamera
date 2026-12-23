//! RAW-сцена на сквозном стенде «экран камеры → служба видео → драйвер → служба сцены» (sim-04, пакет P7a).
//!
//! Путь тот же, что на телефоне: тап по затвору → экран → `EffectExecutor` → поток службы видео → драйвер → служба сцены →
//! настоящий рекордер сцены на накопителе. Подставные только камера (кадры с известными байтами), связь с рендером,
//! датчики, микрофон и платформа видео. Тумблер «RAW Scene» включается настройкой, как у человека.

use camera_contract::ids::LensFacing;
use camera_contract::stream::TargetFrameRate;
use camera_contract::zoom::StandbyPolicy;
use camera_screen::modes::CaptureMode;
use camera_screen::{ScreenAction, VideoAlert};
use fasticamera::camera_screen_source::{ModeKind, ShutterActivity};
use fasticamera::video_control::AppPresence;
use raw_series::scene::{SceneCompletion, SceneEnding, SceneReader, SceneStream, verify_scene};
use render_loop::reference_frames::{ReferenceKey, ReferenceSelection, ReferenceSkip};
use settings_contract::{LockCameraSetting, RawSceneSwitch, ReferenceFramesSwitch, SettingChange};
use shell_contract::clock::MonotonicNanos;
use video_contract::DualCamToggle;

use super::scene_fakes::RenderScript;
use super::scene_parts::{JournalMode, ScenePlatformParts};
use super::screen_stand::{ScreenStand, StandOptions};

/// Стенд в режиме VIDEO с включённым тумблером «RAW Scene».
fn scene_stand(
    label: &str,
    adjust: impl FnOnce(&mut fasticamera::scene_recording::RawSceneSection),
) -> (ScreenStand, ScenePlatformParts) {
    let (parts, service) = ScenePlatformParts::assemble(label, JournalMode::EnabledByRawSceneToggle, adjust);
    let mut stand = ScreenStand::start(StandOptions {
        scene_service: Some(service),
        ..StandOptions::default()
    });
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(stand.report().state.mode, ModeKind::Video);
    stand.store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On));
    stand.ui_frames(4);
    (stand, parts)
}

fn no_encoder_events(stand: &ScreenStand) -> bool {
    stand
        .platform
        .events()
        .iter()
        .all(|event| !event.starts_with("encoder:"))
}

#[test]
fn shutter_tap_records_a_scene_not_a_video_and_stop_closes_it_whole() {
    let (mut stand, parts) = scene_stand("screen-happy", |_| {});
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);
    stand.pump_until("сцена пошла", |s| s.report().state.video_recorder_recording);
    // Видеокодер и файл видео не трогались: во время сцены запись — это каталог сцены.
    assert!(
        no_encoder_events(&stand),
        "кодер включён во время сцены: {:?}",
        stand.platform.events()
    );
    assert_eq!(parts.scene_directories().len(), 1);

    // Сцена идёт дольше разгона: тест записывает не только начало, но и полезную часть.
    let begun = std::time::Instant::now();
    stand.pump_until("прошёл разгон сцены", |_| {
        begun.elapsed() > std::time::Duration::from_millis(300)
    });
    // Кнопки паузы во время сцены нет (FR92): касание там паузу не включает, сцена идёт дальше.
    let pause = stand.pause_center_pt();
    stand.tap(pause);
    stand.ui_frames(10);
    assert_eq!(
        stand.report().state.shutter_activity,
        ShutterActivity::Recording,
        "касание на месте кнопки паузы сцену на паузу не ставит"
    );

    // Кнопка снимка во время сцены не делает фото (скрыта; а если бы команда дошла — драйвер отказал бы).
    let photo = stand.photo_center_pt();
    stand.tap(photo);
    stand.ui_frames(10);
    assert!(
        stand.still_platform.published.lock().unwrap().is_empty(),
        "фото во время сцены не снято"
    );
    assert_eq!(
        stand.report().state.shutter_activity,
        ShutterActivity::Recording,
        "сцена продолжает идти"
    );

    let after_resume = std::time::Instant::now();
    stand.pump_until("сцена продолжает писать кадры", |_| {
        after_resume.elapsed() > std::time::Duration::from_millis(100)
    });
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
    stand.pump_until("сцена закрыта", |_| {
        SceneReader::open(&parts.scene_directories()[0])
            .is_ok_and(|reader| matches!(reader.completion(), SceneCompletion::Ended { .. }))
    });
    let directory = &parts.scene_directories()[0];
    let reader = SceneReader::open(directory).expect("читается");
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::Stopped
        }
    );
    assert!(
        reader.frame_count(SceneStream::Main).expect("кадры") >= 1,
        "кадры записаны: {:?} {:?}",
        reader.completion(),
        reader.warm_up()
    );
    assert!(verify_scene(directory).expect("проверяется").is_usable());
    assert!(
        stand.journal.snapshot().0.is_empty(),
        "видеофайлов нет: сцена не пишет видео"
    );
    assert!(no_encoder_events(&stand));
    assert!(
        stand.banner().is_none(),
        "стоп человеком баннера не даёт: {:?}",
        stand.banner()
    );
}

#[test]
fn size_limit_ends_the_scene_by_itself_and_the_screen_says_so() {
    // Предел ~0,6 с записи при скорости камеры стенда: сцена кончается сама.
    let (mut stand, parts) = scene_stand("screen-limit", |config| {
        config.recorder.scene_limit_bytes = 300_000;
        config.recorder.segment_limit_bytes = 100_000;
    });
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("плашка о пределе объёма", |s| {
        matches!(s.banner(), Some((_, VideoAlert::RawSceneSizeLimit)))
    });
    assert_eq!(
        stand.report().state.shutter_activity,
        ShutterActivity::Idle,
        "затвор вернулся в покой"
    );
    let directory = &parts.scene_directories()[0];
    let reader = SceneReader::open(directory).expect("читается");
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::SizeLimit
        }
    );
    assert!(verify_scene(directory).expect("проверяется").is_usable());
}

#[test]
fn app_in_background_stops_the_scene_with_its_own_banner() {
    let (mut stand, parts) = scene_stand("screen-background", |_| {});
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("сцена пошла", |s| s.report().state.video_recorder_recording);
    stand.video_service().set_app_presence(AppPresence::Background);
    stand.pump_until("плашка об уходе в фон", |s| {
        matches!(s.banner(), Some((_, VideoAlert::RawSceneAppInBackground)))
    });
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
    let reader = SceneReader::open(&parts.scene_directories()[0]).expect("читается");
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::AppBackgrounded
        }
    );
}

#[test]
fn scene_that_cannot_start_shows_one_banner_leaves_no_video_and_no_directory() {
    let (mut stand, parts) = scene_stand("screen-start-failed", |_| {});
    parts.render.script([RenderScript::Refused("видеопуть не взведён")]);
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("плашка «сцена не началась»", |s| {
        matches!(s.banner(), Some((_, VideoAlert::RawSceneNotStarted)))
    });
    assert_eq!(
        stand.report().state.shutter_activity,
        ShutterActivity::Idle,
        "затвор сброшен"
    );
    assert!(
        parts.scene_directories().is_empty(),
        "каталог несостоявшейся сцены стёрт"
    );
    assert!(no_encoder_events(&stand), "вместо сцены видео не снимается");
    assert!(stand.journal.snapshot().0.is_empty());
    // Следующее нажатие снимает сцену нормально: откат был полным.
    stand.tap(shutter);
    stand.pump_until("вторая попытка пошла", |s| {
        s.report().state.video_recorder_recording
    });
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
}

/// Для движка камеры сцена — такая же запись, как видео (решение владельца 19.12.2026): `Lock Camera` держит задний
/// объектив, пересборка потока посреди сцены запрещена, а после любого конца сцены движок снова свободен.
#[test]
fn the_camera_engine_treats_a_scene_as_a_recording_and_is_released_after_every_end() {
    let (mut stand, parts) = scene_stand("screen-engine-activity", |_| {});
    stand.store.apply(SettingChange::VideoLockCamera(LockCameraSetting::On));
    stand.ui_frames(4);
    let shutter = stand.shutter_center_pt();
    let wait = std::time::Duration::from_secs(5);
    let locked = |stand: &ScreenStand| stand.handle.status().lens.rear_lens_locked;
    assert!(!locked(&stand), "до сцены объектив свободен");

    stand.tap(shutter);
    stand.pump_until("сцена пошла", |s| s.report().state.video_recorder_recording);
    stand
        .handle
        .wait_until_status(wait, |status| status.lens.rear_lens_locked)
        .expect("Lock Camera действует и в сцене");
    let thirty = TargetFrameRate::new(30).expect("30 к/с");
    assert_eq!(
        stand.handle.status().lens.standby_policy,
        StandbyPolicy::UpToFrameRate(thirty),
        "в сцене соседняя камера греется только до 30 к/с"
    );
    let restarts_before = stand.handle.status().counters.stream_restarts;
    stand.handle.restart_stream().expect("команда принята очередью");
    stand.tap(shutter);
    stand
        .handle
        .wait_until_status(wait, |status| {
            !status.lens.rear_lens_locked && status.lens.standby_policy == StandbyPolicy::Unrestricted
        })
        .expect("после стопа объектив свободен, соседнюю камеру снова можно греть");
    assert_eq!(
        stand.handle.status().counters.stream_restarts,
        restarts_before,
        "поток посреди сцены не пересобирался"
    );

    // Отказ старта тоже освобождает движок.
    parts.render.script([RenderScript::Refused("видеопуть не взведён")]);
    stand.tap(shutter);
    stand.pump_until("плашка «сцена не началась»", |s| {
        matches!(s.banner(), Some((_, VideoAlert::RawSceneNotStarted)))
    });
    stand
        .handle
        .wait_until_status(wait, |status| {
            !status.lens.rear_lens_locked && status.lens.standby_policy == StandbyPolicy::Unrestricted
        })
        .expect("после отказа старта ограничения сцены сняты");
}

/// Dual-Cam включён, а в кадре фронтальная: второго потока нет (фронтальная не бывает и основной, и второй), и сцена
/// снимается одной камерой. На задней отсутствующая вторая камера — честный отказ старта.
#[test]
fn with_dual_cam_on_the_front_camera_records_a_scene_alone() {
    let (mut stand, parts) = scene_stand("screen-dual-front", |_| {});
    stand.send_action(ScreenAction::DualCamToggled(DualCamToggle::On));
    stand.ui_frames(4);
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until(
        "без второго потока старт на задней отказан",
        |s| matches!(s.banner(), Some((_, VideoAlert::RawSceneNotStarted))),
    );
    assert!(parts.scene_directories().is_empty());

    stand.send_action(ScreenAction::FlipCameraRequested {
        at: MonotonicNanos::from_nanos(1_000_000_000),
    });
    stand.pump_until("камера перевёрнута", |s| {
        s.report().state.zoom.facing == LensFacing::Front
    });
    stand.ui_frames(4);
    stand.tap(shutter);
    stand.pump_until("сцена пошла на фронтальной", |s| {
        s.report().state.video_recorder_recording
    });
    stand.tap(shutter);
    assert_eq!(parts.scene_directories().len(), 1);
}

#[test]
fn toggle_off_keeps_recording_a_video_even_with_the_scene_service_wired() {
    let (parts, service) = ScenePlatformParts::assemble("screen-off", JournalMode::Off, |_| {});
    let mut stand = ScreenStand::start(StandOptions {
        scene_service: Some(service),
        ..StandOptions::default()
    });
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("видео пошло", |s| s.report().state.video_recorder_recording);
    stand.tap(shutter);
    stand.pump_until("ролик сохранён", |s| s.journal.snapshot().0.len() == 1);
    assert!(parts.scene_directories().is_empty(), "тумблер выключен — сцен нет");
    assert!(
        stand.platform.events().iter().any(|event| event == "encoder:finish"),
        "кодер записал видео: {:?}",
        stand.platform.events()
    );
}

#[test]
fn a_pause_command_that_bypasses_the_screen_is_refused_by_the_driver_and_the_scene_keeps_recording() {
    use camera_screen::VideoScreenIntent;
    use camera_screen::{VideoCommandOutcome, VideoCommandProblem, VideoCommandSubmission, VideoRecorderEvent};
    use fasticamera::camera_screen_video::{VideoPortContext, VideoScreenPort};

    let (mut stand, _parts) = scene_stand("pause-bypass", |_| {});
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("сцена пошла", |s| s.report().state.video_recorder_recording);
    let context = VideoPortContext {
        settings: stand.store.snapshot().settings.video.clone(),
        raw_scene: RawSceneSwitch::On,
        ..VideoPortContext::default()
    };

    // Команда уходит в службу видео мимо экрана (как запоздавшая гонка после исчезновения кнопки).
    let mut port = stand.video_service().attach_screen();
    port.update_context(&context);
    let VideoCommandSubmission::Submitted { id } = port.submit(VideoScreenIntent::PauseRecording, &context) else {
        panic!("команда принята службой к исполнению");
    };
    let begun = std::time::Instant::now();
    let outcome = loop {
        let finished = port.poll_updates().events.into_iter().find_map(|event| match event {
            VideoRecorderEvent::CommandFinished {
                id: finished, outcome, ..
            } if finished == id => Some(outcome),
            _ => None,
        });
        if let Some(outcome) = finished {
            break outcome;
        }
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(5),
            "исход команды не пришёл"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };

    assert!(
        matches!(
            outcome,
            VideoCommandOutcome::Refused(VideoCommandProblem::PlatformFailed { ref detail }) if detail.contains("RAW-сцены")
        ),
        "пауза в сцене отвергнута с понятной причиной: {outcome:?}"
    );
    assert_eq!(
        stand.video_service().recording_state(),
        video_contract::RecordingState::Recording,
        "сцена не стала на паузу"
    );
}

/// Снимает сцену тапом по затвору и возвращает каталог сцены; `during` выполняется, пока сцена идёт.
fn record_scene_by_shutter(
    stand: &mut ScreenStand,
    parts: &ScenePlatformParts,
    during: impl FnOnce(&ScenePlatformParts),
) -> std::path::PathBuf {
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    stand.pump_until("сцена пошла", |s| s.report().state.video_recorder_recording);
    let begun = std::time::Instant::now();
    stand.pump_until("прошёл разгон сцены", |_| {
        begun.elapsed() > std::time::Duration::from_millis(300)
    });
    during(parts);
    stand.tap(shutter);
    stand.pump_until("сцена закрылась", |s| {
        !s.report().state.video_recorder_recording
    });
    parts.scene_directories().first().cloned().expect("каталог сцены")
}

#[test]
fn reference_frames_toggle_opens_the_capture_for_the_scene_only_and_its_outcome_reaches_the_scene_files() {
    let (mut stand, parts) = scene_stand("screen-references", |_| {});
    stand
        .store
        .apply(SettingChange::DebugReferenceFrames(ReferenceFramesSwitch::On));
    stand.ui_frames(4);
    assert!(parts.reference.current().is_none(), "до записи ничего не снимается");

    let directory = record_scene_by_shutter(&mut stand, &parts, |parts| {
        let request = parts.reference.current().expect("на время сцены заявка открыта");
        assert_eq!(request.buffers.get(), 3);
        assert!(matches!(
            request.selection,
            ReferenceSelection::EveryPeriodFromSceneStart { period } if period == std::time::Duration::from_secs(1)
        ));
        // Рендера в стенде нет: пропуск называет сам тест тем же входом, каким назвал бы поток рендера.
        let key = ReferenceKey {
            sequence: 41,
            sensor_ns: 42,
        };
        request.sink.skipped(key, ReferenceSkip::BuffersBusy);
        // Копия, которая так и не вернулась с видеокарты до конца сцены.
        request.sink.copy_started(ReferenceKey {
            sequence: 43,
            sensor_ns: 44,
        });
        // Срок на скрытом кадре, так и не дождавшийся показанного.
        request.sink.deadline_waiting(ReferenceKey {
            sequence: 45,
            sensor_ns: 46,
        });
    });

    assert!(parts.reference.current().is_none(), "после сцены заявка закрыта");
    let index = std::fs::read_to_string(directory.join("reference-video.frames.jsonl")).expect("индекс эталонов");
    assert!(
        index.contains(r#""sequence":41,"sensor_ns":42,"reason":"buffers_busy""#),
        "{index}"
    );
    assert!(
        index.contains(r#""sequence":43,"sensor_ns":44,"reason":"scene_ended""#),
        "кадр, летевший в конце сцены, назван: {index}"
    );
    assert!(
        index.contains(r#""sequence":45,"sensor_ns":46,"reason":"no_picture""#),
        "срок без картинки назван: {index}"
    );
    assert!(verify_scene(&directory).expect("сцена читается").is_usable());
}

#[test]
fn with_reference_frames_off_the_scene_opens_no_capture_and_writes_no_reference_files() {
    let (mut stand, parts) = scene_stand("screen-no-references", |_| {});
    let directory = record_scene_by_shutter(&mut stand, &parts, |parts| {
        assert!(parts.reference.current().is_none(), "тумблер выключен");
    });
    assert!(!directory.join("reference-video.frames.jsonl").exists());
}
