//! Эталон сцены версии 2 в репозитории: `tests/fixtures/v2_scene/`.
//!
//! * `committed_scene_is_usable…` — эталон читается, проходит проверку и отдаёт те же кадры, что задумал
//!   генератор. Эталон заморожен: когда появится следующая версия формата, он докажет, что старые сцены
//!   владельца всё ещё читаются (FR56);
//! * `current_writer_reproduces…` — писатель выдаёт тот же каталог байт в байт: формат не дрейфует незаметно;
//! * `regenerate_v2_scene_fixture` — запускается вручную при осознанном изменении формата. Пока сцен с телефона
//!   нет, эталон можно перегенерировать; после первой настоящей сцены новая форма — это новая версия и новый
//!   эталон рядом.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::TestDir;
use raw_series::scene::synthetic::{SyntheticScenePlan, SyntheticTruth, write_synthetic_scene};
use raw_series::scene::{FrameQuery, SceneCompletion, SceneEnding, SceneId, SceneReader, SceneStream, verify_scene};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2_scene")
}

fn fixture_plan() -> SyntheticScenePlan {
    SyntheticScenePlan::everything(SceneId::new("fixture-v2").expect("номер"))
}

fn write_fixture(directory: &Path) -> SyntheticTruth {
    write_synthetic_scene(directory, &fixture_plan()).expect("синтетическая сцена")
}

fn files_of(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(directory)
        .expect("каталог")
        .map(|entry| {
            let path = entry.expect("файл").path();
            let name = path.file_name().expect("имя").to_string_lossy().into_owned();
            (name, std::fs::read(&path).expect("байты"))
        })
        .collect()
}

#[test]
#[ignore = "генератор эталона: запускать вручную при осознанном изменении формата"]
fn regenerate_v2_scene_fixture() {
    let directory = fixture_dir();
    if directory.exists() {
        std::fs::remove_dir_all(&directory).expect("убрать старый эталон");
    }
    write_fixture(&directory);
}

#[test]
fn current_writer_reproduces_the_committed_scene_byte_for_byte() {
    let workspace = TestDir::new("v2-fixture");
    let directory = workspace.path().join("scene");
    write_fixture(&directory);
    let (written, committed) = (files_of(&directory), files_of(&fixture_dir()));
    let names = |files: &BTreeMap<String, Vec<u8>>| files.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&written), names(&committed), "другой набор файлов");
    for (name, bytes) in &written {
        assert!(bytes == &committed[name], "файл {name} отличается от эталона");
    }
}

#[test]
fn committed_scene_is_usable_and_holds_the_planned_frames() {
    let directory = fixture_dir();
    let report = verify_scene(&directory).expect("эталон читается");
    assert!(report.is_usable(), "эталон негоден: {:?}", report.problems);

    let workspace = TestDir::new("v2-fixture-truth");
    let truth = write_fixture(&workspace.path().join("scene"));
    let mut reader = SceneReader::open(&directory).expect("эталон открывается");
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::Stopped
        }
    );
    for stream in SceneStream::ALL {
        let planned = truth.frames_of(stream);
        assert_eq!(reader.frame_count(stream).expect("поток"), planned.len() as u64);
        for expected in planned {
            let header = expected.header.frame;
            let index = reader
                .find_frame(stream, FrameQuery::Sequence(header.sequence))
                .expect("поиск")
                .expect("кадр на месте");
            let frame = reader.frame(stream, index).expect("кадр");
            assert_eq!(frame.passport.capture, header.capture);
            assert_eq!(frame.passport.sensor_timestamp, header.sensor_timestamp);
            let regions = frame.bytes.read_regions().expect("байты");
            assert_eq!(
                regions[0].bytes,
                fixture_plan().layout.frame_bytes(stream, header.sequence)
            );
        }
    }
}

/// Синтетическая сцена проходит ту же проверку, которой сценарий переноса решает судьбу записи на телефоне.
#[test]
fn check_binary_accepts_the_committed_scene() {
    let output = Command::new(env!("CARGO_BIN_EXE_raw-series-check"))
        .arg(fixture_dir())
        .output()
        .expect("запуск проверки");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("отчёт JSON");
    assert_eq!(output.status.code(), Some(0), "отчёт: {report}");
    assert_eq!(report["format_version"], 2);
    assert_eq!(report["streams"][0]["frames"], 26);
    assert_eq!(report["streams"][1]["frames"], 11);
}
