//! Проверки ссылки на последний запуск.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use super::*;
use crate::test_dirs::ScratchDir;

#[test]
fn publish_points_to_the_run_and_a_second_run_replaces_it_atomically() {
    let scratch = ScratchDir::new("link").expect("временная папка");
    let runs_root = scratch.path();
    let first = runs_root.join("20261221T100000Z");
    let second = runs_root.join("20261221T110000Z");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::write(second.join("marker"), "second").unwrap();

    let first_link = LatestLink::publish(runs_root, &first).unwrap();
    assert_eq!(
        std::fs::read_link(runs_root.join(LATEST_LINK_NAME)).unwrap(),
        first_link.target()
    );

    let second_link = LatestLink::publish(runs_root, &second).unwrap();
    // Через ссылку виден файл НОВОЙ папки: ссылка заменена.
    assert_eq!(
        std::fs::read_to_string(runs_root.join("latest/marker")).unwrap(),
        "second"
    );
    // Старый запуск, останавливаясь, чужую (новую) ссылку не трогает.
    assert_eq!(first_link.retire().unwrap(), LinkRetirement::TakenOverByNewerRun);
    assert!(runs_root.join("latest/marker").exists());
    assert_eq!(second_link.retire().unwrap(), LinkRetirement::Removed);
    assert!(std::fs::symlink_metadata(runs_root.join(LATEST_LINK_NAME)).is_err());
}

#[test]
fn retire_after_link_vanished_is_not_an_error() {
    let scratch = ScratchDir::new("link-gone").expect("временная папка");
    let run = scratch.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let link = LatestLink::publish(scratch.path(), &run).unwrap();
    std::fs::remove_file(scratch.path().join(LATEST_LINK_NAME)).unwrap();
    assert_eq!(link.retire().unwrap(), LinkRetirement::AlreadyGone);
}

#[test]
fn run_dir_without_a_name_is_rejected() {
    let scratch = ScratchDir::new("link-noname").expect("временная папка");
    let error = LatestLink::publish(scratch.path(), std::path::Path::new("/")).unwrap_err();
    assert!(matches!(error, LatestLinkError::NoRunName(_)), "{error}");
}
