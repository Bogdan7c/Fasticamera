//! Факты о начале сцены: опись памяти алгоритмов, разгон, белое, место в пределе и конец «приложение ушло в фон».

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use damage_support::*;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticScenePlan};
use raw_series::scene::{
    ConfigPart, KeptReason, MemoryKept, MemoryOwner, MemoryReset, SceneCompletion, SceneEnding, SceneFrameOutcome,
    SceneFrameRef, SceneMemory, SceneProblem, SceneVerifyWarning, SceneWarmUp, WarmUpEnd, WarmUpRecord,
};
use scene_support::*;

fn owner(name: &str) -> MemoryOwner {
    MemoryOwner::new(name).expect("владелец годится")
}

/// Ссылка на кадр основной камеры, записанный `write_plain`.
fn main_frame(sequence: u64) -> SceneFrameRef {
    SceneFrameRef {
        stream: MAIN,
        sequence: FrameSequence(sequence),
        sensor_timestamp: SensorTimestamp::from_nanos(time_of(sequence)),
    }
}

#[test]
fn memory_resets_kept_inputs_and_warm_up_end_come_back_exactly_as_recorded() {
    let dir = common::TestDir::new("start-facts-roundtrip");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    // Сброс называет кадр раньше, чем рекордер его записал: рендер чистит память до записи первого кадра.
    writer
        .record_memory_reset(MemoryReset {
            owner: owner("denoise_history"),
            frame: main_frame(0),
        })
        .expect("сброс");
    writer
        .record_memory_reset(MemoryReset {
            owner: owner("auto_exposure"),
            frame: main_frame(0),
        })
        .expect("сброс");
    writer
        .record_memory_kept(MemoryKept {
            owner: owner("white"),
            reason: KeptReason::Input,
        })
        .expect("вход");
    write_plain(&mut writer, MAIN, 0..6);
    writer.mark_warm_up_end(main_frame(4)).expect("конец разгона");
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    assert_eq!(
        reader.memory(),
        &SceneMemory::Recorded {
            reset: vec![
                MemoryReset {
                    owner: owner("denoise_history"),
                    frame: main_frame(0)
                },
                MemoryReset {
                    owner: owner("auto_exposure"),
                    frame: main_frame(0)
                },
            ],
            kept: vec![MemoryKept {
                owner: owner("white"),
                reason: KeptReason::Input
            }],
        }
    );
    assert_eq!(
        reader.warm_up(),
        &SceneWarmUp::Recorded(WarmUpRecord {
            duration_nanos: 3_000_000_000,
            ends: WarmUpEnd::Reached { frame: main_frame(4) },
        })
    );
    assert!(reader.has_useful_part());
    let report = verify(&scene);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
}

#[test]
fn a_scene_that_ended_before_the_warm_up_ended_has_no_useful_part() {
    let dir = common::TestDir::new("start-facts-no-useful");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..3);
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    assert_eq!(
        reader.warm_up(),
        &SceneWarmUp::Recorded(WarmUpRecord {
            duration_nanos: 3_000_000_000,
            ends: WarmUpEnd::NotReached
        })
    );
    assert!(!reader.has_useful_part());
    // Сцена целиком из разгона всё равно цела: годность файлов от этого не зависит.
    assert!(verify(&scene).is_usable());
    // Опись памяти не вели: так и сказано, а не «сброшена».
    assert_eq!(reader.memory(), &SceneMemory::NotRecorded);
}

#[test]
fn memory_and_warm_up_refusals_name_the_owner_or_the_frame_and_change_nothing() {
    let dir = common::TestDir::new("start-facts-refusals");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..3);
    writer
        .record_memory_reset(MemoryReset {
            owner: owner("denoise_history"),
            frame: main_frame(0),
        })
        .unwrap();
    // Владелец один раз: повтор как сброс и как «оставлено» отвергнут.
    assert_refused(&scene, "MemoryOwnerAlreadyRecorded", || {
        writer.record_memory_reset(MemoryReset {
            owner: owner("denoise_history"),
            frame: main_frame(1),
        })
    });
    assert_refused(&scene, "MemoryOwnerAlreadyRecorded", || {
        writer.record_memory_kept(MemoryKept {
            owner: owner("denoise_history"),
            reason: KeptReason::Input,
        })
    });
    // Конец разгона обязан называть записанный кадр.
    assert_refused(&scene, "WarmUpFrameNotWritten", || {
        writer.mark_warm_up_end(main_frame(50))
    });
    // Кадр с верным номером, но чужой меткой — тоже не тот кадр.
    let wrong_timestamp = SceneFrameRef {
        sensor_timestamp: SensorTimestamp::from_nanos(1),
        ..main_frame(2)
    };
    assert_refused(&scene, "WarmUpFrameNotWritten", || {
        writer.mark_warm_up_end(wrong_timestamp)
    });
    writer.mark_warm_up_end(main_frame(2)).expect("кадр записан");
    assert_refused(&scene, "WarmUpEndAlreadyMarked", || {
        writer.mark_warm_up_end(main_frame(2))
    });
    finish_stopped(writer, &scene);

    // Из повторов в манифесте осталось одно: только то, что записано до отказов.
    let reader = open_reader(&scene);
    assert_eq!(
        reader.memory(),
        &SceneMemory::Recorded {
            reset: vec![MemoryReset {
                owner: owner("denoise_history"),
                frame: main_frame(0)
            }],
            kept: vec![],
        }
    );
    assert_eq!(reader.warm_up().end_frame(), Some(main_frame(2)));
}

#[test]
fn memory_owner_names_follow_the_documented_pattern() {
    for good in ["a", "denoise_history", "x9_y", &"a".repeat(64)] {
        assert!(MemoryOwner::new(good).is_ok(), "{good}");
    }
    for bad in ["", "A", "9a", "a-b", "a b", "ё", &"a".repeat(65)] {
        assert!(MemoryOwner::new(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn verify_names_a_reset_or_warm_up_end_that_points_at_a_frame_the_scene_does_not_have() {
    let scene = everything_scene("start-facts-dangling");
    assert!(verify(&scene.path).problems.is_empty());
    let truth_end = scene.truth.warm_up_end.expect("в сцене «всё сразу» разгон кончился");
    let original = read_bytes(&scene.path.join("series.json"));
    let sequence = truth_end.sequence.0;
    let broken = reseal_manifest(&original, |text| {
        text.replace(&format!("\"sequence\": {sequence},"), "\"sequence\": 424242,")
    });
    std::fs::write(scene.path.join("series.json"), broken).unwrap();
    let report = verify(&scene.path);
    assert!(!report.is_usable());
    let named = report.problems.iter().any(|problem| {
        matches!(problem, SceneProblem::Disagreement { detail, .. } if detail.contains("конец разгона") && detail.contains("424242"))
    });
    assert!(named, "{:?}", report.problems);
}

/// Сброс памяти по кадру, которого в сцене нет, — предупреждение, а не негодность: рендер сбрасывает память раньше
/// записи кадра, и запись могла не состояться.
#[test]
fn a_reset_that_points_at_a_missing_frame_is_a_warning_and_the_scene_stays_usable() {
    let scene = everything_scene("start-facts-dangling-reset");
    let reset_frame = scene.truth.memory_resets[0].frame;
    let original = read_bytes(&scene.path.join("series.json"));
    let broken = reseal_manifest(&original, |text| {
        text.replace(
            &format!("\"sequence\": {},", reset_frame.sequence.0),
            "\"sequence\": 424242,",
        )
    });
    std::fs::write(scene.path.join("series.json"), broken).unwrap();
    let report = verify(&scene.path);
    assert!(report.is_usable(), "{:?}", report.problems);
    let owners: Vec<&str> = report
        .warnings
        .iter()
        .filter_map(|warning| match warning {
            SceneVerifyWarning::MemoryResetFrameNotInScene { owner, detail } => {
                assert!(detail.contains("424242"), "{detail}");
                Some(owner.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(owners, ["denoise_history", "stabilizer_memory", "auto_exposure"]);
}

/// Опись и конец разгона пишутся в манифест, а не в файл потока: отказ накопителя, отравивший писатель, их не
/// отменяет, и закрытие сцены их сохраняет.
#[test]
fn memory_and_warm_up_still_reach_the_manifest_after_the_writer_was_poisoned() {
    let dir = common::TestDir::new("start-facts-poisoned");
    let scene = dir.path().join("scene");
    let torn = |_: &str| scene_support::sinks::SinkPlan::failing(2, scene_support::sinks::IO_OS_ERROR).torn();
    let mut writer = sink_writer(&scene, (u64::MAX, u64::MAX), torn);
    write_plain(&mut writer, MAIN, 0..2);
    let error = writer
        .write_frame(MAIN, plain_header(2), &pixels(MAIN, 2))
        .expect_err("приёмник отказал");
    assert!(
        matches!(error, raw_series::scene::SceneWriteError::Io { .. }),
        "{error:?}"
    );
    assert!(matches!(
        writer.write_frame(MAIN, plain_header(3), &pixels(MAIN, 3)),
        Err(raw_series::scene::SceneWriteError::Poisoned)
    ));
    writer
        .record_memory_reset(MemoryReset {
            owner: owner("denoise_history"),
            frame: main_frame(0),
        })
        .expect("опись пишется и в отравленный писатель");
    writer.mark_warm_up_end(main_frame(1)).expect("конец разгона тоже");
    let summary = finish_with(
        writer,
        &scene,
        SceneEnding::WriteFailed {
            message: "отказ".to_owned(),
        },
    );
    assert!(matches!(summary.ending, SceneEnding::WriteFailed { .. }));

    let reader = open_reader(&scene);
    assert_eq!(reader.memory().resets().len(), 1);
    assert_eq!(reader.warm_up().end_frame(), Some(main_frame(1)));
}

#[test]
fn the_synthetic_scene_records_resets_the_kept_input_the_warm_up_end_and_the_white() {
    let scene = everything_scene("start-facts-synthetic");
    let reader = open_reader(&scene.path);
    let SceneMemory::Recorded { reset, kept } = reader.memory().clone() else {
        panic!("опись должна быть записана");
    };
    assert_eq!(reset, scene.truth.memory_resets);
    assert_eq!(reset.len(), 3);
    assert_eq!(
        kept,
        vec![MemoryKept {
            owner: owner("white"),
            reason: KeptReason::Input
        }]
    );
    assert_eq!(reader.warm_up().end_frame(), scene.truth.warm_up_end);
    assert!(reader.has_useful_part());
    let white = reader.config(&ConfigPart::White).unwrap().expect("белое записано");
    assert!(String::from_utf8(white).unwrap().contains("kelvin"));
}

#[test]
fn capacity_counts_frame_bytes_against_the_limit_and_a_refused_frame_changes_nothing() {
    let dir = common::TestDir::new("start-facts-capacity");
    let scene = dir.path().join("scene");
    let limit = 3 * frame_len();
    let mut writer = SceneWriterForCapacity::open(&scene, limit);
    assert_eq!(writer.capacity().limit_bytes, limit);
    assert_eq!(writer.capacity().used_bytes, 0);
    assert_eq!(writer.capacity().remaining_bytes(), limit);
    write_plain(&mut writer.0, MAIN, 0..2);
    assert_eq!(writer.capacity().used_bytes, 2 * frame_len());
    assert_eq!(writer.capacity().remaining_bytes(), frame_len());
    write_plain(&mut writer.0, MAIN, 2..3);
    assert_eq!(writer.capacity().remaining_bytes(), 0);
    let before = writer.capacity();
    let outcome = writer.0.write_frame(MAIN, plain_header(3), &pixels(MAIN, 3)).unwrap();
    assert_eq!(outcome, SceneFrameOutcome::SceneFull);
    assert_eq!(writer.capacity(), before, "отказ по объёму место не занимает");
    // Описание камеры и ответ камеры в предел кадров не входят.
    writer.0.store_camera_description("2", &[7u8; 4096]).unwrap();
    assert_eq!(writer.capacity(), before);
}

/// Писатель с пределом объёма сцены.
struct SceneWriterForCapacity(raw_series::scene::SceneWriter);

impl SceneWriterForCapacity {
    fn open(scene: &std::path::Path, scene_bytes: u64) -> Self {
        let mut writer =
            raw_series::scene::SceneWriter::create(scene, start_with_limits(scene_bytes, u64::MAX)).unwrap();
        writer.open_stream(MAIN, camera_source("2")).unwrap();
        Self(writer)
    }

    fn capacity(&self) -> raw_series::scene::SceneCapacity {
        self.0.capacity()
    }
}

#[test]
fn app_going_to_the_background_is_its_own_ending() {
    let dir = common::TestDir::new("start-facts-background");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..2);
    let summary = finish_with(writer, &scene, SceneEnding::AppBackgrounded);
    assert_eq!(summary.ending, SceneEnding::AppBackgrounded);
    let reader = open_reader(&scene);
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::AppBackgrounded
        }
    );
    assert!(verify(&scene).is_usable(), "уход в фон причиной негодности не является");
}

#[test]
fn abandoned_scene_says_the_memory_and_the_warm_up_end_are_unknown_not_reached_or_missing() {
    let dir = common::TestDir::new("start-facts-abandoned");
    let scene = dir.path().join("scene");
    {
        let mut writer = open_main(&scene);
        writer
            .record_memory_reset(MemoryReset {
                owner: owner("denoise_history"),
                frame: main_frame(0),
            })
            .unwrap();
        write_plain(&mut writer, MAIN, 0..3);
        writer.mark_warm_up_end(main_frame(1)).unwrap();
        // Брошен без `finish`: опись и конец разгона в манифест не попали.
    }
    let reader = open_reader(&scene);
    assert_eq!(reader.memory(), &SceneMemory::NotRecorded);
    assert_eq!(
        reader.warm_up(),
        &SceneWarmUp::EndUnknown {
            duration_nanos: 3_000_000_000
        }
    );
    assert!(
        reader.has_useful_part(),
        "неизвестный конец разгона сцену не отбрасывает"
    );
}

#[test]
fn plan_with_warm_up_end_act_marks_the_last_written_main_frame() {
    let mut plan = SyntheticScenePlan::plain(scene_id("start-facts-plan"), 0);
    plan.acts = vec![SyntheticAct::Frames(5), SyntheticAct::EndWarmUp];
    let scene = scene_from_plan("start-facts-plan", &plan);
    let last = scene
        .truth
        .frames_of(MAIN)
        .last()
        .expect("кадры есть")
        .header
        .frame
        .sequence;
    assert_eq!(
        open_reader(&scene.path)
            .warm_up()
            .end_frame()
            .map(|frame| frame.sequence),
        Some(last)
    );
    assert_eq!(scene.truth.warm_up_end.map(|frame| frame.sequence), Some(last));
}
