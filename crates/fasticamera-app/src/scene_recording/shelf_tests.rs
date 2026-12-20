//! Полка сцен на настоящем каталоге: что видит и что может сделать клиент по сети (sim-04b).
//!
//! Все тесты работают с настоящими файлами в временной папке и настоящей сценой формата v2 из репозитория;
//! каждый проверяет результат (что лежит на диске, что вернула полка), а не вызов.

use std::fs;
use std::io::Read;
use std::sync::mpsc;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use lan_share::{OpenFileError, RemoveSceneError, SceneShelf, ShelfReadiness, ShelfSceneState};
use raw_series::scene::SceneId;

use super::*;
use crate::scene_directory_fixtures::{
    ScratchRoot, add_closed_scene, add_unfinished_scene, add_unreadable_scene, files_on_disk,
};

fn catalog_over(root: &ScratchRoot) -> SceneCatalog {
    SceneCatalog::new(root.path().to_path_buf())
}

fn total_bytes(directory: &Path) -> u64 {
    files_on_disk(directory)
        .expect("каталог читается")
        .iter()
        .map(|(_, bytes)| bytes)
        .sum()
}

#[test]
fn the_shelf_lists_every_scene_with_its_state_and_the_exact_files_on_disk() {
    let root = ScratchRoot::new("list");
    let closed = add_closed_scene(&root, "20261219T064114Z");
    let unfinished = add_unfinished_scene(&root, "20261219T070000Z");
    let unreadable = add_unreadable_scene(&root, "20261219T080000Z");
    // Не сцены: каталог с чужим именем и обычный файл рядом.
    fs::create_dir_all(root.scene_path("not a scene")).expect("чужой каталог");
    fs::write(root.path().join("loose.txt"), b"x").expect("файл в корне");
    let catalog = catalog_over(&root);
    let recording = catalog
        .open_scene(SceneId::new("20261219T090000Z").expect("имя"))
        .expect("сцена открыта");

    let scenes = catalog.scenes().expect("полка читается");

    let summary: Vec<(&str, ShelfSceneState)> = scenes.iter().map(|scene| (scene.id.as_str(), scene.state)).collect();
    assert_eq!(
        summary,
        vec![
            ("20261219T064114Z", ShelfSceneState::Closed),
            ("20261219T070000Z", ShelfSceneState::Unfinished),
            ("20261219T080000Z", ShelfSceneState::Unfinished),
            ("20261219T090000Z", ShelfSceneState::Recording),
        ],
        "порядок по номеру, состояние решает каталог, чужое не показывается"
    );
    for (scene, directory) in scenes.iter().zip([&closed, &unfinished, &unreadable]) {
        let listed: Vec<(String, u64)> = scene.files.iter().map(|file| (file.name.clone(), file.bytes)).collect();
        assert_eq!(
            listed,
            files_on_disk(directory).expect("файлы на диске"),
            "файлы сцены {}",
            scene.id
        );
    }
    assert!(
        !scenes[0].files.is_empty(),
        "у закрытой сцены файлы есть (иначе сверка выше пуста)"
    );
    assert!(scenes[3].files.is_empty(), "пишущаяся сцена файлов не отдаёт");
    drop(recording);
}

#[test]
fn a_missing_root_is_an_empty_shelf_not_a_failure() {
    let root = ScratchRoot::new("missing-root");
    let catalog = SceneCatalog::new(root.scene_path("never-created"));
    assert!(catalog.scenes().expect("пустая полка").is_empty());
}

#[test]
fn an_opened_file_has_exactly_the_bytes_of_the_file_on_disk() {
    let root = ScratchRoot::new("open");
    let closed = add_closed_scene(&root, "closed-one");
    let unfinished = add_unfinished_scene(&root, "unfinished-one");
    let catalog = catalog_over(&root);

    for (scene, directory) in [("closed-one", &closed), ("unfinished-one", &unfinished)] {
        let mut shelf_file = catalog.open_file(scene, "main-0000.frames.bin").expect("файл открыт");
        let mut received = Vec::new();
        shelf_file.file.read_to_end(&mut received).expect("файл читается");
        let on_disk = fs::read(directory.join("main-0000.frames.bin")).expect("файл на диске");
        assert_eq!(received, on_disk, "содержимое файла сцены {scene}");
        assert_eq!(
            shelf_file.bytes,
            on_disk.len() as u64,
            "объявленный размер сцены {scene}"
        );
    }
}

#[test]
fn unsafe_names_and_non_files_are_refused_with_distinct_reasons() {
    let root = ScratchRoot::new("names");
    let closed = add_closed_scene(&root, "closed-one");
    fs::create_dir_all(closed.join("nested")).expect("вложенный каталог");
    #[cfg(unix)]
    std::os::unix::fs::symlink(closed.join("series.json"), closed.join("link.json")).expect("ссылка");
    let catalog = catalog_over(&root);

    for bad_file in ["", ".", "..", "../series.json", "a/b", "a\\b", "bad\nname", "nul\0name"] {
        assert!(
            matches!(
                catalog.open_file("closed-one", bad_file),
                Err(OpenFileError::InvalidName)
            ),
            "имя файла {bad_file:?} недопустимо"
        );
    }
    for bad_scene in ["", "..", "../closed-one", "closed-one/", ".hidden", "a b"] {
        assert!(
            matches!(
                catalog.open_file(bad_scene, "series.json"),
                Err(OpenFileError::InvalidName)
            ),
            "имя сцены {bad_scene:?} недопустимо"
        );
    }
    assert!(matches!(
        catalog.open_file("no-such-scene", "series.json"),
        Err(OpenFileError::SceneAbsent)
    ));
    assert!(matches!(
        catalog.open_file("closed-one", "no-such-file.bin"),
        Err(OpenFileError::FileAbsent)
    ));
    assert!(
        matches!(
            catalog.open_file("closed-one", "nested"),
            Err(OpenFileError::FileAbsent)
        ),
        "каталог внутри сцены не файл"
    );
    #[cfg(unix)]
    assert!(
        matches!(
            catalog.open_file("closed-one", "link.json"),
            Err(OpenFileError::FileAbsent)
        ),
        "ссылка не отдаётся: через неё можно было бы утащить чужой файл"
    );
}

#[test]
fn a_recording_scene_gives_no_files_and_cannot_be_removed() {
    let root = ScratchRoot::new("recording");
    let catalog = catalog_over(&root);
    let active = catalog
        .open_scene(SceneId::new("writing-now").expect("имя"))
        .expect("сцена открыта");
    fs::write(active.directory().join("main-0000.frames.bin"), b"half written").expect("файл пишется");

    assert!(matches!(
        catalog.open_file("writing-now", "main-0000.frames.bin"),
        Err(OpenFileError::Recording)
    ));
    assert!(matches!(
        catalog.remove_scene("writing-now"),
        Err(RemoveSceneError::Recording)
    ));
    assert_eq!(
        fs::read(active.directory().join("main-0000.frames.bin")).expect("файл цел"),
        b"half written",
        "после отказа файл сцены на месте"
    );
}

#[test]
fn removing_over_the_network_deletes_only_closed_scenes() {
    let root = ScratchRoot::new("remove");
    let closed = add_closed_scene(&root, "closed-one");
    let unfinished = add_unfinished_scene(&root, "unfinished-one");
    let unreadable = add_unreadable_scene(&root, "unreadable-one");
    let expected_bytes = total_bytes(&closed);
    let catalog = catalog_over(&root);

    let removed = catalog.remove_scene("closed-one").expect("закрытая сцена удалена");

    assert_eq!(removed.bytes, expected_bytes, "освобождено столько, сколько лежало");
    assert!(!closed.exists(), "каталог закрытой сцены стёрт с диска");
    for (scene, directory) in [("unfinished-one", &unfinished), ("unreadable-one", &unreadable)] {
        let files_before = files_on_disk(directory).expect("файлы до");
        assert!(
            matches!(catalog.remove_scene(scene), Err(RemoveSceneError::Unfinished)),
            "{scene} по сети не удаляется"
        );
        assert_eq!(
            files_on_disk(directory).expect("файлы после"),
            files_before,
            "{scene} цела"
        );
    }
    assert!(matches!(
        catalog.remove_scene("closed-one"),
        Err(RemoveSceneError::Absent)
    ));
    for bad in ["", "..", "../unfinished-one", "a/b", ".x"] {
        assert!(
            matches!(catalog.remove_scene(bad), Err(RemoveSceneError::InvalidName)),
            "имя {bad:?} отвергнуто до диска"
        );
    }
    assert!(unfinished.exists() && unreadable.exists());
}

#[test]
fn readiness_waits_exactly_as_long_as_a_scene_is_being_recorded() {
    let root = ScratchRoot::new("readiness");
    let catalog = catalog_over(&root);
    assert_eq!(catalog.readiness(), ShelfReadiness::Ready);

    let active = catalog
        .open_scene(SceneId::new("writing-now").expect("имя"))
        .expect("сцена открыта");
    assert_eq!(catalog.readiness(), ShelfReadiness::WaitingForRecording);

    drop(active);
    assert_eq!(
        catalog.readiness(),
        ShelfReadiness::Ready,
        "после съёмки раздача продолжается"
    );
}

#[test]
fn a_failed_scene_directory_does_not_leave_the_catalog_waiting_for_a_recording() {
    let root = ScratchRoot::new("open-fails");
    let catalog = catalog_over(&root);
    let first = catalog
        .open_scene(SceneId::new("same-name").expect("имя"))
        .expect("первая сцена");
    drop(first);

    let second = catalog.open_scene(SceneId::new("same-name").expect("имя"));

    assert!(second.is_err(), "каталог с таким именем уже есть");
    assert_eq!(
        catalog.readiness(),
        ShelfReadiness::Ready,
        "неудавшийся старт не оставляет пометку «пишется»"
    );
}

#[test]
fn clear_scenes_and_a_network_delete_of_the_same_scene_never_report_a_false_failure() {
    for round in 0..25 {
        let root = ScratchRoot::new(&format!("race-{round}"));
        let scene = add_closed_scene(&root, "closed-one");
        let catalog = catalog_over(&root);
        let start = Arc::new(Barrier::new(2));

        let by_network = {
            let (catalog, start) = (catalog.clone(), Arc::clone(&start));
            thread::spawn(move || {
                start.wait();
                catalog.remove_scene("closed-one")
            })
        };
        let by_cleaner = {
            let (cleaner, start) = (catalog.cleaner(), Arc::clone(&start));
            thread::spawn(move || {
                start.wait();
                cleaner.clear_closed()
            })
        };
        let network_result = by_network.join().expect("поток запроса");
        let cleaner_outcome = by_cleaner.join().expect("поток очистки");

        assert!(!scene.exists(), "круг {round}: сцена стёрта");
        assert_eq!(cleaner_outcome.failed, 0, "круг {round}: очистка не видит ложного сбоя");
        let removed_by_network = match network_result {
            Ok(_) => 1,
            Err(RemoveSceneError::BeingRemoved | RemoveSceneError::Absent) => 0,
            Err(other) => panic!("круг {round}: ложный отказ запроса по сети: {other}"),
        };
        assert_eq!(
            removed_by_network + cleaner_outcome.removed_scenes,
            1,
            "круг {round}: сцену стёр ровно один из двоих"
        );
    }
}

/// Манифест-труба: чтение блокируется, пока кто-то не откроет её на запись. Так тест останавливает нить РОВНО внутри
/// чтения манифеста (медленный накопитель) и проверяет, что в этот момент замок каталога свободен.
#[cfg(unix)]
fn add_scene_with_blocking_manifest(root: &ScratchRoot, scene: &str) -> std::path::PathBuf {
    let directory = root.scene_path(scene);
    fs::create_dir_all(&directory).expect("каталог сцены");
    let manifest = std::ffi::CString::new(directory.join("series.json").to_str().expect("путь UTF-8")).expect("путь");
    // SAFETY: путь — валидная C-строка без внутренних NUL, права — обычное число; вызов не хранит указатель.
    let created = unsafe { libc::mkfifo(manifest.as_ptr(), 0o600) };
    assert_eq!(created, 0, "труба создана");
    directory
}

#[cfg(unix)]
fn release_blocked_manifest(directory: &Path) {
    use std::io::Write;
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .open(directory.join("series.json"))
        .expect("труба открыта на запись");
    writer.write_all(b"not json").expect("писатель отпустил читателя");
}

#[cfg(unix)]
#[test]
fn starting_a_recording_does_not_wait_for_a_slow_removal_or_a_slow_listing() {
    for slow_operation in ["removal", "listing"] {
        let root = ScratchRoot::new(&format!("lock-{slow_operation}"));
        let slow_scene = add_scene_with_blocking_manifest(&root, "slow-scene");
        let catalog = catalog_over(&root);
        let (entered_sender, entered_receiver) = mpsc::channel();
        let slow_thread = {
            let catalog = catalog.clone();
            thread::spawn(move || {
                entered_sender.send(()).expect("сигнал входа");
                if slow_operation == "removal" {
                    let _ = catalog.remove_scene("slow-scene");
                } else {
                    let _ = catalog.scenes();
                }
            })
        };
        entered_receiver.recv().expect("медленная нить стартовала");
        // Даём нити дойти до блокирующего чтения манифеста (она обязана там застрять: труба без писателя).
        thread::sleep(Duration::from_millis(150));
        assert!(
            !slow_thread.is_finished(),
            "{slow_operation}: нить застряла в чтении манифеста"
        );

        let (opened_sender, opened_receiver) = mpsc::channel();
        let starter = {
            let catalog = catalog.clone();
            thread::spawn(move || {
                let opened = catalog.open_scene(SceneId::new("new-recording").expect("имя"));
                opened_sender.send(opened.is_ok()).expect("итог старта");
                opened
            })
        };
        let started_in_time = opened_receiver.recv_timeout(Duration::from_secs(5));

        release_blocked_manifest(&slow_scene);
        slow_thread.join().expect("медленная нить закончилась");
        let _active = starter.join().expect("поток старта");
        assert_eq!(
            started_in_time,
            Ok(true),
            "{slow_operation}: старт съёмки не ждёт медленное чтение (замок каталога свободен)"
        );
    }
}
