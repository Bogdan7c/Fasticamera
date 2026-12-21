//! Тесты файлового склада снимков: что реально лежит на диске после каждого пути.

use shell_contract::still_media::{MediaStoreError, MediaStoreService, PendingMediaRequest};

use super::*;
use crate::run_journal::JOURNAL_FILE_NAME;
use crate::test_support::{ManualClock, TempDir, read_json_lines};

fn request(relative_path: &str, display_name: &str) -> PendingMediaRequest {
    PendingMediaRequest {
        display_name: display_name.to_owned(),
        mime_type: "image/jpeg".to_owned(),
        relative_path: relative_path.to_owned(),
        date_taken_millis: 0,
    }
}

struct Rig {
    photos: TempDir,
    journal_dir: TempDir,
    journal: RunJournal,
    store: DesktopMediaStore,
}

fn rig() -> Rig {
    let photos = TempDir::new("photos");
    let journal_dir = TempDir::new("photos-journal");
    let journal = RunJournal::open(journal_dir.path(), ManualClock::starting_at(0)).expect("журнал");
    let store = DesktopMediaStore::new(photos.path().to_owned(), journal.clone());
    Rig {
        photos,
        journal_dir,
        journal,
        store,
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("каталог читается")
        .map(|entry| entry.expect("запись").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn published_file_has_written_bytes_and_no_draft_is_left() {
    let rig = rig();
    let mut pending = rig
        .store
        .create_pending(&request("DCIM/Camera", "IMG_1.JPG"))
        .expect("черновик");
    let camera_dir = rig.photos.path().join("DCIM/Camera");
    assert_eq!(
        names_in(&camera_dir),
        vec![".IMG_1.JPG.draft"],
        "до публикации виден только черновик"
    );

    pending.write_all(b"jpeg-").expect("запись");
    pending.write_all(b"bytes").expect("запись");
    let published = pending.publish().expect("публикация");

    assert_eq!(
        std::fs::read(camera_dir.join("IMG_1.JPG")).expect("файл есть"),
        b"jpeg-bytes"
    );
    assert_eq!(names_in(&camera_dir), vec!["IMG_1.JPG"], "черновика не осталось");
    assert_eq!(published.uri, format!("file://{}/IMG_1.JPG", camera_dir.display()));
}

#[test]
fn discard_removes_the_draft_and_publishes_nothing() {
    let rig = rig();
    let mut pending = rig.store.create_pending(&request("", "IMG_2.JPG")).expect("черновик");
    pending.write_all(b"half").expect("запись");

    pending.discard();

    assert!(
        names_in(rig.photos.path()).is_empty(),
        "ни черновика, ни итогового файла"
    );
}

#[test]
fn dropping_without_result_removes_the_draft() {
    let rig = rig();
    {
        let mut pending = rig.store.create_pending(&request("", "IMG_3.JPG")).expect("черновик");
        pending.write_all(b"half").expect("запись");
        assert_eq!(names_in(rig.photos.path()), vec![".IMG_3.JPG.draft"]);
    }
    assert!(
        names_in(rig.photos.path()).is_empty(),
        "контракт: недописанный файл не остаётся"
    );
    let lines = read_json_lines(&rig.journal_dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines.last().expect("есть записи")["call"], "drop_without_result");
}

#[test]
fn publishing_over_an_existing_file_fails_and_keeps_the_old_file() {
    let rig = rig();
    std::fs::write(rig.photos.path().join("IMG_4.JPG"), b"old photo").expect("старый снимок");
    let mut pending = rig.store.create_pending(&request("", "IMG_4.JPG")).expect("черновик");
    pending.write_all(b"new photo").expect("запись");

    let error = pending.publish().expect_err("перезаписи нет");

    assert!(
        matches!(error, MediaStoreError::Io(_)),
        "ошибка ввода-вывода, а не успех: {error:?}"
    );
    assert_eq!(
        std::fs::read(rig.photos.path().join("IMG_4.JPG")).expect("файл"),
        b"old photo"
    );
    assert_eq!(names_in(rig.photos.path()), vec!["IMG_4.JPG"], "черновик убран");
}

#[test]
fn unsafe_names_and_directories_are_refused_before_touching_the_disk() {
    let rig = rig();
    for (directory, name) in [
        ("", "../escape.jpg"),
        ("", "a/b.jpg"),
        ("", ""),
        ("", ".hidden"),
        ("", "nul\0name"),
        ("../outside", "IMG.JPG"),
        ("/etc", "IMG.JPG"),
    ] {
        let result = rig.store.create_pending(&request(directory, name));
        assert!(
            matches!(result, Err(MediaStoreError::Platform(_))),
            "{directory:?} / {name:?} должен быть отклонён"
        );
    }
    assert!(names_in(rig.photos.path()).is_empty(), "на диске ничего не создано");
    assert!(rig.journal.count(StubService::MediaStore) >= 7, "отказы тоже записаны");
}

#[test]
fn photos_dir_that_is_a_file_gives_a_typed_io_error() {
    let rig = rig();
    let blocker = rig.photos.path().join("not-a-dir");
    std::fs::write(&blocker, b"x").expect("файл-помеха");
    let store = DesktopMediaStore::new(blocker, rig.journal.clone());

    let result = store.create_pending(&request("DCIM", "IMG.JPG"));

    assert!(matches!(result, Err(MediaStoreError::Io(_))));
}

#[test]
fn journal_records_the_real_work_with_done_outcome() {
    let rig = rig();
    let pending = rig.store.create_pending(&request("", "IMG_5.JPG")).expect("черновик");
    pending.publish().expect("публикация");

    let lines = read_json_lines(&rig.journal_dir.path().join(JOURNAL_FILE_NAME));
    let calls: Vec<_> = lines.iter().map(|line| line["call"].as_str().expect("call")).collect();
    assert_eq!(calls, vec!["create_pending", "publish"]);
    assert!(
        lines
            .iter()
            .all(|line| line["outcome"] == "done" && line["service"] == "media_store")
    );
}

#[test]
fn sweep_removes_only_drafts_in_all_subdirectories() {
    let rig = rig();
    let nested = rig.photos.path().join("DCIM/Camera");
    std::fs::create_dir_all(&nested).expect("каталоги");
    std::fs::write(rig.photos.path().join(".a.jpg.draft"), b"d").expect("черновик 1");
    std::fs::write(nested.join(".b.heic.draft"), b"d").expect("черновик 2");
    std::fs::write(nested.join("IMG_6.JPG"), b"photo").expect("опубликованный снимок");
    std::fs::write(nested.join(".hidden"), b"keep").expect("чужой скрытый файл");
    std::fs::write(nested.join(".draft"), b"keep").expect("имя без середины не черновик");

    let removed = sweep_orphan_drafts(rig.photos.path()).expect("уборка");

    assert_eq!(removed, 2);
    assert_eq!(names_in(&nested), vec![".draft", ".hidden", "IMG_6.JPG"]);
    assert!(names_in(rig.photos.path()).iter().all(|name| name != ".a.jpg.draft"));
}

#[test]
fn sweep_of_missing_directory_is_zero_not_an_error() {
    let rig = rig();
    assert_eq!(
        sweep_orphan_drafts(&rig.photos.path().join("нет")).expect("нет каталога — нет работы"),
        0
    );
}

#[test]
fn sweep_of_a_file_instead_of_directory_is_a_typed_error_with_path() {
    let rig = rig();
    let file = rig.photos.path().join("file");
    std::fs::write(&file, b"x").expect("файл");

    let error = sweep_orphan_drafts(&file).expect_err("это не каталог");

    assert!(matches!(&error, DraftSweepError::ReadDir { path, .. } if path == &file));
}

#[test]
fn recorded_sweep_writes_the_count_into_the_journal() {
    let rig = rig();
    std::fs::write(rig.photos.path().join(".x.draft"), b"d").expect("черновик");

    let removed = sweep_orphan_drafts_recorded(rig.photos.path(), &rig.journal).expect("уборка");

    assert_eq!(removed, 1);
    let lines = read_json_lines(&rig.journal_dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines.last().expect("запись")["service"], "draft_sweep");
    assert_eq!(lines.last().expect("запись")["detail"], "удалено 1");
}

#[test]
fn file_uri_percent_encodes_everything_unsafe() {
    assert_eq!(file_uri(Path::new("/a b/ф.jpg")), "file:///a%20b/%D1%84.jpg");
}
