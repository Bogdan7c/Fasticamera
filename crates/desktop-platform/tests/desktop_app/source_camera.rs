//! Настольная сборка с источником кадров (`sim-08`): то же приложение, камера — подставная живая, кадры идут через
//! буферы видеокарты до экрана, жесты доходят до движка, настройки материала действуют только на прогон.

use std::sync::Arc;
use std::time::{Duration, Instant};

use app_config::{CURRENT_SCHEMA_VERSION, settings_snapshot_text};
use camera_source::{CameraSource, EndOfMaterial, SourceEvent, SourceSettings};
use desktop_platform::agent::command::AgentCommand;
use desktop_platform::agent::session::{AgentReply, AgentSession};
use desktop_platform::app::display::HeadlessWindow;
use desktop_platform::app::launch::{DesktopApp, launch_desktop_app_in};
use desktop_platform::storage::{DataRoot, DesktopDirectories};
use fasticamera::scene_platform::look_snapshot_text;
use gpu_vulkan::swapchain::ScreenImage;
use look_contract::{GlobalKnob, LookKnob, LookRecipe, LookSettings, ToneBaseModel};
use serde_json::json;
use settings_contract::{AppSettings, FrontMirror};
use shell_contract::thermal::ThermalStatus;

use super::live_source::{LiveSource, StubTransport, TransportCommand};
use super::support::{
    DataDir, SNAPSHOT_TIMEOUT, WITHDRAW_TIMEOUT, click, gpu_turn, headless_options, journal_lines,
    launch_and_show_with, launch_headless_with, pixel, points, save_preview, snapshot_at_rest, stop, yellow_pixels,
};

/// Сколько ждать кадра источника на экране и действия движка: первые пайплайны камеры собираются на лету.
const LIVE_DEADLINE: Duration = Duration::from_secs(60);
/// Насколько красный канал красного кадра выше остальных.
const RED_MARGIN: u8 = 40;
/// Пункт SETTINGS в меню фото-режима, когда камера есть (пунктов больше, чем при «Camera unavailable»).
const MENU_SETTINGS_WITH_CAMERA: (f32, f32) = (846.0, 2043.0);
/// Строка переключателя «Mirror front camera» на главной странице настроек.
const MIRROR_TOGGLE_AREA: (u32, u32, u32, u32) = (860, 610, 1010, 700);

/// Цвет середины видоискателя.
fn viewfinder_color(image: &ScreenImage) -> [u8; 3] {
    let (x, y) = points::VIEWFINDER_CENTER;
    pixel(image, x as u32, y as u32)
}

fn is_red(image: &ScreenImage) -> bool {
    let [red, green, blue] = viewfinder_color(image);
    red > green.saturating_add(RED_MARGIN) && red > blue.saturating_add(RED_MARGIN)
}

/// Кадр есть (не чёрный), а цвета в нём нет.
fn is_gray_frame(image: &ScreenImage) -> bool {
    let [red, green, blue] = viewfinder_color(image);
    red > RED_MARGIN && red.abs_diff(green) < RED_MARGIN / 4 && red.abs_diff(blue) < RED_MARGIN / 4
}

/// Место крайней правой подписи капсулы зума: при 1× в ней три подписи (`.6 1× 2`) и место пустое, при `0.6×`
/// капсула выстраивается заново и сюда встаёт белая `2`.
const ZOOM_THIRD_LABEL_AREA: (u32, u32, u32, u32) = (700, 1765, 750, 1815);

fn white_pixels(image: &ScreenImage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> usize {
    (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(image, x, y).iter().all(|channel| *channel > 200))
        .count()
}

/// Снимает экран, пока `accept` его не примет.
fn wait_for_screen(app: &DesktopApp, what: &str, accept: impl Fn(&ScreenImage) -> bool) -> Arc<ScreenImage> {
    let started = Instant::now();
    loop {
        let image = app.control.snapshot(SNAPSHOT_TIMEOUT).expect("снимок экрана");
        if accept(&image) {
            return image;
        }
        if started.elapsed() > LIVE_DEADLINE {
            save_preview("source_timeout", &image);
            panic!(
                "на экране так и не появилось: {what}; середина {:?}; пометки {:?}",
                viewfinder_color(&image),
                app.notices().snapshot()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < LIVE_DEADLINE, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn agent(app: &DesktopApp) -> AgentSession {
    AgentSession::new(Arc::clone(&app.control), app.prompts.clone(), app.journal.clone()).with_hooks(app.agent_hooks())
}

fn refusal(agent: &AgentSession, command: &str) -> String {
    let command = AgentCommand::parse(command).expect("команда разбирается");
    agent.execute(&command).expect_err("отказ").to_string()
}

fn report(agent: &AgentSession, command: &str) -> serde_json::Value {
    let command = AgentCommand::parse(command).expect("команда разбирается");
    match agent.execute(&command) {
        Ok(AgentReply::Report(report)) => report,
        other => panic!("команда {command:?} ответила {other:?}"),
    }
}

#[test]
fn the_agent_drives_the_transport_of_a_recorded_source() {
    let _turn = gpu_turn();
    let data = DataDir::new("source-transport");
    let transport = Arc::new(StubTransport::default());
    let source = Arc::new(LiveSource::new().with_transport(Arc::clone(&transport)));
    let app = launch_headless_with(&data, Some(source));
    let agent = agent(&app);

    for command in [
        "restart",
        "repeat off",
        "repeat on",
        "pause",
        "resume",
        "step 3",
        "speed 4",
        "speed max",
        "freeze",
        "unfreeze",
        "step-exact",
    ] {
        let reply = agent.execute(&AgentCommand::parse(command).expect("команда"));
        assert!(matches!(reply, Ok(AgentReply::Done)), "{command}: {reply:?}");
    }
    assert_eq!(
        transport.commands(),
        [
            TransportCommand::Restart,
            TransportCommand::AtEnd(EndOfMaterial::HoldLastFrame),
            TransportCommand::AtEnd(EndOfMaterial::Repeat),
            TransportCommand::Pause,
            TransportCommand::Resume,
            TransportCommand::StepStill(3),
            TransportCommand::Speed(4.0),
            TransportCommand::Unlimited,
            TransportCommand::FreezeTime,
            TransportCommand::UnfreezeTime,
            TransportCommand::StepFrozen,
        ]
    );

    let status = report(&agent, "playback");
    assert_eq!(status["state"], "holding_last_frame", "{status}");
    assert_eq!((&status["lap"], &status["frame"]), (&json!(3), &json!(119)), "{status}");
    assert_eq!(
        (&status["pace"], &status["still_repeats"], &status["time_frozen"]),
        (&json!(1.0), &json!(4), &json!(false)),
        "{status}"
    );
    stop(app);
}

#[test]
fn a_live_source_feeds_the_viewfinder_and_says_it_cannot_restart() {
    let _turn = gpu_turn();
    let data = DataDir::new("live-source");
    let source = Arc::new(LiveSource::new());
    let Some(app) = launch_and_show_with(&data, source.clone()) else {
        return;
    };

    // Кадр источника на экране — красный, а не «Camera unavailable».
    let first = wait_for_screen(&app, "красный кадр источника", is_red);
    save_preview("source_viewfinder", &first);
    // Видоискатель идёт: следующие кадры другой яркости.
    wait_for_screen(&app, "смена кадра", |image| {
        is_red(image) && viewfinder_color(image) != viewfinder_color(&first)
    });
    assert!(source.control.open_camera().is_some(), "движок открыл камеру источника");

    let agent = agent(&app);
    for command in ["restart", "playback", "repeat off", "pause", "speed 2", "step-exact"] {
        let refused = refusal(&agent, command);
        assert!(refused.contains("источник не умеет"), "{command}: {refused}");
    }
    assert!(app.transport().is_none());
    let lines = journal_lines(&app);
    assert!(
        lines.iter().any(|line| line["service"] == "source"
            && line["call"] == "describe"
            && line["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("fake_live"))),
        "журнал прогона называет источник"
    );
    assert!(
        !lines.iter().any(|line| line["service"] == "camera"),
        "отказа «камеры нет» не было"
    );
    stop(app);
}

#[test]
fn a_wheel_pinch_zooms_on_screen_and_reaches_the_engine() {
    let _turn = gpu_turn();
    let data = DataDir::new("source-zoom");
    let source = Arc::new(LiveSource::new());
    let Some(app) = launch_and_show_with(&data, source.clone()) else {
        return;
    };
    let before = wait_for_screen(&app, "красный кадр источника", is_red);
    let main_camera = source.control.open_camera().expect("камера открыта");
    assert_eq!(
        white_pixels(&before, ZOOM_THIRD_LABEL_AREA),
        0,
        "при 1× третьей подписи там нет"
    );

    let agent = agent(&app);
    let (x, y) = points::VIEWFINDER_CENTER;
    // Пальцы сводятся: отдаление ниже 1× — это уже другой объектив, сверхширик, и его открывает движок.
    let wheel = AgentCommand::parse(&format!("wheel {x} {y} -3")).expect("команда");
    let started = Instant::now();
    // Щипки идут, пока движок не сменит камеру (между камерами он на миг никакую не держит).
    while source.control.open_camera().as_ref() == Some(&main_camera) || source.control.open_camera().is_none() {
        assert!(started.elapsed() < LIVE_DEADLINE, "щипок не дошёл до движка");
        agent.execute(&wheel).expect("щипок");
    }
    let after = wait_for_screen(
        &app,
        "капсула зума показывает новый коэффициент",
        |image| white_pixels(image, ZOOM_THIRD_LABEL_AREA) > 0,
    );
    save_preview("source_zoom_after", &after);
    stop(app);
}

#[test]
fn material_settings_act_for_the_run_and_the_pc_ones_stay_as_they_were() {
    let _turn = gpu_turn();
    let data = DataDir::new("source-settings");
    let pc_settings = serde_json::to_vec(&json!({
        "schema_version": CURRENT_SCHEMA_VERSION,
        "settings": AppSettings::default(),
    }))
    .expect("настройки ПК");
    std::fs::write(data.path().join("settings.json"), &pc_settings).expect("настройки ПК записаны");
    let mut phone = AppSettings::default();
    phone.photo.mirror_front = FrontMirror::LikePreview;
    let recipe = LookRecipe {
        base: ToneBaseModel::Aces,
        // Насыщенность в минимуме: вид материала виден на экране — красный кадр становится серым.
        settings: LookSettings::NEUTRAL.with_knob(GlobalKnob::Saturation, LookKnob::new(-1.0).expect("ручка")),
    };
    let source = Arc::new(LiveSource::new().with_settings(SourceSettings {
        app_settings: Some(settings_snapshot_text(&phone, &[]).expect("снимок настроек")),
        look: look_snapshot_text(&recipe, &data.path().join("absent-presets.json")),
        white: None,
    }));
    let Some(app) = launch_and_show_with(&data, source.clone()) else {
        return;
    };
    wait_for_screen(&app, "серый кадр источника с видом материала", is_gray_frame);

    let notices = report(&agent(&app), "notices");
    assert!(
        notices
            .as_array()
            .expect("список пометок")
            .iter()
            .any(|notice| notice["key"] == "settings.photo.mirror_front" && notice["kind"] == "mismatch"),
        "{notices}"
    );
    // Экран настроек показывает значение из материала.
    click(&app.control, points::CONTROLS_MENU);
    click(&app.control, MENU_SETTINGS_WITH_CAMERA);
    let page = snapshot_at_rest(&app.control);
    save_preview("source_settings_page", &page);
    assert!(
        yellow_pixels(&page, MIRROR_TOGGLE_AREA) > 500,
        "переключатель из настроек материала включён"
    );
    stop(app);

    assert_eq!(
        std::fs::read(data.path().join("settings.json")).expect("настройки ПК"),
        pc_settings,
        "настройки ПК не переписаны"
    );
    // Вид материала показан без записи в общий файл пресетов.
    let presets = std::fs::read_to_string(data.path().join("look-presets.json")).unwrap_or_default();
    assert!(
        !presets.contains("-1.0"),
        "вид материала в пресеты владельца не записан: {presets}"
    );
}

#[test]
fn the_source_survives_the_surface_leaving_and_coming_back() {
    let _turn = gpu_turn();
    let data = DataDir::new("source-surface");
    let source = Arc::new(LiveSource::new());
    let Some(app) = launch_and_show_with(&data, source.clone()) else {
        return;
    };
    wait_for_screen(&app, "красный кадр источника", is_red);
    app.control.withdraw_screen(WITHDRAW_TIMEOUT).expect("экран убран");
    let offered = source.frames_offered();

    app.control
        .show_screen(Box::new(HeadlessWindow))
        .expect("экран вернулся");

    wait_for_screen(&app, "кадр после возвращения", is_red);
    wait_until("новые кадры источника", || {
        source.frames_offered() > offered + 5
    });
    stop(app);
}

#[test]
fn source_services_and_events_reach_the_application_scenarios() {
    let _turn = gpu_turn();
    let data = DataDir::new("source-services");
    let source = Arc::new(LiveSource::new().with_thermal());
    let Some(app) = launch_and_show_with(&data, source.clone()) else {
        return;
    };

    let run = report(&agent(&app), "scenario platform");
    assert_eq!(run["result"]["scenario"], "platform", "{run}");
    let text = run["result"].to_string();
    assert!(
        text.contains("\"registered\""),
        "слушатель нагрева есть, когда нагрев даёт источник: {text}"
    );

    assert!(
        source.emit(SourceEvent::Thermal(ThermalStatus::Severe)),
        "получатель подключён"
    );
    assert!(
        journal_lines(&app).iter().any(|line| line["service"] == "source"
            && line["call"] == "event"
            && line["outcome"] == "done"
            && line["detail"].as_str().is_some_and(|detail| detail.contains("Severe"))),
        "событие нагрева принято очередью приложения"
    );
    let described: &dyn CameraSource = source.as_ref();
    assert_eq!(described.describe().kind, "fake_live");
    stop(app);
}

#[test]
fn a_launch_into_a_prepared_run_folder_writes_its_journal_there() {
    let _turn = gpu_turn();
    let data = DataDir::new("prepared-run");
    let directories = DesktopDirectories::prepare(&DataRoot::Explicit(data.path().to_path_buf())).expect("папки");
    let run_dir = directories.create_run_dir().expect("папка прогона");
    let source = Arc::new(LiveSource::new());

    let app = launch_desktop_app_in(&headless_options(&data, Some(source)), run_dir.clone()).expect("запуск");

    assert_eq!(app.run_dir, run_dir);
    assert!(
        journal_lines(&app).iter().any(|line| line["call"] == "describe"),
        "журнал прогона лежит в готовой папке"
    );
    let runs = std::fs::read_dir(&directories.runs_root)
        .expect("папки прогонов")
        .count();
    assert_eq!(runs, 1, "вторая папка прогона не заводится");
    stop(app);
}
