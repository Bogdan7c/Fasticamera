//! Камера симулятора без окна, целиком: синтетическая сцена открывается сокетом, видна на снимке, сменяется, пометки
//! и воспроизведение читаются, повтор выключается и «сначала» снова запускает сцену.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::time::Duration;

use fasticamera_desktop::cli::{SceneSelection, SimulatorArgs};
use fasticamera_desktop::test_dirs::ScratchDir;
use support::scenes::write_scene;
use support::{
    FIRST_FRAME_DEADLINE, InProcessApp, Region, count_brighter_than, gpu_turn, poll_until, start_headless_with,
};

/// Полоса видоискателя: середина экрана, без кнопок сверху и снизу.
const VIEWFINDER_BAND: (u32, u32) = (900, 1300);
/// Ярче этого в видоискателе — картинка сцены: без камеры там чёрный фон.
const PICTURE_THRESHOLD: u8 = 24;

/// Ждёт, пока `playback` не ответит состоянием, которое принимает `accept`.
fn wait_playback(app: &InProcessApp, what: &str, accept: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    let mut last = serde_json::Value::Null;
    poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(100), || {
        last = app.command("playback");
        accept(&last["report"]).then(|| last["report"].clone())
    })
    .unwrap_or_else(|| panic!("не дождались: {what}; последний ответ {last}"))
}

/// Сколько пикселей видоискателя светлые.
fn picture_pixels(app: &InProcessApp, name: &str) -> usize {
    let image = app.snapshot(name);
    count_brighter_than(
        &image,
        Region::band(&image, VIEWFINDER_BAND.0, VIEWFINDER_BAND.1),
        PICTURE_THRESHOLD,
    )
}

#[test]
fn scene_opens_plays_repeats_on_demand_and_is_replaced_over_the_socket() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("scene").expect("папка");
    let scenes = scratch.path().join("scenes");
    write_scene(&scenes.join("short"), "short", 45);
    write_scene(&scenes.join("long"), "long", 300);
    std::fs::create_dir_all(scenes.join("broken")).expect("битая сцена");
    let data_dir = scratch.path().to_path_buf();
    let Some(app) = start_headless_with(
        scratch,
        SimulatorArgs {
            selection: Some(SceneSelection::Scene(scenes.join("short"))),
            scenes_root: Some(scenes),
            ..SimulatorArgs::default()
        },
    ) else {
        return;
    };

    // Кадры сцены дошли до экрана.
    let playing = wait_playback(&app, "сцена идёт", |report| report["state"] == "playing");
    assert_eq!(playing["frames_total"], 45, "{playing}");
    assert!(
        poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
            (picture_pixels(&app, "short.png") > 10_000).then_some(())
        })
        .is_some(),
        "в видоискателе нет картинки сцены"
    );

    // Повтор включён: начинается новый виток.
    wait_playback(&app, "второй виток", |report| {
        report["lap"].as_u64() > Some(1)
    });

    // Повтор выключен: замирает на последнем кадре; выбор запомнен в папке данных.
    assert_eq!(app.command("repeat off")["ok"], true);
    let held = wait_playback(&app, "конец без повтора", |report| {
        report["state"] == "holding_last_frame"
    });
    assert_eq!(held["repeat"], "off", "{held}");
    let preferences = std::fs::read_to_string(data_dir.join("simulator.json")).expect("настройки записаны");
    assert!(preferences.contains("\"repeat\":false"), "{preferences}");

    // «Сначала» — сцена снова идёт.
    assert_eq!(app.command("restart")["ok"], true);
    wait_playback(&app, "после «сначала» идёт", |report| {
        report["state"] == "playing"
    });

    // Список: битая сцена на месте, с причиной.
    let listed = app.command("scene list");
    let rows = listed["report"]["scenes"].as_array().expect("список");
    let names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    assert_eq!(names, ["broken", "long", "short"], "{listed}");
    assert!(rows[0]["broken"].is_string(), "{listed}");
    assert_eq!(rows[2]["frames"], 45, "{listed}");

    // Пометки читаются: у этой сборки всегда есть хотя бы одна (чего сцена не содержит).
    let notices = app.command("notices");
    assert!(
        notices["report"].as_array().is_some_and(|lines| !lines.is_empty()),
        "{notices}"
    );

    // Битая сцена не открывается и прежнюю не роняет.
    let refused = app.command("scene open broken");
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(app.command("playback")["report"]["frames_total"], 45);

    // Смена сцены: новое приложение, новая сцена, экран снова показан и живой; настройка повтора сохранена.
    let opened = app.command("scene open long");
    assert_eq!(opened["ok"], true, "{opened}");
    let replaced = wait_playback(&app, "новая сцена идёт", |report| {
        report["state"] == "playing"
    });
    assert_eq!(replaced["frames_total"], 300, "{replaced}");
    assert_eq!(replaced["repeat"], "off", "{replaced}");
    assert!(
        poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(200), || {
            (picture_pixels(&app, "long.png") > 10_000).then_some(())
        })
        .is_some(),
        "после смены сцены в видоискателе нет картинки"
    );

    assert_eq!(app.stop(), Vec::<String>::new());
}

/// Файл `virtual-device.json`: на переднюю камеру подложена другая запись, и приложение запускается с этой таблицей.
#[test]
fn device_file_puts_another_scene_on_another_camera() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("device").expect("папка");
    write_scene(&scratch.path().join("main"), "main", 60);
    write_scene(&scratch.path().join("other"), "other", 60);
    let file = scratch.path().join("virtual-device.json");
    // Пути сцен в файле считаются от его папки.
    std::fs::write(&file, r#"{"scene":"main","cameras":{"1":{"scene":"other"}}}"#).expect("файл устройства");
    let Some(app) = start_headless_with(
        scratch,
        SimulatorArgs {
            selection: Some(SceneSelection::DeviceFile(file)),
            ..SimulatorArgs::default()
        },
    ) else {
        return;
    };

    let playing = wait_playback(&app, "сцена идёт", |report| report["state"] == "playing");
    assert_eq!(playing["frames_total"], 60, "{playing}");
    let session = app.session();
    let details = &session.source.as_ref().expect("сцена открыта").details;
    assert!(
        details.iter().any(|line| line == "камера 1 ← сцена other (камера 2)"),
        "{details:?}"
    );

    assert_eq!(app.stop(), Vec::<String>::new());
}
