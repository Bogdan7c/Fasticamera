//! Счётчики сцены у читателя и описание датчика «не сообщено» (`null`, а не заглушка).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use damage_support::{AbandonedTail, write_abandoned_scene};
use raw_series::scene::synthetic::{SyntheticScenePlan, write_synthetic_scene};
use raw_series::scene::{ClosingCounters, SceneEnding, SceneId, SceneReader, SceneStream, SensorKind};
use scene_support::*;

/// Закрытая сцена отдаёт счётчики итога, в том числе упоры пула приёмника кадров, которые писатель получил при закрытии.
#[test]
fn a_closed_scene_reports_its_counters_with_the_pool_exhaustions_given_at_closing() {
    let dir = common::TestDir::new("counters-closed");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, SceneStream::Main, 0..5);
    let mut closing = closing_with_journal(&scene, SceneEnding::Stopped);
    closing.reader_pool_exhaustions = 7;
    let _summary = writer.finish(closing).expect("закрыть сцену");

    let counters = open_reader(&scene).counters().recorded().expect("итог есть");
    assert_eq!(counters.reader_pool_exhaustions, 7);
    assert_eq!(counters.written, 5);
    assert_eq!(counters.camera_lost_frames, 0);
}

/// Нуль упоров пула — тоже результат: «посчитано, ноль», а не «нет данных».
#[test]
fn zero_pool_exhaustions_are_a_recorded_zero() {
    let dir = common::TestDir::new("counters-zero");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, SceneStream::Main, 0..2);
    finish_stopped(writer, &scene);

    match open_reader(&scene).counters() {
        ClosingCounters::Recorded(counters) => assert_eq!(counters.reader_pool_exhaustions, 0),
        ClosingCounters::NotRecorded => panic!("у закрытой сцены итог есть"),
    }
}

/// У оборванной сцены итога нет: нули манифеста-заготовки за результат не выдаются.
#[test]
fn an_abandoned_scene_has_no_counters_instead_of_invented_zeros() {
    let scene = write_abandoned_scene("counters-abandoned", AbandonedTail::AfterLastFrame);
    let reader = SceneReader::open(&scene.path).expect("брошенная сцена читается");
    assert_eq!(reader.counters(), ClosingCounters::NotRecorded);
    assert_eq!(reader.counters().recorded(), None);
}

/// Чего платформа не сообщила (шаг значений гравитации приложения), в сцене `None`; сообщённое хранится как есть.
#[test]
fn an_unreported_sensor_resolution_comes_back_as_none_and_a_reported_one_as_the_number() {
    let dir = common::TestDir::new("resolution-null");
    let scene = dir.path().join("scene");
    write_synthetic_scene(
        &scene,
        &SyntheticScenePlan::everything(SceneId::new("resolution-null").expect("номер")),
    )
    .expect("синтетическая сцена");
    let reader = SceneReader::open(&scene).expect("открыть");
    let resolution_of = |kind: SensorKind| {
        let (_, sensor) = reader
            .sensors()
            .into_iter()
            .find(|(_, sensor)| sensor.kind == kind)
            .unwrap_or_else(|| panic!("нет датчика {kind:?}"));
        sensor.description.as_ref().expect("описание есть").resolution
    };
    assert_eq!(resolution_of(SensorKind::Gravity), None);
    assert_eq!(resolution_of(SensorKind::Gyroscope), Some(0.001_220_703_1));
}
