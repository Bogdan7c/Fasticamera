//! Тесты вердиктов шагов сценария `video`: для каждого вердикта — сходящееся и расходящееся наблюдение.

use std::sync::Arc;
use std::time::Instant;

use camera_contract::ids::LensFacing;
use camera_contract::zoom::ZoomCatalog;
use camera_screen::CameraPresence;
use render_loop::viewfinder::{VideoPathPhase, VideoProbeColorMode, VideoProbeTargetExtent, VideoViewAssistMode};
use settings_contract::VideoSettings;
use shell_contract::clock::MonotonicNanos;
use shell_contract::touch::TouchPhase;
use video_contract::{PipGeometry, VideoColorProfile, VideoFps, VideoResolution};

use super::super::video_ui_smoke_obs::{ProbeObs, ScreenSlice, TickObs};
use super::super::video_ui_smoke_view::{PillView, PipView, VideoUiView};
use super::super::zoom_test_support::quiet_standby;
use super::super::zoom_views::EngineView;
use super::*;
use crate::camera_screen_source::{ModeKind, PanelKind, Presence, ScreenStateSnapshot, ShutterPlacement, ZoomView};
use crate::camera_screen_video::VideoIntentCounters;

fn snapshot(activity: ShutterActivity, recorder_recording: bool) -> ScreenStateSnapshot {
    ScreenStateSnapshot {
        panel: PanelKind::Closed,
        lock_plaque: Presence::Hidden,
        focus_indicator: Presence::Hidden,
        exposure_steps: 0,
        mode: ModeKind::Video,
        shutter_placement: ShutterPlacement::Visible,
        shutter_activity: activity,
        zoom: ZoomView {
            ratio_milli: 1_000,
            facing: LensFacing::Back,
            wheel_open: false,
            gliding: false,
        },
        safe_area: shell_contract::safe_area::SafeAreaInsets::NONE,
        white: crate::camera_screen_white_view::WhiteView::starting(),
        settings_open: false,
        settings_in_video: false,
        video_recorder_recording: recorder_recording,
        video_storage_unavailable: false,
        video_problem_raised: false,
    }
}

fn ui_4k60_sdr() -> VideoUiView {
    VideoUiView {
        pill: PillView {
            format_label: "4K · 60".to_owned(),
            effective_resolution: VideoResolution::Uhd4K,
            effective_fps: VideoFps::Fps60,
            fps_clamped_from: None,
            color_tag: None,
            view_assist_active: false,
        },
        pip: PipView {
            enabled: false,
            geometry: PipGeometry::default(),
            center_surface_fraction: None,
        },
        live: VideoSettings {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            color: VideoColorProfile::Sdr8Rec709,
            ..VideoSettings::default()
        },
        page: None,
    }
}

fn probe(phase: VideoPathPhase, builds: u64) -> ProbeObs {
    ProbeObs {
        phase,
        path_builds: builds,
        front_doubled_frames: 0,
        color_mode: Some(VideoProbeColorMode::Sdr8),
        extent: Some(VideoProbeTargetExtent {
            width: 3840,
            height: 2160,
        }),
        view_assist: VideoViewAssistMode::FlatLog,
        encoder_attached: phase == VideoPathPhase::Recording,
        paused: false,
        frames_composed: 0,
        capture_still: None,
    }
}

fn obs(activity: ShutterActivity, recording: bool, probe: ProbeObs, sessions: u64, accepted: u64) -> TickObs {
    let catalog = Arc::new(ZoomCatalog::default());
    TickObs {
        screen: ScreenSlice {
            state: snapshot(activity, recording),
            presence: CameraPresence::Live,
            video: VideoIntentCounters {
                accepted,
                ..VideoIntentCounters::default()
            },
        },
        ui: Some(ui_4k60_sdr()),
        engine: EngineView {
            streaming: true,
            active: None,
            catalog: Arc::clone(&catalog),
            measured_fps: Some(60.0),
            standby: quiet_standby(catalog),
        },
        sessions_configured: sessions,
        stream_fps: Some(60),
        engine_facing: Some(LensFacing::Back),
        probe: Some(probe),
        clip_uris: Vec::new(),
        still_uris: Vec::new(),
        shows_live: true,
        surface: None,
        now: Instant::now(),
        ts: MonotonicNanos::from_nanos(1),
    }
}

fn armed_obs() -> TickObs {
    obs(ShutterActivity::Idle, false, probe(VideoPathPhase::Armed, 5), 3, 0)
}

#[test]
fn armed_spec_matches_the_plan_and_each_mismatch_is_named() {
    let observation = armed_obs();
    let ui = observation.ui.clone().expect("ui");
    let armed = observation.probe.clone().expect("probe");
    assert_eq!(armed_spec_verdict(&armed, &ui, Some(60)), Ok(()));

    let disarmed = ProbeObs {
        phase: VideoPathPhase::Disarmed,
        ..armed.clone()
    };
    assert!(
        armed_spec_verdict(&disarmed, &ui, Some(60))
            .unwrap_err()
            .contains("не взведён")
    );

    let wrong_size = ProbeObs {
        extent: Some(VideoProbeTargetExtent {
            width: 1920,
            height: 1080,
        }),
        ..armed.clone()
    };
    assert!(
        armed_spec_verdict(&wrong_size, &ui, Some(60))
            .unwrap_err()
            .contains("размер")
    );

    let wrong_color = ProbeObs {
        color_mode: Some(VideoProbeColorMode::LogAcescct10),
        ..armed.clone()
    };
    assert!(
        armed_spec_verdict(&wrong_color, &ui, Some(60))
            .unwrap_err()
            .contains("цвет")
    );

    assert!(armed_spec_verdict(&armed, &ui, Some(30)).unwrap_err().contains("к/с"));
}

#[test]
fn record_press_that_only_attaches_the_encoder_is_accepted() {
    let before = armed_obs();
    let base = StartBaseline::of(&before, before.probe.as_ref().expect("probe"));
    // Нажали, ответа ещё нет: ждём.
    assert_eq!(start_verdict(&base, &before), StartVerdict::Waiting);
    // Кодер прикреплён, команда принята, камера и путь не тронуты.
    let running = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        3,
        1,
    );
    assert_eq!(start_verdict(&base, &running), StartVerdict::Recording);
}

#[test]
fn record_press_that_reconfigures_the_camera_or_rebuilds_the_path_fails() {
    let before = armed_obs();
    let base = StartBaseline::of(&before, before.probe.as_ref().expect("probe"));
    let reconfigured = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        4,
        1,
    );
    assert!(matches!(
        start_verdict(&base, &reconfigured),
        StartVerdict::Failed(reason) if reason.contains("sessions_configured 3 -> 4")
    ));
    let rebuilt = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 6),
        3,
        1,
    );
    assert!(matches!(
        start_verdict(&base, &rebuilt),
        StartVerdict::Failed(reason) if reason.contains("video_path_builds 5 -> 6")
    ));
}

#[test]
fn record_start_is_refused_when_the_recorder_refuses_or_never_confirms() {
    let before = armed_obs();
    let base = StartBaseline::of(&before, before.probe.as_ref().expect("probe"));
    let mut refused = armed_obs();
    refused.screen.video.refused = 1;
    assert!(matches!(
        start_verdict(&base, &refused),
        StartVerdict::Failed(reason) if reason.contains("отказов +1")
    ));
    // Запись идёт, но рекордер не подтвердил команду (accepted не вырос): картинка «записи» без ответа службы.
    let unconfirmed = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        3,
        0,
    );
    assert!(matches!(
        start_verdict(&base, &unconfirmed),
        StartVerdict::Failed(reason) if reason.contains("accepted")
    ));
    // Экран говорит «пишем», а рендер кодера не прикрепил: не запись.
    let screen_only = obs(ShutterActivity::Recording, true, probe(VideoPathPhase::Armed, 5), 3, 1);
    assert_eq!(start_verdict(&base, &screen_only), StartVerdict::Waiting);
}

#[test]
fn zoom_counts_only_when_it_reached_a_different_target_and_stopped_gliding() {
    let view = |ratio_milli, gliding| ZoomView {
        ratio_milli,
        facing: LensFacing::Back,
        wheel_open: false,
        gliding,
    };
    assert!(zoom_reached(1_000, 2_000, view(2_000, false)));
    assert!(!zoom_reached(1_000, 2_000, view(1_000, false)), "зум не сдвинулся");
    assert!(!zoom_reached(1_000, 2_000, view(1_500, true)), "переход ещё идёт");
    assert!(!zoom_reached(1_000, 2_000, view(1_700, false)), "не дошёл до цели");
    assert!(
        !zoom_reached(2_000, 2_000, view(2_000, false)),
        "цель совпала с исходным значением: не доказательство"
    );
}

#[test]
fn clip_run_presses_only_on_an_armed_path_and_demands_a_new_file_after_stop() {
    let mut run = ClipRun::new("record");
    let mut cmds = Cmds::default();

    // Путь не взведён: нажатия нет.
    let disarmed = obs(ShutterActivity::Idle, false, probe(VideoPathPhase::Disarmed, 5), 3, 0);
    assert_eq!(run.press_when_armed(&disarmed, &mut cmds, None), Ok(false));
    assert!(cmds.actions.is_empty());

    // Взведён под план: нажатие ушло, ожидания к файлу посчитаны по плану.
    assert_eq!(run.press_when_armed(&armed_obs(), &mut cmds, None), Ok(true));
    assert_eq!(cmds.actions.len(), 1);
    let expect = run.expectation().expect("ожидания к файлу");
    assert_eq!((expect.width, expect.height, expect.fps), (3840, 2160, 60));

    // Запись пошла.
    let mut recording = obs(
        ShutterActivity::Recording,
        true,
        probe(VideoPathPhase::Recording, 5),
        3,
        1,
    );
    assert_eq!(run.recording_started(&recording), Ok(true));
    run.press_stop(&recording, &mut cmds);
    assert_eq!(cmds.actions.len(), 2);

    // Стоп нажат, но нового файла в журнале нет — файл не сохранён.
    let mut stopped = obs(ShutterActivity::Idle, false, probe(VideoPathPhase::Armed, 5), 3, 2);
    assert_eq!(run.saved_clip(&stopped), None);
    // Файл появился, но путь не вернулся к «взведён»: превью не живо.
    stopped.clip_uris = vec!["content://media/external/video/media/1".to_owned()];
    stopped.probe = Some(probe(VideoPathPhase::Disarmed, 5));
    assert_eq!(run.saved_clip(&stopped), None);
    // Всё сошлось: новый файл, затвор в покое, путь взведён.
    stopped.probe = Some(probe(VideoPathPhase::Armed, 5));
    let clip = run.saved_clip(&stopped).expect("сохранённый ролик");
    assert_eq!(clip.uri, "content://media/external/video/media/1");
    assert_eq!(clip.expect.fps, 60);

    recording.clip_uris.clear();
}

#[test]
fn without_the_screen_hook_a_record_step_fails_instead_of_passing_blind() {
    let mut run = ClipRun::new("record");
    let mut cmds = Cmds::default();
    let mut blind = armed_obs();
    blind.ui = None;
    let reason = run.press_when_armed(&blind, &mut cmds, None).unwrap_err();
    assert!(reason.contains("video_ui"), "{reason}");
    assert!(cmds.actions.is_empty());
}

// ---- шаги поверх вердиктов -------------------------------------------------------------------------------------

use super::super::video_ui_smoke_steps_record::DualCamPip;
use super::super::video_ui_smoke_steps_settings::{EnterVideoMode, FormatPopover, SettingsDriver, SettingsVideoPass};
use super::super::video_ui_smoke_view::{RowOffer, SettingsPageView};
use camera_screen::settings_page::RowIntent;
use camera_screen::{ScreenAction, SettingsPage};

fn with_page(mut observation: TickObs, page: SettingsPage, rows: Vec<RowOffer>) -> TickObs {
    observation.ui.as_mut().expect("ui").page = Some(SettingsPageView { page, rows });
    observation.screen.state.settings_open = true;
    observation
}

fn open_row(page: SettingsPage) -> RowOffer {
    RowOffer {
        intent: RowIntent::Open(page),
        switch_on: None,
    }
}

#[test]
fn settings_driver_taps_only_offered_rows_and_advances_only_after_the_goal_is_observed() {
    let mut driver = SettingsDriver::sdr_aac_restore();
    let mut cmds = Cmds::default();
    // Открыть меню: действие уходит, но пока панель не открылась, к следующей операции не идём.
    assert_eq!(driver.poll(&armed_obs(), &mut cmds), Ok(false));
    assert_eq!(cmds.actions, vec![ScreenAction::ControlsMenuOpenRequested]);
    assert_eq!(driver.poll(&armed_obs(), &mut cmds), Ok(false));
    assert_eq!(cmds.actions.len(), 1, "пока нет подтверждения, повторного нажатия нет");
    // Меню открылось -> следующая операция: выбрать Settings.
    let mut menu = armed_obs();
    menu.screen.state.panel = PanelKind::ControlsMenu;
    assert_eq!(driver.poll(&menu, &mut cmds), Ok(false));
    assert_eq!(
        cmds.actions.len(),
        1,
        "подтверждение принято, нажатие следующей операции — на следующем тике"
    );
    assert_eq!(driver.poll(&menu, &mut cmds), Ok(false));
    assert_eq!(cmds.actions.len(), 2);
    // Главная страница открылась -> нажать строку Video.
    let main_without_video = with_page(armed_obs(), SettingsPage::Main, vec![open_row(SettingsPage::Denoise)]);
    assert_eq!(driver.poll(&main_without_video, &mut cmds), Ok(false));
    let refused = driver.poll(&main_without_video, &mut cmds).unwrap_err();
    assert!(refused.contains("не предлагает нужной строки"), "{refused}");
    // Страница без нужной строки не приводит к выдуманному изменению: действий не прибавилось.
    assert_eq!(cmds.actions.len(), 2);
}

#[test]
fn settings_driver_issues_the_row_action_the_page_offers() {
    let mut driver = SettingsDriver::sdr_aac_restore();
    let mut cmds = Cmds::default();
    // Проходим меню (две операции) подтверждениями.
    let mut menu = armed_obs();
    menu.screen.state.panel = PanelKind::ControlsMenu;
    driver.poll(&armed_obs(), &mut cmds).expect("меню");
    driver.poll(&menu, &mut cmds).expect("подтверждение меню");
    driver.poll(&menu, &mut cmds).expect("Settings");
    let main = with_page(armed_obs(), SettingsPage::Main, vec![open_row(SettingsPage::Video)]);
    driver.poll(&main, &mut cmds).expect("подтверждение Settings");
    cmds.actions.clear();
    driver.poll(&main, &mut cmds).expect("нажатие строки Video");
    assert_eq!(
        cmds.actions,
        vec![ScreenAction::SettingsPagePushed(SettingsPage::Video)]
    );
}

#[test]
fn enter_video_mode_is_done_only_when_the_armed_path_matches_the_plan() {
    let mut step = EnterVideoMode::new();
    let mut cmds = Cmds::default();
    assert_eq!(step.poll(&armed_obs(), &mut cmds), Poll::Wait);
    assert_eq!(cmds.actions.len(), 1, "режим VIDEO выбран действием экрана");

    let mut not_armed = armed_obs();
    not_armed.probe = Some(probe(VideoPathPhase::Disarmed, 5));
    assert_eq!(step.poll(&not_armed, &mut cmds), Poll::Wait);

    let mut photo = armed_obs();
    photo.screen.state.mode = ModeKind::Photo;
    assert_eq!(step.poll(&photo, &mut cmds), Poll::Wait);

    assert!(matches!(step.poll(&armed_obs(), &mut cmds), Poll::Done(detail) if detail.contains("4K · 60")));

    let mut blind = armed_obs();
    blind.ui = None;
    assert!(matches!(step.poll(&blind, &mut cmds), Poll::Fail(reason) if reason.contains("video_ui")));
}

#[test]
fn format_popover_step_selects_4k60_sdr_and_waits_for_the_armed_path() {
    let mut step = FormatPopover::new();
    let mut cmds = Cmds::default();
    assert_eq!(step.poll(&armed_obs(), &mut cmds), Poll::Wait);
    assert_eq!(cmds.actions, vec![ScreenAction::VideoFormatPillTapped]);
    cmds.actions.clear();
    let mut popover = armed_obs();
    popover.screen.state.panel = PanelKind::VideoFormatPopover;
    assert_eq!(step.poll(&popover, &mut cmds), Poll::Wait);
    assert_eq!(cmds.actions.len(), 4, "разрешение, частота, цвет и закрытие поповера");
    // Поповер закрыт, но живые настройки не 4K/60: шаг НЕ пройден.
    let mut wrong = armed_obs();
    wrong.ui.as_mut().expect("ui").live.resolution = VideoResolution::P1080;
    assert_eq!(step.poll(&wrong, &mut cmds), Poll::Wait);
    // Живые настройки верны, но путь взведён под другой размер: шаг НЕ пройден.
    let mut wrong_path = armed_obs();
    wrong_path.probe.as_mut().expect("probe").extent = Some(VideoProbeTargetExtent {
        width: 1920,
        height: 1080,
    });
    assert_eq!(step.poll(&wrong_path, &mut cmds), Poll::Wait);
    assert!(matches!(step.poll(&armed_obs(), &mut cmds), Poll::Done(_)));
}

#[test]
fn settings_pass_step_fails_when_the_hook_is_absent_and_waits_for_the_driver() {
    let mut step = SettingsVideoPass::new();
    let mut cmds = Cmds::default();
    assert_eq!(step.poll(&armed_obs(), &mut cmds), Poll::Wait);
    assert_eq!(cmds.actions, vec![ScreenAction::ControlsMenuOpenRequested]);
    let mut blind = armed_obs();
    blind.ui = None;
    assert!(matches!(step.poll(&blind, &mut cmds), Poll::Fail(reason) if reason.contains("video_ui")));
}

#[test]
fn dual_cam_step_enables_via_the_top_bar_action_and_refuses_a_60_fps_plan() {
    let mut step = DualCamPip::new();
    let mut cmds = Cmds::default();
    assert_eq!(step.poll(&armed_obs(), &mut cmds), Poll::Wait);
    assert_eq!(
        cmds.actions,
        vec![ScreenAction::DualCamToggled(video_contract::DualCamToggle::On)]
    );
    // Карточка не включилась: ждём.
    assert_eq!(step.poll(&armed_obs(), &mut cmds), Poll::Wait);
    // Включилась, но плашка обещает 60 к/с: Dual-Cam пишет только 24/30 -> провал, а не молчаливый проход.
    let mut sixty = armed_obs();
    {
        let ui = sixty.ui.as_mut().expect("ui");
        ui.pip.enabled = true;
        ui.live.dual_cam.enabled = video_contract::DualCamToggle::On;
        ui.pip.center_surface_fraction = Some((0.8, 0.2));
    }
    assert!(matches!(step.poll(&sixty, &mut cmds), Poll::Fail(reason) if reason.contains("Dual-Cam")));
}

#[test]
fn dual_cam_drag_is_a_real_touch_sequence_that_must_move_the_card() {
    let mut step = DualCamPip::new();
    let mut cmds = Cmds::default();
    let mut enabled = armed_obs();
    {
        let ui = enabled.ui.as_mut().expect("ui");
        ui.pip.enabled = true;
        ui.live.dual_cam.enabled = video_contract::DualCamToggle::On;
        ui.pip.center_surface_fraction = Some((0.8, 0.2));
        ui.pill.effective_fps = VideoFps::Fps30;
    }
    assert_eq!(step.poll(&enabled, &mut cmds), Poll::Wait); // включение
    assert_eq!(step.poll(&enabled, &mut cmds), Poll::Wait); // карточка видна -> к жесту
    cmds.actions.clear();
    let mut tick = enabled.clone();
    let mut phases = Vec::new();
    // Прогоняем тики со сдвигом времени, пока жест выдаёт образцы; без смещения карточки шаг не идёт дальше.
    for step_index in 0..30_u32 {
        tick.now = enabled.now + TOUCH_STEP_GAP * (step_index + 1);
        let mut round = Cmds::default();
        assert_eq!(step.poll(&tick, &mut round), Poll::Wait);
        phases.extend(round.touches.iter().map(|(phase, _)| *phase));
    }
    assert_eq!(phases.first(), Some(&TouchPhase::Began));
    assert!(phases.contains(&TouchPhase::Moved));
    assert_eq!(phases.last(), Some(&TouchPhase::Ended));
    assert!(
        !phases.contains(&TouchPhase::Cancelled),
        "жест не отменяется, и шаг не идёт дальше, пока карточка не сдвинулась"
    );
}
