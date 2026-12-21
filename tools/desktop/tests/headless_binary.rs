//! Бинарь `fasticamera-desktop` целиком, как его запускает человек или агент: режим `--headless` в отдельном
//! процессе, подкоманда `ctl` как клиент сокета, коды выхода и справка при неверном вызове.
//!
//! Проверяется то, что не видно из проверок в процессе: разбор настоящей командной строки, абсолютный путь снимка
//! от папки КЛИЕНТА, поиск последнего запуска по `runs/latest`, штатный выход по `quit` с итогом и уборкой.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use fasticamera_desktop::png_io::read_png;
use fasticamera_desktop::test_dirs::ScratchDir;
use support::{FIRST_FRAME_DEADLINE, GPU_FAILURE_MARK, SKIP_GPU_ENV, gpu_skip_allowed, gpu_turn, poll_until};

const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");
/// Код выхода при неверном вызове.
const EXIT_USAGE: i32 = 64;
/// Сколько ждём выхода процесса после `quit`.
const EXIT_DEADLINE: Duration = Duration::from_secs(60);

fn ctl(data: &Path, cwd: &Path, words: &[&str]) -> Output {
    Command::new(TOOL)
        .arg("ctl")
        .arg("--data-dir")
        .arg(data)
        .args(words)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .expect("ctl запускается")
}

fn stdout_json(output: &Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|error| panic!("вывод {text:?} не JSON: {error}"))
}

/// Процесс убирается по PID, если проверка упала до штатного выхода.
struct KillOnDrop(Option<Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take()
            && let Err(error) = child.kill().and_then(|()| child.wait().map(|_| ()))
        {
            eprintln!("процесс не убит: {error}");
        }
    }
}

#[test]
fn wrong_invocations_print_usage_and_exit_64() {
    for args in [vec!["--bogus"], vec!["snapshot"], vec!["ctl"], vec!["--data-dir"]] {
        let output = Command::new(TOOL)
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .expect("запуск");
        assert_eq!(output.status.code(), Some(EXIT_USAGE), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Настольная сборка Fasticamera"),
            "справки нет для {args:?}: {stderr}"
        );
    }
    let help = Command::new(TOOL).arg("--help").output().expect("запуск");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--headless"));
}

#[test]
fn ctl_without_a_running_build_explains_what_is_missing() {
    let scratch = ScratchDir::new("noctl").expect("временная папка");

    let output = ctl(scratch.path(), scratch.path(), &["journal"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("запущенной сборки не найдено"));
}

#[test]
fn headless_process_is_driven_by_ctl_and_quits_cleanly() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("bin").expect("временная папка");
    let data = scratch.path().join("data");
    let client_cwd = scratch.path().join("cwd");
    std::fs::create_dir_all(&client_cwd).unwrap();
    let log_path = scratch.path().join("tool.log");
    let log = File::create(&log_path).unwrap();
    let child = Command::new(TOOL)
        .arg("--headless")
        .arg("--data-dir")
        .arg(&data)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("инструмент запускается");
    let mut guard = KillOnDrop(Some(child));

    // Готовность — первый удавшийся снимок (по пути, относительному от папки клиента).
    let mut last_error = String::new();
    let first = poll_until(FIRST_FRAME_DEADLINE, Duration::from_millis(250), || {
        let output = ctl(&data, &client_cwd, &["snapshot", "relative.png"]);
        if output.status.success() {
            return Some(true);
        }
        last_error = String::from_utf8_lossy(&output.stdout).to_string() + &String::from_utf8_lossy(&output.stderr);
        if let Some(status) = guard.0.as_mut().and_then(|child| child.try_wait().ok().flatten()) {
            panic!(
                "инструмент вышел до готовности ({status}): {}",
                std::fs::read_to_string(&log_path).unwrap_or_default()
            );
        }
        last_error.contains(GPU_FAILURE_MARK).then_some(false)
    });
    match first {
        Some(true) => {}
        Some(false) if gpu_skip_allowed() => {
            eprintln!("ПРОПУСК: GPU недоступен: {last_error} ({SKIP_GPU_ENV}=1)");
            return;
        }
        _ => panic!("снимок через ctl не получен: {last_error}"),
    }

    // Относительный путь разрешён от папки клиента, а не сервера; ответ называет абсолютный путь.
    let expected: PathBuf = client_cwd.join("relative.png");
    let image = read_png(&expected).expect("PNG лежит в папке клиента");
    assert_eq!((image.width, image.height), (1080, 2412));
    let reply = stdout_json(&ctl(&data, &client_cwd, &["snapshot", "again.png"]));
    assert_eq!(
        reply["snapshot"]["path"],
        client_cwd.join("again.png").display().to_string()
    );

    // Отказ команды — код 1 и причина в ответе.
    let refused = ctl(&data, &client_cwd, &["fly"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stdout_json(&refused)["ok"], false);

    // Выход по команде: процесс выходит с 0 и печатает итог, ссылка на последний запуск убрана.
    let quit = ctl(&data, &client_cwd, &["quit"]);
    assert!(quit.status.success());
    let mut child = guard.0.take().unwrap();
    let status = poll_until(EXIT_DEADLINE, Duration::from_millis(100), || child.try_wait().unwrap());
    let Some(status) = status else {
        child.kill().unwrap();
        child.wait().unwrap();
        panic!("процесс не вышел за {EXIT_DEADLINE:?} после quit");
    };
    assert!(
        status.success(),
        "выход {status}: {}",
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(log.contains("Итог: папка прогона"), "итог не напечатан: {log}");
    assert!(
        std::fs::symlink_metadata(data.join("runs/latest")).is_err(),
        "ссылка latest осталась"
    );
}
