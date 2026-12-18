//! Тесты наблюдателя каталога: «нет / одна / несколько» новых сцен, чужие файлы, отсутствующий корень.

use super::super::raw_scene_test_support::ScenesRoot;
use super::*;

#[test]
fn a_scene_that_appears_after_begin_is_the_only_new_scene_with_its_full_path() {
    let root = ScenesRoot::new("watch-one");
    root.write_plain("old", 2);
    let watch = SceneDirectoryWatch::begin(root.path()).expect("список читается");

    assert_eq!(
        watch.new_scenes().expect("список"),
        NewScenes::None,
        "до появления сцены новых нет"
    );
    root.write_plain("fresh", 2);

    assert_eq!(
        watch.new_scenes().expect("список"),
        NewScenes::One(NewScene {
            name: "fresh".to_owned(),
            directory: root.path().join("fresh"),
        })
    );
}

#[test]
fn two_new_scenes_are_ambiguous_and_both_are_named() {
    let root = ScenesRoot::new("watch-two");
    let watch = SceneDirectoryWatch::begin(root.path()).expect("список");
    root.write_plain("b-scene", 2);
    root.write_plain("a-scene", 2);

    assert_eq!(
        watch.new_scenes().expect("список"),
        NewScenes::Several(vec!["a-scene".to_owned(), "b-scene".to_owned()]),
        "имена отсортированы: отчёт не зависит от порядка обхода каталога"
    );
}

#[test]
fn a_missing_root_is_an_empty_list_and_the_first_scene_creates_it() {
    let root = ScenesRoot::new("watch-missing-root");
    let missing = root.path().join("raw-scenes");
    let watch = SceneDirectoryWatch::begin(&missing).expect("отсутствующий корень — не ошибка");

    assert_eq!(watch.new_scenes().expect("список"), NewScenes::None);
    std::fs::create_dir_all(missing.join("first")).expect("каталог сцены");

    assert!(matches!(watch.new_scenes().expect("список"), NewScenes::One(scene) if scene.name == "first"));
}

#[test]
fn loose_files_in_the_root_are_not_scenes() {
    let root = ScenesRoot::new("watch-files");
    let watch = SceneDirectoryWatch::begin(root.path()).expect("список");
    std::fs::write(root.path().join("notes.txt"), b"hello").expect("файл");

    assert_eq!(watch.new_scenes().expect("список"), NewScenes::None);
}

#[test]
fn a_root_that_is_a_file_is_an_error_naming_the_path() {
    let root = ScenesRoot::new("watch-root-is-file");
    let file = root.path().join("not-a-directory");
    std::fs::write(&file, b"x").expect("файл");

    let error = SceneDirectoryWatch::begin(&file).expect_err("файл — не каталог");

    assert!(error.to_string().contains("not-a-directory"), "{error}");
}
