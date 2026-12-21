//! Размещение входов на синтетической сцене с двумя камерами: кадр ищется по метке сенсора в обоих потоках, а номер
//! кадра камеры (у каждой камеры свой) служит проверкой.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use frame_journal::input_reader::{InputLine, JournalInput};
use frame_journal::record::{
    CameraFrameInput, ExposureBiasInput, FrameAnchor, InputAction, InputCause, InputContext, MetaState,
};
use raw_series::scene::synthetic::{SyntheticScenePlan, SyntheticTruth, write_synthetic_scene};
use raw_series::scene::{SceneId, SceneReader, SceneStream};

use super::*;
use crate::brief::WarmUpBoundary;

struct Fixture {
    _directory: std::path::PathBuf,
    truth: SyntheticTruth,
    frames: SceneFrameIndex,
    warm_up: WarmUpBoundary,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Уборка после теста: ошибка удаления на результат проверки не влияет.
        let _ = std::fs::remove_dir_all(&self._directory);
    }
}

fn fixture(label: &str) -> Fixture {
    let directory = std::env::temp_dir().join(format!("scene-inputs-placement-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let plan = SyntheticScenePlan::everything(SceneId::new("20261221-placement").unwrap());
    let truth = write_synthetic_scene(&directory, &plan).expect("синтетическая сцена");
    let reader = SceneReader::open(&directory).expect("сцена открывается");
    let brief = crate::brief::SceneBrief::of_scene(reader.facts(), reader.completion(), reader.streams());
    let frames = SceneFrameIndex::build(&reader, &brief.warm_up).expect("индекс кадров");
    Fixture {
        _directory: directory,
        truth,
        frames,
        warm_up: brief.warm_up,
    }
}

fn camera_frame_line(n: u64, sequence: u64, sensor_ns: i64) -> InputLine {
    InputLine {
        n,
        t_ns: n * 1_000,
        input: JournalInput::CameraFrame(CameraFrameInput {
            seq: sequence,
            sensor_ns,
            frame_number: None,
            exposure_ns: None,
            iso: None,
            frame_duration_ns: None,
            meta: MetaState::Paired,
            missing_reason: None,
        }),
    }
}

fn probe_line(n: u64, anchor: Option<FrameAnchor>) -> InputLine {
    InputLine {
        n,
        t_ns: n * 1_000,
        input: JournalInput::ExposureBias(InputAction {
            context: InputContext {
                after: anchor,
                cause: InputCause::Command,
            },
            body: ExposureBiasInput { ev: 0.5 },
        }),
    }
}

fn location_of(placement: &InputPlacement) -> FrameLocation {
    match placement {
        InputPlacement::OnFrame { frame, .. } => *frame,
        other => panic!("ждали привязку к кадру, получили {other:?}"),
    }
}

#[test]
fn every_frame_of_both_cameras_is_found_by_its_timestamp_in_its_own_stream() {
    let fixture = fixture("both-cameras");
    let mut lines = Vec::new();
    let mut expected = Vec::new();
    for stream in [SceneStream::Main, SceneStream::Secondary] {
        for (index, frame) in fixture.truth.frames_of(stream).into_iter().enumerate() {
            let header = frame.header.frame;
            lines.push(camera_frame_line(
                lines.len() as u64 + 1,
                header.sequence.0,
                header.sensor_timestamp.as_nanos(),
            ));
            expected.push((stream, index as u64, header.sequence.0));
        }
    }

    let placed = place_inputs(&lines, &fixture.frames);

    assert_eq!(placed.len(), expected.len());
    for (input, (stream, index, sequence)) in placed.iter().zip(expected) {
        let location = location_of(&input.placement);
        assert_eq!(
            (location.stream, location.index.0, location.sequence.0),
            (stream, index, sequence)
        );
        assert!(matches!(
            input.placement,
            InputPlacement::OnFrame {
                key_source: FrameKeySource::RecordItself,
                sequence_check: SequenceCheck::Agrees,
                ..
            }
        ));
    }
}

#[test]
fn secondary_camera_frames_take_their_phase_from_the_common_sensor_time_scale() {
    let fixture = fixture("phase");
    let boundary = match fixture.warm_up {
        WarmUpBoundary::EndsAt { first_useful_frame, .. } => first_useful_frame.sensor_timestamp,
        other => panic!("ждали конец разгона, получили {other:?}"),
    };
    let secondary = fixture.truth.frames_of(SceneStream::Secondary);
    let lines: Vec<InputLine> = secondary
        .iter()
        .enumerate()
        .map(|(position, frame)| {
            camera_frame_line(
                position as u64 + 1,
                frame.header.frame.sequence.0,
                frame.header.frame.sensor_timestamp.as_nanos(),
            )
        })
        .collect();

    let placed = place_inputs(&lines, &fixture.frames);

    let phases: Vec<(bool, FramePhase)> = placed
        .iter()
        .zip(&secondary)
        .map(|(input, frame)| {
            (
                frame.header.frame.sensor_timestamp >= boundary,
                location_of(&input.placement).phase,
            )
        })
        .collect();
    assert!(
        phases.iter().any(|(is_useful, _)| *is_useful),
        "в сцене есть кадры после конца разгона"
    );
    for (is_useful, phase) in phases {
        assert_eq!(
            phase,
            if is_useful {
                FramePhase::Useful
            } else {
                FramePhase::WarmUp
            }
        );
    }
}

#[test]
fn a_record_without_a_key_follows_the_preceding_camera_frame_of_whatever_camera_it_was() {
    let fixture = fixture("order");
    let secondary = fixture.truth.frames_of(SceneStream::Secondary);
    let frame = secondary.first().expect("у второй камеры есть кадры").header.frame;
    // Приход кадра второй камеры и сразу за ним запись без ключа: место читается по `n`, поток — второй.
    let lines = vec![
        probe_line(1, None),
        camera_frame_line(2, frame.sequence.0, frame.sensor_timestamp.as_nanos()),
        probe_line(3, None),
    ];

    let placed = place_inputs(&lines, &fixture.frames);

    assert_eq!(placed[0].placement, InputPlacement::BeforeFirstFrame);
    let location = location_of(&placed[2].placement);
    assert_eq!(
        (location.stream, location.sequence),
        (SceneStream::Secondary, frame.sequence)
    );
    assert!(matches!(
        placed[2].placement,
        InputPlacement::OnFrame {
            key_source: FrameKeySource::PrecedingCameraFrame { camera_frame_n: 2 },
            ..
        }
    ));
}

#[test]
fn a_key_inside_the_scene_lands_between_its_neighbours_and_a_key_outside_it_is_not_in_the_scene() {
    let fixture = fixture("between");
    let main = fixture.truth.frames_of(SceneStream::Main);
    let first = main.first().expect("кадры есть").header.frame;
    let second = main.get(1).expect("второй кадр есть").header.frame;
    // Все кадры сцены по общей шкале сенсора: метка внутри и метки снаружи берутся относительно них.
    let mut every_timestamp: Vec<i64> = [SceneStream::Main, SceneStream::Secondary]
        .into_iter()
        .flat_map(|stream| fixture.truth.frames_of(stream))
        .map(|frame| frame.header.frame.sensor_timestamp.as_nanos())
        .collect();
    every_timestamp.sort_unstable();
    let earliest = *every_timestamp.first().unwrap();
    let latest = *every_timestamp.last().unwrap();
    // Метка сразу после первого кадра основного потока: ближайший кадр сцены после неё — любой поток.
    let inside = first.sensor_timestamp.as_nanos() + 1;
    let expected_next = *every_timestamp.iter().find(|&&timestamp| timestamp > inside).unwrap();
    assert!(expected_next <= second.sensor_timestamp.as_nanos());
    let anchor_at = |sensor_ns: i64| FrameAnchor {
        sensor_ns,
        seq: None,
        frame_number: None,
    };
    let lines = vec![
        probe_line(1, Some(anchor_at(inside))),
        probe_line(2, Some(anchor_at(latest + 1))),
        probe_line(3, Some(anchor_at(earliest - 1))),
    ];

    let placed = place_inputs(&lines, &fixture.frames);

    match placed[0].placement {
        InputPlacement::BetweenFrames {
            key,
            key_source,
            previous,
            next,
        } => {
            assert_eq!(key.sensor_ns, inside, "ключ сохранён как есть");
            assert_eq!(key_source, FrameKeySource::OwnersAnchor);
            assert_eq!(previous.sensor_timestamp, first.sensor_timestamp);
            assert_eq!(next.sensor_timestamp.as_nanos(), expected_next);
        }
        other => panic!("ждали «между кадрами», получили {other:?}"),
    }
    // Позже последнего кадра и раньше первого соседей с обеих сторон нет: метка вне сцены.
    assert!(
        matches!(placed[1].placement, InputPlacement::FrameNotInScene { .. }),
        "{:?}",
        placed[1]
    );
    assert!(
        matches!(placed[2].placement, InputPlacement::FrameNotInScene { .. }),
        "{:?}",
        placed[2]
    );
}
