//! Сквозные тесты взведённого превью видео (D1, пакет P2) на продуктовом асинхронном пути: экран → порт →
//! поток службы → `ProductVideoRecorder`/`VideoArming` → фейк камеры (`camera-core`) и фейк рендера.
//!
//! Решение владельца: превью `VIDEO` — ровно будущий файл. Поэтому проверяется наблюдаемое состояние камеры
//! (режим потока, 3A, OIS в повторяющемся запросе, look-ahead пула, вторая камера) и журнал команд рендера:
//! всё меняется при входе в `VIDEO`, кнопка записи только подключает кодер, выход возвращает камеру как было.

use std::sync::atomic::Ordering;
use std::time::Duration;

use camera_contract::control::OpticalStabilizationControl;
use camera_contract::stream::{ReadoutAspect, StreamMode};
use camera_contract::three_a::ThreeAProfile;
use camera_core::CameraState;
use camera_core::fake::BackendCall;
use camera_screen::modes::CaptureMode;
use camera_screen::{ScreenAction, VideoAlert};
use fasticamera::camera_screen_source::ShutterActivity;
use fasticamera::video_control::{AppPresence, PreviewHold, VideoControlTiming};
use render_loop::viewfinder::{DualCamArm, StabilizationRequest, VideoProbeCommandKind};
use settings_contract::{DualCamToggle, SettingChange, VideoQuickChoice};
use video_contract::{VideoFps, VideoStopReason};

use super::screen_stand::{ScreenStand, StandOptions};

/// Затишье склейки правок в тестах: длиннее пачки из пяти правок подряд, короче ожидания теста.
pub(super) const TEST_ARM_SETTLE: Duration = Duration::from_millis(300);
/// Первая пауза повтора неудавшегося взвода в тестах.
pub(super) const TEST_ARM_RETRY: Duration = Duration::from_millis(50);

/// Состояние камеры, которое меняет взвод превью видео.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct CameraSetup {
    pub(super) stream: Option<StreamMode>,
    pub(super) three_a: ThreeAProfile,
    pub(super) ois: Option<OpticalStabilizationControl>,
    pub(super) look_ahead_frames: u32,
    pub(super) dual_cam_requested: bool,
}

pub(super) fn camera_setup(stand: &ScreenStand) -> CameraSetup {
    let status = stand.handle.status();
    let stream = match &status.state {
        CameraState::Streaming { stream } => Some(StreamMode {
            raw_format: stream.stream.raw_format,
            readout: stream.stream.readout,
            frame_rate: stream.stream.frame_rate,
        }),
        _ => None,
    };
    let ois = stand.control.calls().iter().rev().find_map(|call| match call {
        BackendCall::SetRepeatingRequest { controls, .. } => Some(controls.optical_stabilization),
        _ => None,
    });
    CameraSetup {
        stream,
        three_a: status.three_a.profile,
        ois,
        look_ahead_frames: stand.pool_demand.demand().look_ahead_frames,
        dual_cam_requested: status.dual_cam.requested,
    }
}

pub(super) fn configure_calls(stand: &ScreenStand) -> usize {
    stand
        .control
        .calls()
        .iter()
        .filter(|call| matches!(call, BackendCall::ConfigureSession { .. }))
        .count()
}

pub(super) fn arms(stand: &ScreenStand) -> usize {
    stand.render.video_command_count(VideoProbeCommandKind::Arm)
}

pub(super) fn disarms(stand: &ScreenStand) -> usize {
    stand.render.video_command_count(VideoProbeCommandKind::Disarm)
}

fn last_armed_fps(stand: &ScreenStand) -> Option<VideoFps> {
    stand.render.armed_specs.lock().unwrap().last().map(|spec| spec.fps)
}

pub(super) fn stand_with_settle() -> ScreenStand {
    stand_with_retry(0)
}

/// Стенд с повтором неудавшегося взвода: `attempts` повторов с первой паузой [`TEST_ARM_RETRY`].
pub(super) fn stand_with_retry(attempts: u32) -> ScreenStand {
    ScreenStand::start(StandOptions {
        timing: VideoControlTiming {
            recording_poll: Duration::from_millis(10),
            preview_arm_settle: TEST_ARM_SETTLE,
            preview_arm_retry_first_delay: TEST_ARM_RETRY,
            preview_arm_retry_attempts: attempts,
            ..VideoControlTiming::default()
        },
        ..StandOptions::default()
    })
}

/// Видеорежим умолчаний (`4K60`, стабилизация `Standard`): `4:3`, 60 к/с, 3A `Video`, OIS вкл., look-ahead по бюджету
/// режима `Standard` при 60 к/с.
pub(super) fn is_video_mode_setup(setup: &CameraSetup) -> bool {
    is_video_mode_setup_at(setup, VideoFps::Fps60)
}

/// То же при частоте файла `fps`: камера идёт на этой частоте, а пул — с запасом под самый глубокий режим при ней.
pub(super) fn is_video_mode_setup_at(setup: &CameraSetup, fps: VideoFps) -> bool {
    setup.stream.is_some_and(|mode| {
        mode.readout == ReadoutAspect::FourByThree && mode.frame_rate.frames_per_second() == fps.as_u32()
    }) && setup.three_a == ThreeAProfile::Video
        && setup.ois == Some(OpticalStabilizationControl::On)
        // Пул взвода — запас под самый глубокий режим стабилизации, а не глубина Standard (решение владельца 09.12).
        && setup.look_ahead_frames
            == fasticamera::video_recording::stabilization_pool_reserve_demand(
                fps,
                video_stabilization::StabilizationLatencyBudgets::DEFAULT,
            )
            .look_ahead_frames
}

pub(super) fn enter_video_and_wait_armed(stand: &mut ScreenStand) {
    enter_video_and_wait_armed_at(stand, VideoFps::Fps60);
}

/// Вход в VIDEO и ожидание взвода при частоте файла `fps` (формат стенда задан заранее).
pub(super) fn enter_video_and_wait_armed_at(stand: &mut ScreenStand, fps: VideoFps) {
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.pump_until(
        "превью видео взведено, камера в видеорежиме",
        |s| arms(s) == 1 && is_video_mode_setup_at(&camera_setup(s), fps),
    );
}

pub(super) fn tap_shutter(stand: &mut ScreenStand) {
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
}

pub(super) fn record_and_wait(stand: &mut ScreenStand) {
    tap_shutter(stand);
    stand.pump_until("запись подтверждена", |s| {
        s.report().state.video_recorder_recording && s.report().state.shutter_activity == ShutterActivity::Recording
    });
}

pub(super) fn stop_and_wait_saved(stand: &mut ScreenStand, saved_before: usize) {
    tap_shutter(stand);
    stand.pump_until("ролик сохранён", |s| {
        s.journal.snapshot().0.len() == saved_before + 1
    });
}

/// Даёт службе время на всё, что она могла бы сделать (склейка, перевзвод), и крутит кадры экрана.
pub(super) fn let_service_settle(stand: &mut ScreenStand) {
    let deadline = std::time::Instant::now() + TEST_ARM_SETTLE * 2;
    while std::time::Instant::now() < deadline {
        stand.ui_frames(1);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn entering_video_arms_before_start_start_only_attaches_stop_only_detaches_and_leaving_restores_the_camera() {
    let mut stand = stand_with_settle();
    let baseline = camera_setup(&stand);
    assert_eq!(baseline.three_a, ThreeAProfile::Photo);
    assert_eq!(arms(&stand), 0, "в PHOTO превью видео не взводится");

    // Вход в VIDEO: 4:3, частота файла, 3A Video, OIS и look-ahead — ДО кнопки записи.
    enter_video_and_wait_armed(&mut stand);

    // Старт: ноль перенастроек камеры, рендеру — только подключение кодера.
    let configures_before_start = configure_calls(&stand);
    let render_mark = stand.render.video_command_mark();
    record_and_wait(&mut stand);
    assert_eq!(
        configure_calls(&stand),
        configures_before_start,
        "старт не перенастраивает камеру"
    );
    assert_eq!(
        stand.render.video_commands_since(render_mark),
        vec![VideoProbeCommandKind::AttachEncoder]
    );

    // Стоп: только отключение кодера; превью остаётся взведённым, камера — в видеорежиме.
    let render_mark = stand.render.video_command_mark();
    stop_and_wait_saved(&mut stand, 0);
    assert_eq!(
        stand.render.video_commands_since(render_mark),
        vec![VideoProbeCommandKind::DetachEncoder]
    );
    assert!(is_video_mode_setup(&camera_setup(&stand)), "стоп ничего не возвращает");
    assert_eq!(
        configure_calls(&stand),
        configures_before_start,
        "стоп не перенастраивает камеру"
    );

    // Перевзвод на 30 к/с, затем выход из VIDEO: камера возвращается к состоянию ДО режима, а не к 60 к/с.
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps30)));
    stand.pump_until("перевзвод на 30 к/с", |s| {
        arms(s) == 2
            && camera_setup(s)
                .stream
                .is_some_and(|mode| mode.frame_rate.frames_per_second() == 30)
    });
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Photo));
    stand.pump_until("выход из VIDEO вернул камеру к базе", |s| {
        disarms(s) == 1 && camera_setup(s) == baseline
    });
}

#[test]
fn a_burst_of_five_setting_changes_while_idle_rearms_exactly_once_with_the_last_value() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    let configures_after_entry = configure_calls(&stand);

    for fps in [
        VideoFps::Fps24,
        VideoFps::Fps30,
        VideoFps::Fps50,
        VideoFps::Fps60,
        VideoFps::Fps30,
    ] {
        stand.store.apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(fps)));
        stand.ui_frames(1);
    }
    stand.pump_until("один перевзвод после затишья", |s| {
        arms(s) == 2
    });
    let_service_settle(&mut stand);

    assert_eq!(arms(&stand), 2, "пачка из пяти правок — ровно один перевзвод");
    assert_eq!(last_armed_fps(&stand), Some(VideoFps::Fps30));
    assert_eq!(
        configure_calls(&stand),
        configures_after_entry + 1,
        "камера перенастроена один раз"
    );
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
}

#[test]
fn a_setting_change_while_recording_rearms_only_after_stop() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    record_and_wait(&mut stand);
    let configures_while_recording = configure_calls(&stand);

    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps30)));
    let_service_settle(&mut stand);
    assert_eq!(arms(&stand), 1, "спецификация заперта записью");
    assert_eq!(
        configure_calls(&stand),
        configures_while_recording,
        "камера не трогается посреди ролика"
    );

    stop_and_wait_saved(&mut stand, 0);
    stand.pump_until("перевзвод сразу после стопа", |s| {
        arms(s) == 2 && last_armed_fps(s) == Some(VideoFps::Fps30)
    });
}

#[test]
fn background_stops_the_recording_then_disarms_and_foreground_rearms_the_preview() {
    let mut stand = stand_with_settle();
    let baseline = camera_setup(&stand);
    enter_video_and_wait_armed(&mut stand);
    record_and_wait(&mut stand);
    assert_eq!(stand.video_service().preview_hold(), PreviewHold::Held);

    // Как маршрутизатор на `Paused`: просьба сохранить запись, затем «приложение в фоне».
    let render_mark = stand.render.video_command_mark();
    stand.interrupt.request_stop(VideoStopReason::LifecycleInterrupted);
    stand.video_service().set_app_presence(AppPresence::Background);
    stand.pump_until("запись сохранена и взвод снят", |s| {
        s.journal.snapshot().0.len() == 1 && s.video_service().preview_hold() == PreviewHold::Released
    });
    // Порядок: сначала отключение кодера (файл дописан), потом снятие взвода; камера уже в базе к моменту, когда
    // порядок паузы (по `PreviewHold::Released`) её отпустит.
    let commands = stand.render.video_commands_since(render_mark);
    let detach = commands
        .iter()
        .position(|kind| *kind == VideoProbeCommandKind::DetachEncoder);
    let disarm = commands.iter().position(|kind| *kind == VideoProbeCommandKind::Disarm);
    assert!(
        detach.is_some() && detach < disarm,
        "сначала стоп, потом снятие: {commands:?}"
    );
    assert_eq!(camera_setup(&stand), baseline, "камера возвращена к базе до выпуска");

    stand.video_service().set_app_presence(AppPresence::Foreground);
    stand.pump_until(
        "возврат взводит превью по последней просьбе экрана",
        |s| arms(s) == 2 && is_video_mode_setup(&camera_setup(s)),
    );
}

#[test]
fn quicktake_from_photo_records_the_photo_preview_without_any_camera_reconfigure() {
    let mut stand = stand_with_settle();
    let baseline = camera_setup(&stand);
    let configures_before = configure_calls(&stand);
    let render_mark = stand.render.video_command_mark();

    let shutter = stand.shutter_center_pt();
    let track = camera_screen::ScreenConfig::default()
        .widgets
        .video
        .quicktake_track_length_pt;
    let locked_pt = ui_core::geometry::Point::new(shutter.x + track, shutter.y);
    stand.hold_and_drag(shutter, locked_pt, 450);
    stand.pump_until("рекордер подтвердил QuickTake", |s| {
        s.report().state.video_recorder_recording
    });
    let spec = *stand
        .render
        .armed_specs
        .lock()
        .unwrap()
        .last()
        .expect("разовый взвод QuickTake");
    assert_eq!(
        spec.stabilization,
        StabilizationRequest::Off,
        "QuickTake — без стабилизации и её кропа"
    );
    assert_eq!(spec.stab_margin_cells.width, 0);
    // F1: поток, OIS и look-ahead остаются от превью фото (кадрирование не меняется), а экспозиция 3A на время
    // записи переключается на профиль видео: выдержка не длиннее периода кадра.
    assert_eq!(baseline.three_a, ThreeAProfile::Photo);
    stand.pump_until("3A перешёл на профиль видео", |s| {
        camera_setup(s).three_a == ThreeAProfile::Video
    });
    assert_eq!(
        camera_setup(&stand),
        CameraSetup {
            three_a: ThreeAProfile::Video,
            ..baseline.clone()
        },
        "камера — превью фото, кроме профиля 3A"
    );

    tap_shutter(&mut stand);
    stand.pump_until(
        "ролик QuickTake сохранён и превью фото вернулось",
        |s| s.journal.snapshot().0.len() == 1 && disarms(s) == 1,
    );
    stand.pump_until("профиль 3A вернулся на фото", |s| {
        camera_setup(s).three_a == ThreeAProfile::Photo
    });
    assert_eq!(
        configure_calls(&stand),
        configures_before,
        "ни одной перенастройки камеры"
    );
    assert_eq!(
        stand.render.video_commands_since(render_mark),
        vec![
            VideoProbeCommandKind::Arm,
            VideoProbeCommandKind::AttachEncoder,
            VideoProbeCommandKind::DetachEncoder,
            VideoProbeCommandKind::Disarm,
        ]
    );
    assert_eq!(camera_setup(&stand), baseline);
}

#[test]
fn dual_cam_toggle_while_idle_rearms_once_with_rear_plus_front_and_is_refused_while_recording() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);

    stand.send_action(ScreenAction::DualCamToggled(DualCamToggle::On));
    stand.pump_until(
        "перевзвод с Dual-Cam и запрос фронтальной камеры",
        |s| {
            matches!(
                s.render.armed_specs.lock().unwrap().last().map(|spec| spec.dual_cam),
                Some(DualCamArm::RearPlusFront(_))
            ) && camera_setup(s).dual_cam_requested
        },
    );
    let_service_settle(&mut stand);
    assert_eq!(arms(&stand), 2, "включение Dual-Cam — ровно один перевзвод");
    assert_eq!(
        last_armed_fps(&stand),
        Some(VideoFps::Fps30),
        "Dual-Cam пишет не выше 30 к/с"
    );

    record_and_wait(&mut stand);
    stand.send_action(ScreenAction::DualCamToggled(DualCamToggle::Off));
    let_service_settle(&mut stand);
    assert_eq!(arms(&stand), 2, "во время записи переключать Dual-Cam нельзя");
    assert!(camera_setup(&stand).dual_cam_requested, "фронтальная камера осталась");
    stop_and_wait_saved(&mut stand, 0);
}

#[test]
fn start_when_the_preview_arm_failed_is_a_typed_refusal_banner_and_the_camera_is_rolled_back() {
    let mut stand = stand_with_settle();
    let baseline = camera_setup(&stand);
    stand.render.reject_arm_outcome.store(true, Ordering::SeqCst);
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.pump_until("взвод отклонён рендером и откатен", |s| {
        s.render.video_command_count(VideoProbeCommandKind::Arm) == 1 && camera_setup(s) == baseline
    });
    let_service_settle(&mut stand);

    tap_shutter(&mut stand);
    stand.pump_until("отказ старта с плашкой", |s| {
        s.report().state.shutter_activity == ShutterActivity::Idle && s.banner().is_some()
    });
    let (_, alert) = stand.banner().expect("плашка видео");
    assert_eq!(alert, VideoAlert::RecordingFailed);
    assert!(
        !stand.platform.events().iter().any(|event| event == "encoder:open"),
        "без взвода кодер не открывается"
    );
    assert_eq!(
        camera_setup(&stand),
        baseline,
        "камеру на нажатии никто не перенастраивал"
    );
}

#[test]
fn a_temporarily_rejected_arm_is_retried_by_the_service_so_record_works_without_any_user_action() {
    let mut stand = stand_with_retry(4);
    // Рендер временно отказывает (как без поверхности показа сразу после возврата на экран).
    stand.render.reject_arm_outcome.store(true, Ordering::SeqCst);
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.pump_until("первый взвод отклонён", |s| arms(s) >= 1);
    stand.render.reject_arm_outcome.store(false, Ordering::SeqCst);

    // Пользователь ничего не трогает: служба сама повторяет взвод и камера уходит в видеорежим.
    stand.pump_until("повтор взвёл превью", |s| {
        s.render.armed_specs.lock().unwrap().len() == 1 && is_video_mode_setup(&camera_setup(s))
    });
    record_and_wait(&mut stand);
    stop_and_wait_saved(&mut stand, 0);
}
