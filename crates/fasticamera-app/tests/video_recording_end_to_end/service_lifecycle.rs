//! Жизненный цикл службы видеозаписи на продуктовом асинхронном пути: переустановка экрана, фон, выключение,
//! паника рабочего потока и переворот камеры. Проверяется наблюдаемое состояние камеры и рендера, а не вызовы.

use std::time::{Duration, Instant};

use camera_contract::ids::LensFacing;
use camera_screen::modes::CaptureMode;
use camera_screen::{ScreenAction, VideoAlert};
use fasticamera::camera_screen_source::ShutterActivity;
use fasticamera::video_control::{
    AppPresence, PreviewHold, VideoControlHealth, VideoControlShutdown, VideoControlTiming,
};
use render_loop::viewfinder::VideoProbeCommandKind;
use settings_contract::{SettingChange, VideoQuickChoice};
use video_contract::{RecordingState, VideoFps};

use super::fakes::SpaceAnswer;
use super::preview_arming::{
    CameraSetup, TEST_ARM_SETTLE, arms, camera_setup, configure_calls, disarms, enter_video_and_wait_armed,
    is_video_mode_setup, let_service_settle, record_and_wait, tap_shutter,
};
use super::screen_stand::{ScreenStand, StandOptions, WAIT};

/// Стенд с коротким льготным сроком снятого экрана (чтобы тест «ушёл насовсем» не ждал продуктовые 2 с).
fn stand_with_detach_grace(grace: Duration) -> ScreenStand {
    ScreenStand::start(StandOptions {
        timing: VideoControlTiming {
            recording_poll: Duration::from_millis(10),
            preview_arm_settle: TEST_ARM_SETTLE,
            screen_detach_grace: grace,
            ..VideoControlTiming::default()
        },
        ..StandOptions::default()
    })
}

/// Ждёт условия без экрана (экрана нет, кадры крутить некому).
fn wait_without_screen(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn select_video(stand: &mut ScreenStand) {
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
}

#[test]
fn a_detached_screen_within_the_grace_keeps_the_armed_preview_without_any_camera_or_render_traffic() {
    let mut stand = stand_with_detach_grace(Duration::from_secs(5));
    enter_video_and_wait_armed(&mut stand);
    let configures = configure_calls(&stand);
    let render_mark = stand.render.video_command_mark();

    // Рендер снял экран; служба успевает несколько раз проснуться и увидеть «экрана нет».
    stand.drop_screen();
    std::thread::sleep(Duration::from_millis(300));

    assert_eq!(
        stand.render.video_commands_since(render_mark),
        Vec::<render_loop::viewfinder::VideoProbeCommandKind>::new(),
        "пока экран переустанавливается, служба сама не снимает и не перевзводит превью"
    );
    assert_eq!(disarms(&stand), 0);
    assert_eq!(arms(&stand), 1);
    assert_eq!(configure_calls(&stand), configures, "камера не перенастраивалась");
    assert!(
        is_video_mode_setup(&camera_setup(&stand)),
        "камера всё ещё в видеорежиме"
    );
    assert_eq!(stand.video_service().preview_hold(), PreviewHold::Held);
}

#[test]
fn a_fresh_screen_declares_its_own_mode_and_the_service_follows_it_not_the_forgotten_wish_of_the_old_one() {
    let mut stand = stand_with_detach_grace(Duration::from_secs(5));
    let baseline = camera_setup(&stand);
    enter_video_and_wait_armed(&mut stand);

    // Свежий экран всегда начинает в `PHOTO` (режим не переносится между экранами, снимок настроек приходит раньше
    // касаний): его первая сверка просит снять взвод, и служба обязана подчиниться — иначе камера осталась бы в
    // видеорежиме под экраном фото.
    stand.reinstall_screen();
    stand.pump_until(
        "свежий экран в PHOTO: взвод снят, камера в базе",
        |s| disarms(s) == 1 && camera_setup(s) == baseline,
    );

    // Выбрал `VIDEO` на новом экране — взвод заново, и запись стартует на нём сразу.
    select_video(&mut stand);
    stand.pump_until(
        "VIDEO на свежем экране: превью взведено",
        |s| arms(s) == 2 && is_video_mode_setup(&camera_setup(s)),
    );
    record_and_wait(&mut stand);
}

#[test]
fn a_screen_gone_for_longer_than_the_grace_returns_the_camera_to_the_baseline() {
    let mut stand = stand_with_detach_grace(Duration::from_millis(300));
    let baseline = camera_setup(&stand);
    enter_video_and_wait_armed(&mut stand);

    stand.drop_screen();
    wait_without_screen(
        "экран ушёл насовсем: взвод снят, камера в базе",
        || disarms(&stand) == 1 && camera_setup(&stand) == baseline,
    );
    assert_eq!(stand.video_service().preview_hold(), PreviewHold::Released);
}

#[test]
fn an_automatic_arm_in_the_background_does_not_bring_the_app_back_and_reopen_the_camera() {
    let mut stand = super::preview_arming::stand_with_settle();
    let baseline = camera_setup(&stand);
    enter_video_and_wait_armed(&mut stand);
    stand.video_service().set_app_presence(AppPresence::Background);
    stand.pump_until("в фоне взвод снят и камера в базе", |s| {
        disarms(s) == 1 && camera_setup(s) == baseline && s.video_service().preview_hold() == PreviewHold::Released
    });

    // Экран сам шлёт «перевзвести» по правке настройки (как при повороте телефона в момент ухода в фон).
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps30)));
    let_service_settle(&mut stand);
    assert_eq!(arms(&stand), 1, "в фоне служба камеру не открывает");
    assert_eq!(camera_setup(&stand), baseline);

    // Вернулись — взвод по последней просьбе экрана (30 к/с).
    stand.video_service().set_app_presence(AppPresence::Foreground);
    stand.pump_until("возврат взвёл превью под 30 к/с", |s| {
        arms(s) == 2
            && camera_setup(s)
                .stream
                .is_some_and(|mode| mode.frame_rate.frames_per_second() == 30)
    });
}

#[test]
fn a_start_pressed_right_after_the_return_from_background_finds_the_preview_already_rearmed() {
    let mut stand = super::preview_arming::stand_with_settle();
    enter_video_and_wait_armed(&mut stand);

    // Служба застревает внутри снятия взвода, которое делает, уйдя в фон: желание экрана уже запомнено как
    // «вернуть по возвращении».
    stand.render.close_gate_on(VideoProbeCommandKind::Disarm);
    let arrivals = stand.render.gate_arrivals();
    stand.video_service().set_app_presence(AppPresence::Background);
    stand.pump_until("служба застряла в снятии взвода", |s| {
        s.render.gate_arrivals() > arrivals
    });

    // Пока она там, пользователь вернулся и сразу нажал запись: возврат и старт попадают в ОДНУ итерацию службы.
    stand.video_service().set_app_presence(AppPresence::Foreground);
    tap_shutter(&mut stand);
    stand.render.open_gate();

    // Взвод возвращается раньше старта (экран просил его раньше), поэтому запись стартует, а не упирается в
    // «превью не взведено».
    stand.pump_until(
        "запись идёт на заново взведённом превью",
        |s| {
            s.report().state.video_recorder_recording && s.report().state.shutter_activity == ShutterActivity::Recording
        },
    );
    assert_eq!(arms(&stand), 2, "после возврата превью взведено заново ровно раз");
    assert!(stand.banner().is_none(), "старт не отклонён: {:?}", stand.banner());
}

#[test]
fn shutdown_refuses_queued_start_and_arm_instead_of_running_them_before_the_exit() {
    let mut stand = ScreenStand::start(StandOptions::default());
    // Служба застревает в опросе носителя; взвод и старт встают в очередь за ним.
    stand.platform.close_space_gate();
    select_video(&mut stand);
    stand.pump_until("служба занята опросом носителя", |s| {
        s.platform.space_queries() > 0
    });
    // Взвод от входа в VIDEO мог исполниться раньше, чем служба застряла (какая итерация успела — гонка), поэтому
    // считаем только взводы, которые придут уже ПОСЛЕ застревания: правка настройки ставит в очередь новый взвод.
    let arms_before_queueing = arms(&stand);
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps30)));
    stand.ui_frames(3);
    tap_shutter(&mut stand);
    let platform = std::sync::Arc::clone(&stand.platform);
    let opener = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        platform.open_space_gate();
    });

    let outcome = stand.shutdown_video();
    opener.join().expect("поток открытия ворот");

    assert_eq!(outcome, VideoControlShutdown::Finished);
    assert_eq!(
        stand
            .platform
            .events()
            .iter()
            .filter(|event| *event == "encoder:open")
            .count(),
        0,
        "при выключении новая запись не открывает файл"
    );
    assert!(stand.journal.snapshot().0.is_empty(), "ни одного нового ролика");
    assert_eq!(
        arms(&stand),
        arms_before_queueing,
        "при выключении поставленный в очередь взвод отклонён, а не исполнен"
    );
}

#[test]
fn worker_panic_during_recording_reports_the_lost_file_and_idles_the_published_state() {
    let mut stand = ScreenStand::start(StandOptions::default());
    select_video(&mut stand);
    stand.pump_until("превью взведено", |s| arms(s) == 1);
    record_and_wait(&mut stand);

    // Платформа падает на очередном опросе места посреди записи.
    stand.platform.set_space_answer(SpaceAnswer::Panic);
    stand.clock.advance_ms(120_000);
    stand.pump_until("плашка потери записи", |s| {
        s.banner().is_some_and(|(_, alert)| alert == VideoAlert::RecordingLost)
    });

    assert_eq!(stand.video_service().health(), VideoControlHealth::Panicked);
    assert_eq!(
        stand.video_service().recording_state(),
        RecordingState::Idle,
        "порядок паузы не ждёт файл, который никто не допишет"
    );
    assert_eq!(stand.video_service().preview_hold(), PreviewHold::Released);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
}

/// Состояние камеры, видимое после переворота: поток и профиль 3A.
fn stream_and_three_a(stand: &ScreenStand) -> (Option<camera_contract::stream::StreamMode>, CameraSetup) {
    let setup = camera_setup(stand);
    (setup.stream, setup)
}

fn flip_to_front(stand: &mut ScreenStand) {
    let at = stand.at_now();
    stand.send_action(ScreenAction::FlipCameraRequested { at });
    stand.pump_until("фронтальная камера идёт потоком", |s| {
        let status = s.handle.status();
        status.lens.active.as_ref().map(|lens| lens.facing) == Some(LensFacing::Front)
            && camera_setup(s).stream.is_some()
    });
    stand.complete_camera_frames(2);
}

#[test]
fn flip_inside_video_and_leaving_it_leaves_the_front_camera_as_a_plain_flip_in_photo_would() {
    // Эталон: тот же переворот в PHOTO, без видео.
    let mut photo = super::preview_arming::stand_with_settle();
    flip_to_front(&mut photo);
    let (expected_stream, expected) = stream_and_three_a(&photo);

    let mut video = super::preview_arming::stand_with_settle();
    enter_video_and_wait_armed(&mut video);
    flip_to_front(&mut video);
    video.pump_until("превью перевзведено под фронтальную", |s| arms(s) == 2);
    video.send_action(ScreenAction::ModeSelected(CaptureMode::Photo));
    video.pump_until("выход из VIDEO вернул камеру к базе", |s| {
        disarms(s) == 1
    });
    video.complete_camera_frames(2);
    let (stream, setup) = stream_and_three_a(&video);

    assert_eq!(
        stream, expected_stream,
        "после выхода из VIDEO фронтальная камера в том же режиме, что и после переворота в PHOTO"
    );
    assert_eq!(setup.three_a, expected.three_a);
    assert_eq!(setup.look_ahead_frames, expected.look_ahead_frames);
}
