//! Критерий выхода 2 сессии sim-07: агент без окна получает картинку экрана и нажимает кнопку командой.
//!
//! Приложение запускается по-настоящему (рендер на видеокарте, безэкранная поверхность), команды идут через
//! настоящий сокет агента. Проверяется результат: PNG на диске декодируется в размер экрана телефона, нажатие
//! меняет картинку именно там, где должно, счётчики журнала читаются, неверные команды отказывают с причиной.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use desktop_platform::run_journal::StubService;
use support::video_tap::{
    MODE_CAPSULE_BOTTOM, MODE_CAPSULE_TOP, VIDEO_LABEL, assert_video_controls_absent, assert_video_mode_reached,
};
use support::{Region, count_brighter_than, count_yellow, gpu_turn, start_headless_app};

/// Размер экрана телефона владельца.
const PHONE_WIDTH: u32 = 1080;
const PHONE_HEIGHT: u32 = 2412;

#[test]
fn snapshot_command_writes_a_phone_sized_png() {
    let _turn = gpu_turn();
    let Some(app) = start_headless_app("snap") else { return };
    let target = app.data_dir().join("shot.png");

    let reply = app.command(&format!("snapshot {}", target.display()));

    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["width"], PHONE_WIDTH);
    assert_eq!(reply["snapshot"]["height"], PHONE_HEIGHT);
    assert_eq!(reply["snapshot"]["path"], target.display().to_string());
    let image = app.snapshot("shot.png");
    assert_eq!((image.width, image.height), (PHONE_WIDTH, PHONE_HEIGHT));
    // Картинка осмысленная, а не пустая заливка: на экране фото есть жёлтая метка режима и белый текст.
    assert!(count_yellow(&image, Region::band(&image, MODE_CAPSULE_TOP, MODE_CAPSULE_BOTTOM)) > 100);
    assert!(count_brighter_than(&image, Region::band(&image, 0, PHONE_HEIGHT), 200) > 1000);
    assert!(app.stop().is_empty());
}

#[test]
fn snapshot_without_a_path_goes_to_the_run_folder_with_running_numbers() {
    let _turn = gpu_turn();
    let Some(app) = start_headless_app("snapnum") else {
        return;
    };

    let first = app.command("snapshot");
    let second = app.command("snapshot");

    let first_path = std::path::PathBuf::from(first["snapshot"]["path"].as_str().unwrap());
    let second_path = std::path::PathBuf::from(second["snapshot"]["path"].as_str().unwrap());
    assert_eq!(first_path.file_name().unwrap(), "001.png");
    assert_eq!(second_path.file_name().unwrap(), "002.png");
    assert_eq!(first_path.parent().unwrap().file_name().unwrap(), "snapshots");
    for path in [&first_path, &second_path] {
        let image = fasticamera_desktop::png_io::read_png(path).unwrap();
        assert_eq!((image.width, image.height), (PHONE_WIDTH, PHONE_HEIGHT));
    }
    assert!(app.stop().is_empty());
}

#[test]
fn tap_on_the_video_label_switches_the_mode_and_the_next_snapshot_shows_it() {
    let _turn = gpu_turn();
    let Some(app) = start_headless_app("tap") else { return };
    let before = app.snapshot("before.png");
    assert_video_controls_absent(&before);

    let reply = app.command(&format!("tap {} {}", VIDEO_LABEL.0, VIDEO_LABEL.1));
    assert_eq!(reply["ok"], true, "{reply}");

    assert_video_mode_reached(&before, || app.snapshot("after.png"));
    assert!(app.stop().is_empty());
}

#[test]
fn journal_command_returns_counters_for_every_stub_service() {
    let _turn = gpu_turn();
    let Some(app) = start_headless_app("journal") else {
        return;
    };

    let reply = app.command("journal");

    assert_eq!(reply["ok"], true, "{reply}");
    let services = reply["journal"]["services"].as_object().unwrap();
    assert_eq!(
        services.len(),
        StubService::ALL.len(),
        "в ответе должны быть все службы, и нулевые тоже"
    );
    let sum: u64 = services.values().map(|count| count.as_u64().unwrap()).sum();
    assert_eq!(reply["journal"]["total"], sum, "итог обязан равняться сумме по службам");
    assert_eq!(reply["journal"]["write_failures"], 0);
    // Приложение при запуске обратилось к камере ПК, и заглушка это записала.
    assert!(
        services["camera"].as_u64().unwrap() >= 1,
        "обращение к камере не записано: {services:?}"
    );
    assert!(app.stop().is_empty());
}

#[test]
fn bad_commands_are_refused_with_a_reason_and_leave_the_app_alive() {
    let _turn = gpu_turn();
    let Some(app) = start_headless_app("bad") else { return };

    for (line, expected_reason) in [
        ("fly", "неизвестная команда"),
        ("tap 1", "tap X Y"),
        ("window-size 400 900", "--headless"),
        ("background", "--headless"),
        ("foreground", "--headless"),
        ("text-enter имя", "окно ввода текста не открыто"),
        ("snapshot /nonexistent-dir-for-fcd/x.png", "/nonexistent-dir-for-fcd"),
    ] {
        let reply = app.command(line);
        assert_eq!(reply["ok"], false, "{line}: {reply}");
        let reason = reply["error"].as_str().unwrap();
        assert!(
            reason.contains(expected_reason),
            "{line}: причина {reason:?} без {expected_reason:?}"
        );
    }
    // После отказов приложение живо: снимок по-прежнему отдаётся.
    let image = app.snapshot("alive.png");
    assert_eq!((image.width, image.height), (PHONE_WIDTH, PHONE_HEIGHT));
    assert!(app.stop().is_empty());
}

#[test]
fn quit_command_raises_the_quit_signal_and_the_stop_is_clean() {
    let _turn = gpu_turn();
    let Some(app) = start_headless_app("quit") else { return };
    assert!(!app.quit_requested());

    let reply = app.command("quit");

    assert_eq!(reply["ok"], true, "{reply}");
    assert!(app.quit_requested(), "команда quit не подняла сигнал выхода");
    let socket = app.socket();
    assert!(app.stop().is_empty());
    // После остановки сокета нет: клиент получает понятный отказ подключения, а не зависание.
    assert!(!socket.exists(), "файл сокета остался после остановки");
    assert!(fasticamera_desktop::agent_socket::client::send_command(&socket, "journal").is_err());
}
