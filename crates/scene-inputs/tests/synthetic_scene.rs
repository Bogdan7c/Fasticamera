//! Читатель входов на синтетической сцене «всё, что умеет формат»: две камеры, смена объектива, пауза, потери,
//! датчики, звук, снимки конфигурации, описания камер. Правду о сцене знает генератор (`SyntheticTruth`).
//!
//! Журнал у такой сцены — заглушка без схемы: читатель обязан назвать его нечитаемым, а всё остальное отдавать.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use raw_series::FrameIndex;
use raw_series::scene::synthetic::{
    SyntheticScenePlan, SyntheticTruth, camera_description_blob, write_synthetic_scene,
};
use raw_series::scene::{SceneId, SceneItem, SensorKind};
use scene_inputs::{
    ConfigPart, FrameQuery, JournalInputsState, JournalProblem, SceneClosure, SceneInputs, SceneStream, SealCheck,
    WarmUpBoundary,
};
use support::TestDir;

fn open_everything(dir: &TestDir) -> (SceneInputs, SyntheticTruth) {
    let scene = dir.join("scene");
    let plan = SyntheticScenePlan::everything(SceneId::new("20261221-synthetic").expect("номер"));
    let truth = write_synthetic_scene(&scene, &plan).expect("синтетическая сцена");
    (SceneInputs::open(&scene).expect("сцена открывается"), truth)
}

#[test]
fn frames_of_both_cameras_come_back_with_their_passports_and_camera_answers() {
    let dir = TestDir::new("synthetic-frames");
    let (mut inputs, truth) = open_everything(&dir);

    for stream in [SceneStream::Main, SceneStream::Secondary] {
        let written = truth.frames_of(stream);
        assert_eq!(inputs.frame_count(stream).unwrap(), written.len() as u64, "{stream}");
        for (index, expected) in written.iter().enumerate() {
            let frame = inputs.frame(stream, FrameIndex(index as u64)).expect("кадр читается");
            assert_eq!(frame.passport.sequence, expected.header.frame.sequence);
            assert_eq!(frame.passport.sensor_timestamp, expected.header.frame.sensor_timestamp);
            assert_eq!(
                frame.passport.capture, expected.header.frame.capture,
                "ответ камеры кадра {index}"
            );
            // Найти кадр можно и по метке сенсора, и по номеру кадра камеры.
            let by_time = inputs
                .find_frame(stream, FrameQuery::At(expected.header.frame.sensor_timestamp))
                .expect("поиск по метке");
            assert_eq!(by_time, Some(FrameIndex(index as u64)));
        }
    }
    // Лента сцены отдаёт те же кадры и называет дыры отдельными событиями.
    let timeline_frames = inputs
        .timeline()
        .filter_map(|item| match item.expect("лента читается") {
            SceneItem::Frame(frame) => Some(frame),
            SceneItem::StreamBegan(_) | SceneItem::Gap(_) => None,
        })
        .count();
    assert_eq!(timeline_frames, truth.frames.len());
}

#[test]
fn brief_sensors_audio_config_and_camera_descriptions_are_all_reachable() {
    let dir = TestDir::new("synthetic-rest");
    let (inputs, truth) = open_everything(&dir);

    let brief = inputs.brief();
    assert_eq!(brief.scene_id, "20261221-synthetic");
    assert_eq!(brief.format_version, 2);
    assert_eq!(brief.build_revision.as_deref(), Some("0123abcd"));
    assert_eq!(brief.closure, SceneClosure::Closed);
    assert_eq!(brief.streams, [SceneStream::Main, SceneStream::Secondary]);
    assert_eq!(brief.described_cameras, ["1", "2", "3"]);
    let warm_up_end = truth.warm_up_end.expect("сценарий отмечает конец разгона");
    assert!(
        matches!(brief.warm_up, WarmUpBoundary::EndsAt { first_useful_frame, .. } if first_useful_frame == warm_up_end),
        "{:?}",
        brief.warm_up
    );

    // Датчики: гироскоп отдаёт ровно те показания, что записал генератор.
    let gyro_truth = truth
        .sensors
        .iter()
        .find(|sensor| sensor.descriptor.kind == SensorKind::Gyroscope)
        .expect("гироскоп записан");
    let from = gyro_truth.samples.first().expect("отсчёты есть").time;
    let to = gyro_truth.samples.last().unwrap().time;
    let gyro = inputs
        .sensor_with_kind(SensorKind::Gyroscope)
        .expect("гироскоп в сцене");
    assert_eq!(inputs.sensor_window(gyro, from, to).unwrap().inside, gyro_truth.samples);
    assert!(inputs.sensor_with_kind(SensorKind::Gravity).is_some());

    assert!(inputs.audio().is_some(), "звук в сцене есть");
    assert!(inputs.audio_lines().expect("индекс звука").count() > 0);

    // Конфигурация: список частей и каждая часть со статусом проверки печатью.
    let parts = inputs.config_parts();
    for expected in [ConfigPart::AppSettings, ConfigPart::White] {
        assert!(parts.contains(&expected), "{expected} в списке частей");
    }
    let white = inputs.config_text(&ConfigPart::White).unwrap().expect("белое есть");
    assert_eq!(white.check, SealCheck::Verified);
    assert_eq!(white.bytes, br#"{"kelvin":5200,"origin":"phone","auto":false}"#);
    assert!(
        inputs.config_text(&ConfigPart::Look).unwrap().is_none(),
        "вида в сцене нет"
    );

    // Описание камеры лежит байт в байт, как его отдала платформа.
    let description = inputs.camera_description("1").unwrap().expect("описание есть");
    assert_eq!(description.bytes, camera_description_blob("1"));
    assert_eq!(description.check, SealCheck::Verified);
    assert!(inputs.camera_description("нет-такой").unwrap().is_none());
}

#[test]
fn the_stub_journal_of_the_generator_is_reported_as_unreadable_not_as_empty() {
    let dir = TestDir::new("synthetic-stub-journal");
    let (inputs, _truth) = open_everything(&dir);
    // У заглушки генератора заголовок без схемы: это не журнал, и «входов нет» об этом говорить нельзя.
    assert!(
        matches!(
            inputs.journal(),
            JournalInputsState::Unreadable(JournalProblem::Reading(_))
        ),
        "{:?}",
        inputs.journal()
    );
}
