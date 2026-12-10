//! Сквозные тесты живой ориентации (G3-D): поворот телефона взведённого превью без перевзвода, заморозка «верха»
//! на запись, освобождение после стопа и факты горизонта «рендер → экран».
//!
//! Путь тот же, что на телефоне: действие экрана → `CameraScreenSource` → порт → поток службы → `ProductVideoRecorder` →
//! фейк рендера (он считает команды и отвечает как настоящий: `Applied` в покое, `DeferredWhileRecording` в записи,
//! `Rejected` без пути со стабилизацией).

use std::time::Duration;

use camera_screen::modes::CaptureMode;
use camera_screen::{HorizonLevelStatus, ScreenAction};
use render_loop::viewfinder::{
    AppliedDisplayRoll, HorizonLeveling, VideoHorizonFacts, VideoProbeCommandKind, VideoProbeCommandOutcome,
    VideoProbeSinkDiagnostics,
};
use settings_contract::{SettingChange, VideoQuickChoice};
use shell_contract::orientation::DeviceOrientation;
use video_contract::{StabilizationMode, VideoFps};
use video_stabilization::VideoOrientationHint;

use super::preview_arming::{
    arms, disarms, enter_video_and_wait_armed, enter_video_and_wait_armed_at, let_service_settle, record_and_wait,
    stand_with_settle, stop_and_wait_saved,
};
use super::render_status_fakes::viewfinder_with_probe;
use super::screen_stand::ScreenStand;

/// Ориентация контейнера задней камеры (сенсор `90°`) для положения телефона.
fn hint_of(device: DeviceOrientation) -> VideoOrientationHint {
    let degrees = fasticamera::camera_screen_video::video_orientation_hint_degrees(
        camera_contract::geometry::SensorOrientation::Degrees90,
        camera_contract::ids::LensFacing::Back,
        device,
    );
    VideoOrientationHint::from_degrees_cw(degrees)
}

fn live_orientation_log(stand: &ScreenStand) -> Vec<(VideoOrientationHint, VideoProbeCommandOutcome)> {
    stand.render.live_orientations.lock().unwrap().clone()
}

fn live_orientation_count(stand: &ScreenStand) -> usize {
    stand
        .render
        .video_command_count(VideoProbeCommandKind::SetLiveOrientation)
}

fn rotate(stand: &mut ScreenStand, device: DeviceOrientation) {
    stand.send_action(ScreenAction::DeviceOrientationChanged(device));
}

/// Крутит кадры, пока команд ориентации не станет `count`.
fn wait_for_live_orientation_commands(stand: &mut ScreenStand, count: usize) {
    stand.pump_until(
        "команда живой ориентации дошла до рендера",
        |s| live_orientation_count(s) >= count,
    );
}

#[test]
fn rotating_an_armed_idle_preview_sends_one_live_orientation_per_change_and_never_rearms() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    assert_eq!(
        live_orientation_count(&stand),
        0,
        "взвод уже с текущей ориентацией: слать нечего"
    );

    let rotations = [
        DeviceOrientation::LandscapeRight,
        DeviceOrientation::PortraitUpsideDown,
        DeviceOrientation::LandscapeLeft,
        DeviceOrientation::Portrait,
    ];
    let mut expected = Vec::new();
    for (index, device) in rotations.into_iter().enumerate() {
        rotate(&mut stand, device);
        wait_for_live_orientation_commands(&mut stand, index + 1);
        // Много опросов на ту же ориентацию: контекст служба получает каждый кадр, команд это не рождает.
        let_service_settle(&mut stand);
        expected.push((hint_of(device), VideoProbeCommandOutcome::Applied));
        assert_eq!(live_orientation_log(&stand), expected, "по одной команде на изменение");
    }

    // Повтор ТОЙ ЖЕ ориентации команд не рождает; положительный маркер (+1) доказывает, что канал жив.
    rotate(&mut stand, DeviceOrientation::Portrait);
    let_service_settle(&mut stand);
    assert_eq!(
        live_orientation_count(&stand),
        rotations.len(),
        "та же ориентация — ни одной команды"
    );
    rotate(&mut stand, DeviceOrientation::LandscapeRight);
    wait_for_live_orientation_commands(&mut stand, rotations.len() + 1);
    let_service_settle(&mut stand);
    assert_eq!(live_orientation_count(&stand), rotations.len() + 1);

    assert_eq!(arms(&stand), 1, "поворот не перевзводит превью");
    assert_eq!(disarms(&stand), 0, "поворот не снимает превью");
}

#[test]
fn rotating_while_the_preview_is_not_armed_sends_nothing_and_the_later_arm_carries_the_orientation() {
    let mut stand = stand_with_settle();
    // PHOTO: превью видео не взведено.
    for device in [
        DeviceOrientation::LandscapeRight,
        DeviceOrientation::PortraitUpsideDown,
        DeviceOrientation::LandscapeLeft,
    ] {
        rotate(&mut stand, device);
    }
    let_service_settle(&mut stand);
    assert_eq!(
        live_orientation_count(&stand),
        0,
        "не взведено — рендеру нечего пересылать"
    );
    assert_eq!(arms(&stand), 0);

    // Вход в VIDEO: взвод сам несёт актуальную ориентацию, пересылка не нужна.
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.pump_until("превью взведено", |s| arms(s) == 1);
    let_service_settle(&mut stand);
    let armed = stand
        .render
        .armed_specs
        .lock()
        .unwrap()
        .last()
        .copied()
        .expect("взвод был");
    assert_eq!(
        armed.orientation_hint(),
        Some(hint_of(DeviceOrientation::LandscapeLeft))
    );
    assert_eq!(live_orientation_count(&stand), 0, "взвод уже с последней ориентацией");

    // Маркер: теперь взведено — поворот доходит.
    rotate(&mut stand, DeviceOrientation::Portrait);
    wait_for_live_orientation_commands(&mut stand, 1);
    assert_eq!(live_orientation_count(&stand), 1);
}

#[test]
fn a_rotation_during_the_settle_window_is_not_lost_when_the_stale_rearm_lands() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    let portrait_hint = hint_of(DeviceOrientation::Portrait);

    // Правка настройки ставит перевзвод в затишье (контекст команды — ПОРТРЕТ), и в это окно телефон поворачивают.
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps30)));
    stand.ui_frames(2);
    rotate(&mut stand, DeviceOrientation::LandscapeRight);
    wait_for_live_orientation_commands(&mut stand, 1);
    stand.pump_until("устаревший перевзвод исполнен", |s| {
        arms(s) == 2
    });
    wait_for_live_orientation_commands(&mut stand, 2);
    let_service_settle(&mut stand);

    let landscape_hint = hint_of(DeviceOrientation::LandscapeRight);
    let stale_arm = stand
        .render
        .armed_specs
        .lock()
        .unwrap()
        .last()
        .copied()
        .expect("перевзвод был");
    assert_eq!(
        stale_arm.orientation_hint(),
        Some(portrait_hint),
        "перевзвод собран по контексту, снятому до поворота"
    );
    let log = live_orientation_log(&stand);
    assert_eq!(
        log.iter().map(|(hint, _)| *hint).collect::<Vec<_>>(),
        vec![landscape_hint, landscape_hint],
        "после перевзвода текущая ориентация переслана ещё раз: рендер не остался с устаревшей"
    );
    assert_eq!(arms(&stand), 2);
}

#[test]
fn record_freezes_the_container_orientation_even_when_the_live_value_differs() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    // Рендер перестаёт принимать живую ориентацию: у него остался «верх» взвода (портрет), а телефон уже в ландшафте.
    stand
        .render
        .make_undeliverable(Some(VideoProbeCommandKind::SetLiveOrientation));
    rotate(&mut stand, DeviceOrientation::LandscapeRight);
    let_service_settle(&mut stand);
    assert_eq!(live_orientation_count(&stand), 0, "команда рендеру не доставлена");

    record_and_wait(&mut stand);
    let container_degrees = stand
        .platform
        .opened_specs()
        .last()
        .expect("кодер открыт")
        .orientation_hint_degrees;
    let file_orientations = stand.render.attach_file_orientations.lock().unwrap().clone();
    assert_eq!(
        file_orientations,
        vec![VideoOrientationHint::from_degrees_cw(container_degrees)],
        "рендер замораживает «верх» ТЕМ ЖЕ значением, что ушло в контейнер"
    );
    assert_eq!(file_orientations, vec![hint_of(DeviceOrientation::LandscapeRight)]);
    assert_ne!(
        file_orientations[0],
        hint_of(DeviceOrientation::Portrait),
        "это не «верх» взвода, которого держится рендер без живой ориентации"
    );
    stop_and_wait_saved(&mut stand, 0);
}

#[test]
fn a_rotation_during_recording_is_deferred_not_an_error_and_nothing_is_resent_after_the_stop() {
    let mut stand = stand_with_settle();
    enter_video_and_wait_armed(&mut stand);
    record_and_wait(&mut stand);

    rotate(&mut stand, DeviceOrientation::LandscapeRight);
    wait_for_live_orientation_commands(&mut stand, 1);
    rotate(&mut stand, DeviceOrientation::PortraitUpsideDown);
    wait_for_live_orientation_commands(&mut stand, 2);
    let_service_settle(&mut stand);
    assert_eq!(
        live_orientation_log(&stand),
        vec![
            (
                hint_of(DeviceOrientation::LandscapeRight),
                VideoProbeCommandOutcome::DeferredWhileRecording
            ),
            (
                hint_of(DeviceOrientation::PortraitUpsideDown),
                VideoProbeCommandOutcome::DeferredWhileRecording
            ),
        ],
        "в записи рендер откладывает, а не применяет"
    );
    assert_eq!(stand.banner(), None, "отложенный поворот не ошибка: плашки нет");
    assert!(stand.report().state.video_recorder_recording, "запись идёт");
    assert_eq!(
        stand
            .render
            .status
            .lock()
            .unwrap()
            .video_probe_commands
            .deferred_while_recording,
        2,
        "рендер учитывает отложенные отдельно от применённых"
    );

    stop_and_wait_saved(&mut stand, 0);
    let_service_settle(&mut stand);
    assert_eq!(
        live_orientation_count(&stand),
        2,
        "после стопа приложение ничего не пересылает"
    );
    assert_eq!(arms(&stand), 1, "поворот в записи не перевзводит и после неё");

    // Последнее значение не потеряно: то же самое повторно не уходит, а новое — уходит и применяется в покое.
    rotate(&mut stand, DeviceOrientation::PortraitUpsideDown);
    let_service_settle(&mut stand);
    assert_eq!(live_orientation_count(&stand), 2);
    rotate(&mut stand, DeviceOrientation::Portrait);
    wait_for_live_orientation_commands(&mut stand, 3);
    assert_eq!(
        live_orientation_log(&stand).last().cloned(),
        Some((hint_of(DeviceOrientation::Portrait), VideoProbeCommandOutcome::Applied))
    );
}

#[test]
fn a_path_without_stabilization_never_gets_an_orientation_the_render_would_reject() {
    let mut stand = stand_with_settle();
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Off,
        )));
    enter_video_and_wait_armed_without_setup_check(&mut stand);
    rotate(&mut stand, DeviceOrientation::LandscapeRight);
    rotate(&mut stand, DeviceOrientation::PortraitUpsideDown);
    let_service_settle(&mut stand);
    assert_eq!(
        live_orientation_count(&stand),
        0,
        "у пути без стабилизации ориентация цепочку не определяет"
    );
    assert_eq!(
        stand.render.status.lock().unwrap().video_probe_commands.rejected,
        0,
        "рендеру не посылали то, что он отверг бы"
    );

    // Маркер: со стабилизацией (перевзвод) поворот доходит.
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Standard,
        )));
    stand.pump_until("перевзвод со стабилизацией", |s| arms(s) == 2);
    rotate(&mut stand, DeviceOrientation::LandscapeLeft);
    wait_for_live_orientation_commands(&mut stand, 1);
}

/// Вход в `VIDEO`: превью взведено (проверка полного видеорежима камеры здесь не нужна — стабилизация выключена).
fn enter_video_and_wait_armed_without_setup_check(stand: &mut ScreenStand) {
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.pump_until("превью видео взведено", |s| arms(s) == 1);
}

// ---- Факты горизонта: рендер -> приложение -> экран ----------------------------------------------------------------

/// Публикует в статусе фейкового рендера диагностику видеопробы с этими фактами горизонта. Фазу пути фейк выводит сам
/// из журнала команд (взвод/снятие), поэтому здесь её не задают.
fn publish_horizon(stand: &ScreenStand, horizon: Option<VideoHorizonFacts>) {
    let roll = horizon.map(|facts| AppliedDisplayRoll {
        screen_clockwise_rad: facts.counter_rotation_rad as f32,
        zoom: 1.1,
    });
    let probe = VideoProbeSinkDiagnostics {
        horizon,
        display_roll: roll,
        ..VideoProbeSinkDiagnostics::default()
    };
    stand.render.status.lock().unwrap().backend.viewfinder = Some(viewfinder_with_probe(probe));
}

fn at_limit(residual_deg: f64) -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: 0.2,
        file_tilt_rad: Some(residual_deg.to_radians()),
        leveling: HorizonLeveling::AtLimit {
            residual_roll_rad: residual_deg.to_radians(),
        },
        missing_reference: false,
    }
}

fn level() -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: 0.2,
        file_tilt_rad: Some(0.0),
        leveling: HorizonLeveling::Level,
        missing_reference: false,
    }
}

fn missing_reference() -> VideoHorizonFacts {
    VideoHorizonFacts {
        counter_rotation_rad: 0.0,
        file_tilt_rad: None,
        leveling: HorizonLeveling::Level,
        missing_reference: true,
    }
}

/// Формат стенда — 4K30. `Horizon` в 4K доступен только до 30 к/с (решение владельца 10.12.2026), а у стенда по
/// умолчанию 4K60: без этого владелец настроек отвергнет `Horizon`.
fn use_4k30(stand: &ScreenStand) {
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps30)));
}

fn choose_horizon(stand: &ScreenStand) {
    stand
        .store
        .apply(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
            StabilizationMode::Horizon,
        )));
}

fn enter_video_horizon(stand: &mut ScreenStand) {
    use_4k30(stand);
    choose_horizon(stand);
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    stand.pump_until("превью видео взведено со стабилизацией Horizon", |s| arms(s) == 1);
}

/// Крутит кадры экрана заданное время (дебаунс экрана идёт по времени кадров, не по часам теста).
fn frames_for(stand: &mut ScreenStand, frames: usize) {
    for _ in 0..frames {
        stand.ui_frames(1);
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn indicator_status(stand: &ScreenStand) -> Option<HorizonLevelStatus> {
    stand.horizon_reading().map(|reading| reading.status)
}

#[test]
fn the_indicator_follows_what_the_render_published_through_the_screen_debounce() {
    let mut stand = stand_with_settle();
    enter_video_horizon(&mut stand);
    assert_eq!(indicator_status(&stand), None, "рендер фактов не публиковал: линии нет");

    // Ровно: одно и то же значение устойчиво много кадров.
    publish_horizon(&stand, Some(level()));
    frames_for(&mut stand, 60);
    assert_eq!(indicator_status(&stand), Some(HorizonLevelStatus::Level));

    // Предел: ТЕ ЖЕ значения каждый кадр (приложение шлёт только первое), а экран сам досчитывает удержание.
    let limit = at_limit(7.0);
    publish_horizon(&stand, Some(limit));
    frames_for(&mut stand, 3);
    assert_eq!(
        indicator_status(&stand),
        Some(HorizonLevelStatus::Level),
        "дебаунс: сразу после первого кадра предел не подтверждён"
    );
    frames_for(&mut stand, 60);
    assert_eq!(indicator_status(&stand), Some(HorizonLevelStatus::AtLimit));
    let reading = stand.horizon_reading().expect("линия есть");
    assert!(
        (f64::from(reading.file_tilt_rad.expect("наклон есть")) - 7.0_f64.to_radians()).abs() < 1e-5,
        "остаток дошёл именно из рендера"
    );
    assert_eq!(
        stand.horizon_counters().facts_sent,
        2,
        "устойчивое значение отправлено один раз, а не каждый кадр"
    );

    // Нет опоры: свой вид, сразу и без дебаунса.
    publish_horizon(&stand, Some(missing_reference()));
    frames_for(&mut stand, 3);
    assert_eq!(indicator_status(&stand), Some(HorizonLevelStatus::NoReference));

    // Рендер снова говорит «ровно» — экран выходит из предела (меняем фейк — меняется экран).
    publish_horizon(&stand, Some(level()));
    frames_for(&mut stand, 80);
    assert_eq!(indicator_status(&stand), Some(HorizonLevelStatus::Level));

    // Путь снят выходом из VIDEO (рендер мог оставить старые факты в статусе): факты потеряны, линия пропадает.
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Photo));
    stand.pump_until("путь снят", |s| disarms(s) == 1);
    frames_for(&mut stand, 3);
    assert_eq!(indicator_status(&stand), None);
    assert_eq!(
        stand.horizon_counters().lost_sent,
        1,
        "потеря сообщена экрану ровно один раз"
    );
}

#[test]
fn facts_do_not_reach_the_screen_outside_video_horizon() {
    let mut stand = stand_with_settle();
    use_4k30(&stand);
    // VIDEO со стабилизацией `Standard`: путь взведён, рендер публикует факты, но индикатор уровня экрану не нужен.
    enter_video_and_wait_armed_at(&mut stand, VideoFps::Fps30);
    publish_horizon(&stand, Some(at_limit(9.0)));
    frames_for(&mut stand, 40);
    assert_eq!(
        stand.horizon_counters().facts_sent,
        0,
        "вне Horizon факты экрану не отправляются"
    );
    assert_eq!(indicator_status(&stand), None);

    // Положительный маркер: переключив стабилизацию на Horizon (перевзвод), экран получает ровно те же факты.
    choose_horizon(&stand);
    stand.pump_until("перевзвод под Horizon", |s| arms(s) == 2);
    frames_for(&mut stand, 80);
    assert_eq!(stand.horizon_counters().facts_sent, 1);
    assert_eq!(indicator_status(&stand), Some(HorizonLevelStatus::AtLimit));
}
