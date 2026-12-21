//! Журнал и описания камер сцены: закрытая сцена сверяет сумму, сцена, оборванная сбоем, отдаёт то, что лежит на
//! диске, с честной пометкой «не сверено» (E81). Журнал оборванной сцены находится в каталоге по правилу формата.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use std::path::Path;

use common::TestDir;
use raw_series::scene::{
    JOURNAL_FILE_SUFFIX, JournalAtClosing, SceneEnding, SceneReadError, SceneReader, SceneWriter, SealCheck,
};
use scene_support::*;

const JOURNAL_TEXT: &str = "{\"k\":\"header\"}\n{\"k\":\"event\"}\n";
const DESCRIPTION: &[u8] = b"FCMD1234-description";

fn writer_with_one_frame(scene: &Path) -> SceneWriter {
    let mut writer = open_main(scene);
    write_plain(&mut writer, MAIN, 0..1);
    writer
}

/// Номер сцены, под которым её писали (из начального манифеста).
fn scene_name(scene: &Path) -> String {
    open_reader(scene).facts().scene_id.clone()
}

/// Оборванная сцена: писатель брошен без закрытия. Возвращает каталог.
fn abandoned_scene(dir: &TestDir) -> std::path::PathBuf {
    let scene = dir.path().join("scene");
    let writer = writer_with_one_frame(&scene);
    drop(writer);
    scene
}

fn write_journal(scene: &Path, name: &str) {
    std::fs::write(scene.join(name), JOURNAL_TEXT).unwrap();
}

// --- журнал ----------------------------------------------------------------------------------------

#[test]
fn closed_scene_journal_is_the_manifest_one_with_a_verified_sum_and_a_changed_byte_is_refused() {
    let dir = TestDir::new("unsealed-journal-closed");
    let scene = dir.path().join("scene");
    finish_stopped(writer_with_one_frame(&scene), &scene);

    let reader = open_reader(&scene);
    let journal = reader.journal_file().unwrap().expect("журнал привязан");
    assert_eq!(journal.path, scene.join(JOURNAL_NAME));
    assert_eq!(journal.check, SealCheck::Verified);
    assert_eq!(Some(journal.path), reader.journal_path().unwrap());

    // Байт подменён, длина та же: отличить может только сумма из манифеста.
    let file = scene.join(JOURNAL_NAME);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[3] ^= 0x01;
    std::fs::write(&file, bytes).unwrap();
    assert!(matches!(reader.journal_file(), Err(SceneReadError::Damaged { .. })));
    assert!(matches!(reader.journal_path(), Err(SceneReadError::Damaged { .. })));
}

#[test]
fn closed_scene_without_a_journal_has_none_even_if_a_stray_journal_lies_nearby() {
    let dir = TestDir::new("unsealed-journal-closed-missing");
    let scene = dir.path().join("scene");
    let writer = writer_with_one_frame(&scene);
    let mut closing = closing_with_journal(&scene, SceneEnding::Stopped);
    closing.journal = JournalAtClosing::Missing {
        reason: "журнал выключен".to_owned(),
    };
    let _summary = writer.finish(closing).unwrap();
    // Закрытая сцена верит манифесту, а не маске: чужой файл рядом журналом не становится.
    write_journal(&scene, "stray.journal.jsonl");

    assert_eq!(open_reader(&scene).journal_file().unwrap(), None);
}

#[test]
fn abandoned_scene_journal_is_found_by_the_exact_scene_name_and_marked_as_not_sealed() {
    let dir = TestDir::new("unsealed-journal-exact");
    let scene = abandoned_scene(&dir);
    let exact = format!("{}{JOURNAL_FILE_SUFFIX}", scene_name(&scene));
    write_journal(&scene, &exact);

    let reader = open_reader(&scene);
    let journal = reader.journal_file().unwrap().expect("журнал найден");
    assert_eq!(journal.path, scene.join(&exact));
    assert_eq!(journal.check, SealCheck::NotSealedSceneUnclosed);
    assert_eq!(std::fs::read_to_string(&journal.path).unwrap(), JOURNAL_TEXT);
    // Прежний метод не менялся: у оборванной сцены связи с журналом нет.
    assert_eq!(reader.journal_path().unwrap(), None);
}

#[test]
fn abandoned_scene_exact_journal_name_wins_over_other_journal_files() {
    let dir = TestDir::new("unsealed-journal-exact-wins");
    let scene = abandoned_scene(&dir);
    let exact = format!("{}{JOURNAL_FILE_SUFFIX}", scene_name(&scene));
    write_journal(&scene, &exact);
    write_journal(&scene, "old-run.journal.jsonl");

    let journal = open_reader(&scene).journal_file().unwrap().expect("журнал найден");
    assert_eq!(journal.path, scene.join(&exact));
}

#[test]
fn abandoned_scene_without_an_exact_name_takes_the_only_journal_file() {
    let dir = TestDir::new("unsealed-journal-only");
    let scene = abandoned_scene(&dir);
    write_journal(&scene, "clip.journal.jsonl");
    // Похожие, но не журналы: хвост другой.
    write_journal(&scene, "clip.journal.jsonl.bak");
    write_journal(&scene, "notes.jsonl");

    let journal = open_reader(&scene).journal_file().unwrap().expect("журнал найден");
    assert_eq!(journal.path, scene.join("clip.journal.jsonl"));
    assert_eq!(journal.check, SealCheck::NotSealedSceneUnclosed);
}

#[test]
fn abandoned_scene_without_any_journal_has_none() {
    let dir = TestDir::new("unsealed-journal-none");
    let scene = abandoned_scene(&dir);
    assert_eq!(open_reader(&scene).journal_file().unwrap(), None);
}

#[test]
fn abandoned_scene_with_two_unrelated_journals_is_ambiguous_and_names_both() {
    let dir = TestDir::new("unsealed-journal-ambiguous");
    let scene = abandoned_scene(&dir);
    write_journal(&scene, "b.journal.jsonl");
    write_journal(&scene, "a.journal.jsonl");

    match open_reader(&scene).journal_file() {
        Err(SceneReadError::JournalAmbiguous { files }) => {
            assert_eq!(files, ["a.journal.jsonl", "b.journal.jsonl"]);
        }
        other => panic!("ждали «неоднозначно», получили {other:?}"),
    }
}

#[test]
fn series_version_one_has_no_journal_file() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_series");
    let reader = SceneReader::open(&fixture).expect("серия читается");
    assert_eq!(reader.journal_file().unwrap(), None);
}

// --- описания камер --------------------------------------------------------------------------------

#[test]
fn closed_scene_camera_description_is_verified_and_a_changed_byte_is_refused() {
    let dir = TestDir::new("unsealed-camera-closed");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_camera_description("2", DESCRIPTION).unwrap();
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let text = reader.camera_description_text("2").unwrap().expect("описание записано");
    assert_eq!(text.bytes, DESCRIPTION);
    assert_eq!(text.check, SealCheck::Verified);
    assert_eq!(reader.camera_description_text("3").unwrap(), None);
    assert_eq!(reader.camera_description("3").unwrap(), None);

    let file = scene.join("camera-2.description.bin");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[0] ^= 0x01;
    std::fs::write(&file, bytes).unwrap();
    assert!(matches!(
        reader.camera_description_text("2"),
        Err(SceneReadError::Damaged { .. })
    ));
    assert!(matches!(
        reader.camera_description("2"),
        Err(SceneReadError::Damaged { .. })
    ));
}

#[test]
fn abandoned_scene_camera_description_is_given_marked_as_not_sealed() {
    let dir = TestDir::new("unsealed-camera-abandoned");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_camera_description("2", DESCRIPTION).unwrap();
    drop(writer);

    let reader = open_reader(&scene);
    let text = reader.camera_description_text("2").unwrap().expect("описание найдено");
    assert_eq!(text.bytes, DESCRIPTION);
    assert_eq!(text.check, SealCheck::NotSealedSceneUnclosed);
    // Прежний метод отдаёт те же байты, как и раньше.
    assert_eq!(reader.camera_description("2").unwrap().as_deref(), Some(DESCRIPTION));
    assert_eq!(reader.camera_description_text("3").unwrap(), None);
}
