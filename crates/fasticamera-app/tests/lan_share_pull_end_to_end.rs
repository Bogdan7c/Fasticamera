//! Сквозная проверка раздачи сцен (sim-04b): настоящий сервер приложения на петле и настоящий скрипт переноса
//! `scripts/raw_series_pull.py`, который забирает сцену по сети без adb.
//!
//! Что доказывает тест:
//! * закрытая сцена оказывается на «ПК» байт в байт (сверка всех файлов с исходными);
//! * после проверки скриптом закрытая сцена исчезает с «телефона» (сетевое удаление);
//! * оборванная сцена с «телефона» не удаляется и без отдельного запроса не забирается.
//!
//! # Проверяющая программа без вложенной сборки
//! Скрипт зовёт `raw-series-check <каталог>`. Собирать её вложенным `cargo build` внутри теста нельзя (замок каталога
//! сборки, лишние минуты), а готового бинарника в `cargo test -p fasticamera-app` нет. Поэтому тест (`harness = false`)
//! сам служит проверяющей программой: скрипту отдаётся обёртка `exec <этот файл> --act-as-checker <каталог>`, а тот
//! зовёт ту же библиотечную функцию `raw_series::scene::check_recording` с теми же кодами выхода, что и настоящий
//! `raw-series-check`. Сам бинарник `raw-series-check` проверяют тесты скрипта (`scripts/tests`).
//!
//! Домашний каталог подпроцесса подменён временным: скрипт запоминает адрес телефона в `~/.cache`, а настоящий
//! домашний каталог разработчика тест не трогает.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

use std::ffi::OsString;
use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};
use fasticamera::lan_sharing::{LanShareSection, NetworkAddresses, SceneSharingHandle, SharingParts};
use fasticamera::scene_recording::SceneCatalog;
use lan_share::{SceneShelf, ShareIdentity};

/// Параметр, по которому этот же файл работает проверяющей программой.
const CHECKER_FLAG: &str = "--act-as-checker";
const CLOSED_SCENE: &str = "scene_e2e_closed";
const UNFINISHED_SCENE: &str = "scene_e2e_unfinished";
const MANIFEST_FILE_NAME: &str = "series.json";
/// Код выхода скрипта переноса «есть строка с проблемой» (`EXIT_PROBLEMS` в `scripts/raw_series_pull_config.py`).
const SCRIPT_EXIT_PROBLEM_ROW: i32 = 1;
/// Сколько ждём, пока владелец раздачи скажет «слушаю».
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// Имя единственного теста в этом файле: так его видят `cargo test` и `cargo nextest`.
const TEST_NAME: &str = "lan_share_pull_end_to_end";

/// Чего от файла хочет запускалка тестов. Файл собран без стандартной обвязки (`harness = false`), поэтому
/// протокол `cargo nextest` он исполняет сам: сначала nextest спрашивает список (`--list --format terse`,
/// отдельно `--ignored`), потом запускает каждый тест по имени (`<имя> --nocapture --exact`).
#[derive(Debug, PartialEq, Eq)]
enum RunnerRequest {
    /// Назвать свои тесты: ровно одна строка `<имя>: test`, иначе nextest не соберёт список.
    ListTests,
    /// Назвать пропускаемые (`#[ignore]`) тесты: таких нет, вывод пустой.
    ListIgnoredTests,
    /// Прогнать тест.
    Run,
    /// Фильтр по имени не про этот тест: ничего не делать, как стандартная обвязка.
    SkipFilteredOut,
}

/// Разбирает аргументы запускалки (без нулевого — пути к программе).
/// Позиционный аргумент — фильтр по имени: с `--exact` имя должно совпасть целиком, без него — содержать фильтр.
fn runner_request(arguments: &[OsString]) -> RunnerRequest {
    let has_flag = |flag: &str| arguments.iter().any(|argument| argument == flag);
    if has_flag("--list") {
        return if has_flag("--ignored") {
            RunnerRequest::ListIgnoredTests
        } else {
            RunnerRequest::ListTests
        };
    }
    let exact = has_flag("--exact");
    let filters: Vec<&OsString> = arguments
        .iter()
        .filter(|argument| !argument.to_string_lossy().starts_with('-'))
        .collect();
    let selected = filters.is_empty()
        || filters.iter().any(|filter| {
            let filter = filter.to_string_lossy();
            if exact {
                filter == TEST_NAME
            } else {
                TEST_NAME.contains(filter.as_ref())
            }
        });
    if selected {
        RunnerRequest::Run
    } else {
        RunnerRequest::SkipFilteredOut
    }
}

/// Адрес Wi-Fi телефона в тесте: петля (на машине разработчика частной сети может не быть).
struct LoopbackAddress;

impl NetworkAddresses for LoopbackAddress {
    fn current(&self) -> Option<Ipv4Addr> {
        Some(Ipv4Addr::LOCALHOST)
    }
}

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().collect();
    if arguments.get(1).is_some_and(|flag| flag == CHECKER_FLAG) {
        return run_checker(arguments.get(2).map(PathBuf::from));
    }
    match runner_request(arguments.get(1..).unwrap_or_default()) {
        RunnerRequest::ListTests => {
            // Только эта строка в стандартный вывод: остальное nextest примет за испорченный список.
            println!("{TEST_NAME}: test");
            ExitCode::SUCCESS
        }
        RunnerRequest::ListIgnoredTests | RunnerRequest::SkipFilteredOut => ExitCode::SUCCESS,
        RunnerRequest::Run => match run_end_to_end() {
            Ok(()) => {
                println!("{TEST_NAME}: ok");
                ExitCode::SUCCESS
            }
            Err(failure) => {
                eprintln!("{TEST_NAME}: ПРОВАЛ: {failure}");
                ExitCode::FAILURE
            }
        },
    }
}

/// Проверяющая программа: те же коды выхода и тот же отчёт, что у `raw-series-check` (0 годна, 1 проблемы, 2 не читается).
fn run_checker(directory: Option<PathBuf>) -> ExitCode {
    let Some(directory) = directory else {
        println!(
            "{}",
            serde_json::json!({ "error": "использование: <каталог серии или сцены>" })
        );
        return ExitCode::from(2);
    };
    match raw_series::scene::check_recording(&directory) {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(text) => {
                println!("{text}");
                ExitCode::from(if report.is_usable() { 0 } else { 1 })
            }
            Err(error) => {
                println!("{}", serde_json::json!({ "error": error.to_string() }));
                ExitCode::from(2)
            }
        },
        Err(error) => {
            println!("{}", serde_json::json!({ "error": error.to_string() }));
            ExitCode::from(2)
        }
    }
}

fn run_end_to_end() -> Result<(), String> {
    let workspace = Scratch::new("lan-share-e2e")?;
    let phone_root = workspace.path().join("phone-scenes");
    let pc_destination = workspace.path().join("pc");
    let home = workspace.path().join("home");
    for directory in [&phone_root, &pc_destination, &home] {
        fs::create_dir_all(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    }

    let fixture = fixture_scene();
    copy_scene(&fixture, &phone_root.join(CLOSED_SCENE))?;
    copy_scene(&fixture, &phone_root.join(UNFINISHED_SCENE))?;
    fs::remove_file(phone_root.join(UNFINISHED_SCENE).join(MANIFEST_FILE_NAME))
        .map_err(|error| format!("убрать манифест оборванной сцены: {error}"))?;

    // Настоящий владелец раздачи над настоящим каталогом; закреп запуска `on` включает его без касаний.
    let section: LanShareSection =
        serde_json::from_str(r#"{"port":0}"#).map_err(|error| format!("секция раздачи: {error}"))?;
    let settings = section
        .settings()
        .map_err(|error| format!("настройки раздачи: {error}"))?;
    let catalog = SceneCatalog::new(phone_root.clone());
    let handle = SceneSharingHandle::new(
        SharingParts {
            shelf: Arc::new(catalog) as Arc<dyn SceneShelf>,
            identity: ShareIdentity {
                package: "dev.fasticamera".to_owned(),
                device: "End To End Phone".to_owned(),
            },
            settings,
            addresses: Arc::new(LoopbackAddress),
        },
        SceneSharingSwitch::On,
    );
    let address = wait_for_address(&handle)?;

    let checker = write_checker_wrapper(workspace.path())?;
    let output = Command::new("python3")
        .arg(repository_root().join("scripts/raw_series_pull.py"))
        .args(["pull", "--transport", "app", "--host", &address, "--dest"])
        .arg(&pc_destination)
        .arg("--checker")
        .arg(&checker)
        .env("HOME", &home)
        .output()
        .map_err(|error| format!("не запустился python3: {error}"))?;
    let transcript = format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Код 1 у скрипта значит «в таблице есть строка с проблемой»: ею и должна быть оборванная сцена (её без отдельной
    // просьбы не забирают). Код 0 означал бы, что оборванную сцену скрипт не заметил; другие коды — сбой переноса.
    if output.status.code() != Some(SCRIPT_EXIT_PROBLEM_ROW) {
        return Err(format!(
            "скрипт переноса завершился с {:?}, ожидали {SCRIPT_EXIT_PROBLEM_ROW}\n{transcript}",
            output.status.code()
        ));
    }

    // 1. Сцена на ПК байт в байт.
    let pulled = pc_destination.join(CLOSED_SCENE);
    assert_same_files(&fixture, &pulled).map_err(|failure| format!("{failure}\n{transcript}"))?;
    // 2. С «телефона» закрытая сцена удалена по сети, оборванная цела и на ПК не попала.
    if phone_root.join(CLOSED_SCENE).exists() {
        return Err(format!(
            "закрытая сцена осталась на телефоне после переноса\n{transcript}"
        ));
    }
    assert_same_files_without_manifest(&fixture, &phone_root.join(UNFINISHED_SCENE))
        .map_err(|failure| format!("оборванная сцена на телефоне изменилась: {failure}\n{transcript}"))?;
    if pc_destination.join(UNFINISHED_SCENE).exists() {
        return Err(format!("оборванная сцена без запроса оказалась на ПК\n{transcript}"));
    }
    // 3. Таблица скрипта называет закрытую сцену перенесённой и удалённой, а оборванную — нет.
    let closed_row = transcript
        .lines()
        .find(|line| line.starts_with(CLOSED_SCENE) && line.contains("  сцена  "))
        .ok_or_else(|| format!("в таблице нет строки закрытой сцены\n{transcript}"))?;
    if closed_row.matches("да").count() < 3 {
        return Err(format!(
            "строка закрытой сцены не говорит «годна, перенесена, удалена»: {closed_row}"
        ));
    }
    drop(handle);
    Ok(())
}

/// Ждёт, пока владелец раздачи сообщит адрес `ip:порт`.
fn wait_for_address(handle: &SceneSharingHandle) -> Result<String, String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match handle.status_snapshot().1 {
            SceneSharingStatus::Ready { address } => return Ok(address),
            SceneSharingStatus::Failed => return Err("раздача не запустилась (Failed)".to_owned()),
            _ if Instant::now() >= deadline => return Err("раздача не сообщила адрес за отведённое время".to_owned()),
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Обёртка-«проверяющая программа» для скрипта: `exec <этот исполняемый файл> --act-as-checker "$@"`.
fn write_checker_wrapper(directory: &Path) -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|error| format!("путь теста: {error}"))?;
    let wrapper = directory.join("raw-series-check");
    let text = format!("#!/bin/sh\nexec '{}' {CHECKER_FLAG} \"$@\"\n", executable.display());
    fs::write(&wrapper, text).map_err(|error| format!("обёртка: {error}"))?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("права обёртки: {error}"))?;
    Ok(wrapper)
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture_scene() -> PathBuf {
    repository_root().join("crates/raw-series/tests/fixtures/v2_scene")
}

fn copy_scene(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| format!("{}: {error}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|error| format!("{}: {error}", from.display()))? {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.file_type().map_err(|error| error.to_string())?.is_file() {
            fs::copy(entry.path(), to.join(entry.file_name())).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Все файлы каталога `expected` лежат в `actual` с тем же содержимым, и лишних файлов нет.
fn assert_same_files(expected: &Path, actual: &Path) -> Result<(), String> {
    let names = |directory: &Path| -> Result<Vec<String>, String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        Ok(names)
    };
    let expected_names = names(expected)?;
    let actual_names = names(actual)?;
    if expected_names != actual_names {
        return Err(format!(
            "набор файлов на ПК не тот: ожидали {expected_names:?}, получили {actual_names:?}"
        ));
    }
    for name in &expected_names {
        let want = fs::read(expected.join(name)).map_err(|error| error.to_string())?;
        let got = fs::read(actual.join(name)).map_err(|error| error.to_string())?;
        if want != got {
            return Err(format!(
                "файл {name} на ПК не совпал с исходным ({} и {} байт)",
                got.len(),
                want.len()
            ));
        }
    }
    Ok(())
}

/// В каталоге `actual` те же файлы и то же содержимое, что у `expected`, кроме манифеста (его убрали у оборванной сцены).
fn assert_same_files_without_manifest(expected: &Path, actual: &Path) -> Result<(), String> {
    for entry in fs::read_dir(expected)
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
    {
        let name = entry.file_name();
        if name == MANIFEST_FILE_NAME || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let want = fs::read(entry.path()).map_err(|error| error.to_string())?;
        let got = fs::read(actual.join(&name)).map_err(|error| format!("{}: {error}", name.to_string_lossy()))?;
        if want != got {
            return Err(format!("файл {} изменился", name.to_string_lossy()));
        }
    }
    if actual.join(MANIFEST_FILE_NAME).exists() {
        return Err("у оборванной сцены появился манифест".to_owned());
    }
    Ok(())
}

/// Временный каталог теста; стирается вместе со значением.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("fasticamera-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
