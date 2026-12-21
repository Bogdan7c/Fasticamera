//! Тесты папок настольной сборки: разбор XDG, создание каталогов, имена папок прогона.

use std::time::Duration;

use super::*;
use crate::test_support::TempDir;

fn environment(xdg: Option<&str>, home: Option<&str>) -> XdgEnvironment {
    XdgEnvironment {
        xdg_data_home: xdg.map(OsString::from),
        home: home.map(OsString::from),
    }
}

#[test]
fn xdg_data_home_wins_when_absolute() {
    let path = resolve_app_dir(&DataRoot::Xdg, &environment(Some("/data"), Some("/home/user"))).expect("путь");
    assert_eq!(path, PathBuf::from("/data/fasticamera-desktop"));
}

#[test]
fn relative_or_empty_xdg_data_home_is_ignored_and_home_is_used() {
    for bad in ["relative/dir", ""] {
        let path = resolve_app_dir(&DataRoot::Xdg, &environment(Some(bad), Some("/home/user"))).expect("путь");
        assert_eq!(
            path,
            PathBuf::from("/home/user/.local/share/fasticamera-desktop"),
            "XDG={bad:?}"
        );
    }
}

#[test]
fn home_fallback_when_xdg_is_missing() {
    let path = resolve_app_dir(&DataRoot::Xdg, &environment(None, Some("/home/user"))).expect("путь");
    assert_eq!(path, PathBuf::from("/home/user/.local/share/fasticamera-desktop"));
}

#[test]
fn no_usable_environment_is_a_typed_error() {
    for env in [environment(None, None), environment(Some("rel"), Some("also/relative"))] {
        assert!(matches!(
            resolve_app_dir(&DataRoot::Xdg, &env),
            Err(StorageError::NoDataHome)
        ));
    }
}

#[test]
fn explicit_root_ignores_the_environment() {
    let root = DataRoot::Explicit(PathBuf::from("/tmp/custom"));
    let path = resolve_app_dir(&root, &environment(Some("/data"), Some("/home/user"))).expect("путь");
    assert_eq!(path, PathBuf::from("/tmp/custom"));
}

#[test]
fn prepare_creates_all_four_directories_and_keeps_existing_files() {
    let temp = TempDir::new("storage-prepare");
    let app = temp.path().join("app");
    std::fs::create_dir_all(app.join("photos")).expect("каталог");
    std::fs::write(app.join("photos/IMG.JPG"), b"keep").expect("снимок");

    let dirs =
        DesktopDirectories::prepare_with_environment(&DataRoot::Explicit(app.clone()), &XdgEnvironment::default())
            .expect("папки");

    assert_eq!(dirs.app_dir, app);
    assert_eq!(dirs.photos_dir, app.join("photos"));
    assert_eq!(dirs.journals_dir, app.join("journals"));
    assert_eq!(dirs.runs_root, app.join("runs"));
    for directory in [&dirs.app_dir, &dirs.photos_dir, &dirs.journals_dir, &dirs.runs_root] {
        assert!(directory.is_dir(), "{} создана", directory.display());
    }
    assert_eq!(
        std::fs::read(app.join("photos/IMG.JPG")).expect("файл"),
        b"keep",
        "чужое не тронуто"
    );
}

#[test]
fn prepare_under_a_file_reports_the_failing_path() {
    let temp = TempDir::new("storage-blocked");
    let blocker = temp.path().join("file");
    std::fs::write(&blocker, b"x").expect("файл");
    let target = blocker.join("app");

    let error =
        DesktopDirectories::prepare_with_environment(&DataRoot::Explicit(target.clone()), &XdgEnvironment::default())
            .expect_err("под файлом каталог не создать");

    assert!(matches!(&error, StorageError::CreateDir { path, .. } if path == &target));
}

#[test]
fn run_stamp_matches_known_utc_moments() {
    // Эталоны получены независимо: python3 datetime.fromtimestamp(t, UTC).
    for (seconds, expected) in [
        (0, "19700101T000000Z"),
        (86_399, "19700101T235959Z"),
        (951_782_400, "20000229T000000Z"),
        (1_709_164_800, "20240229T000000Z"),
        (1_735_689_599, "20241231T235959Z"),
        (1_767_225_600, "20260101T000000Z"),
        (4_102_444_799, "20991231T235959Z"),
    ] {
        assert_eq!(format_run_stamp(seconds), expected, "секунды {seconds}");
    }
}

#[test]
fn run_dirs_are_unique_within_the_same_second_and_exist_on_disk() {
    let temp = TempDir::new("storage-runs");
    let dirs = DesktopDirectories::prepare_with_environment(
        &DataRoot::Explicit(temp.path().join("app")),
        &XdgEnvironment::default(),
    )
    .expect("папки");
    let moment = UNIX_EPOCH + Duration::from_secs(1_767_225_600);

    let first = dirs.create_run_dir_at(moment).expect("прогон 1");
    let second = dirs.create_run_dir_at(moment).expect("прогон 2");
    let third = dirs.create_run_dir_at(moment).expect("прогон 3");

    let names: Vec<_> = [&first, &second, &third]
        .iter()
        .map(|path| path.file_name().expect("имя").to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["20260101T000000Z", "20260101T000000Z-2", "20260101T000000Z-3"]
    );
    assert!(first.is_dir() && second.is_dir() && third.is_dir());
    assert_eq!(first.parent(), Some(dirs.runs_root.as_path()));
}

#[test]
fn run_dir_before_epoch_is_a_typed_error() {
    let temp = TempDir::new("storage-epoch");
    let dirs = DesktopDirectories::prepare_with_environment(
        &DataRoot::Explicit(temp.path().join("app")),
        &XdgEnvironment::default(),
    )
    .expect("папки");

    let before_epoch = UNIX_EPOCH - Duration::from_secs(5);
    assert!(matches!(
        dirs.create_run_dir_at(before_epoch),
        Err(StorageError::ClockBeforeEpoch)
    ));
}
