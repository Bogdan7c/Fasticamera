//! Меры через поток движка: запуск командой окна, ход в снимке, итог, отмена посреди работы.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use std::time::{Duration, Instant};

use denoise_metrics::{Measurement, Zone};

use super::api::{EngineCommand, EngineSnapshot};
use super::core_tests::{config, echo};
use super::measure_api::{MeasurePhase, MeasureRequest, MeasuresState};
use super::{EngineHandle, api::SettingsSlot};
use crate::playback::PlaybackCommand;
use crate::test_series::{TestDir, write_long_series};
use crate::view::PixelExtent;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

fn spawn_or_skip(dir: &TestDir) -> Option<EngineHandle> {
    if crate::gpu::context::create_context(&config(dir.path())).is_err()
        && std::env::var(SKIP_ENV).as_deref() == Ok("1")
    {
        eprintln!("ПРОПУСК GPU-теста: нет GPU");
        return None;
    }
    Some(EngineHandle::spawn(config(dir.path()), Box::new(|| {})).unwrap())
}

fn wait_until(engine: &EngineHandle, mut condition: impl FnMut(&EngineSnapshot) -> bool) -> EngineSnapshot {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let snapshot = engine.snapshot();
        if condition(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "не дождались состояния: {:?}",
            snapshot.measures
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn open_and_show(engine: &EngineHandle, series_dir: &std::path::Path) {
    engine.send(EngineCommand::SetViewport(PixelExtent {
        width: 160,
        height: 120,
    }));
    engine.send(EngineCommand::OpenSeries(series_dir.to_owned()));
    wait_until(engine, |snapshot| snapshot.picture.is_some());
}

#[test]
fn measures_started_from_the_window_report_progress_finish_with_a_table_and_the_shown_frame_comes_back() {
    let dir = TestDir::new("measure-engine-run");
    let Some(engine) = spawn_or_skip(&dir) else { return };
    let series_dir = write_long_series(dir.path(), "20261129-140000_cam2", 12);
    engine.send(EngineCommand::SetSettings {
        slot: SettingsSlot::A,
        settings: echo(0.7),
    });
    open_and_show(&engine, &series_dir);
    let picture_before = engine.snapshot().picture.unwrap().generation;

    engine.send(EngineCommand::StartMeasures(MeasureRequest::default()));
    let done = wait_until(&engine, |snapshot| {
        matches!(snapshot.measures, MeasuresState::Finished(_))
    });
    let MeasuresState::Finished(table) = done.measures else {
        unreachable!()
    };
    assert_eq!((table.measured_frames, table.reference_frames), (6, 6));
    assert!(
        Zone::ALL
            .iter()
            .any(|zone| matches!(table.zone(*zone), Measurement::Value(_))),
        "в таблице нет ни одной измеренной зоны"
    );
    // Работа сдвинула сторону A и срез: показанный кадр посчитан заново и дошёл до окна.
    let refreshed = wait_until(&engine, |snapshot| {
        snapshot
            .picture
            .as_ref()
            .is_some_and(|picture| picture.generation > picture_before)
    });
    assert!(refreshed.error.is_none(), "{:?}", refreshed.error);
}

#[test]
fn a_new_command_cancels_the_work_midway_without_a_table_and_the_engine_keeps_working() {
    let dir = TestDir::new("measure-engine-cancel");
    let Some(engine) = spawn_or_skip(&dir) else { return };
    // Длинная серия: работа идёт заметно дольше, чем окно ожидания отмены.
    let series_dir = write_long_series(dir.path(), "20261129-141000_cam2", 160);
    open_and_show(&engine, &series_dir);

    engine.send(EngineCommand::StartMeasures(MeasureRequest::default()));
    let running = wait_until(
        &engine,
        |snapshot| matches!(snapshot.measures, MeasuresState::Running(progress) if progress.phase == MeasurePhase::Reference && progress.done >= 2),
    );
    assert!(matches!(running.measures, MeasuresState::Running(_)));

    engine.send(EngineCommand::CancelMeasures);
    let cancelled = wait_until(&engine, |snapshot| {
        !matches!(snapshot.measures, MeasuresState::Running(_))
    });
    match cancelled.measures {
        MeasuresState::Interrupted(progress) => {
            assert!(
                progress.done < progress.total,
                "прерванная работа считается дошедшей до конца: {progress:?}"
            );
        }
        other => panic!("после отмены ожидалось «прервано», а не {other:?}"),
    }

    // Движок не завис: новая команда выполняется, серия играет.
    engine.send(EngineCommand::Playback(PlaybackCommand::Seek(3)));
    let sought = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 3)
    });
    assert_eq!(sought.error, None);
    assert!(
        matches!(sought.measures, MeasuresState::Interrupted(_)),
        "отчёт прерванной работы не должен становиться готовым"
    );
}

#[test]
fn opening_another_series_clears_the_measures_state() {
    let dir = TestDir::new("measure-engine-reopen");
    let Some(engine) = spawn_or_skip(&dir) else { return };
    let series_dir = write_long_series(dir.path(), "20261129-142000_cam2", 8);
    open_and_show(&engine, &series_dir);
    engine.send(EngineCommand::StartMeasures(MeasureRequest::default()));
    wait_until(&engine, |snapshot| {
        matches!(snapshot.measures, MeasuresState::Finished(_))
    });
    engine.send(EngineCommand::OpenSeries(series_dir));
    let reopened = wait_until(&engine, |snapshot| matches!(snapshot.measures, MeasuresState::Idle));
    assert!(reopened.series.is_some());
}

#[test]
fn measures_without_an_open_series_fail_with_a_reason_instead_of_hanging() {
    let dir = TestDir::new("measure-engine-noseries");
    let Some(engine) = spawn_or_skip(&dir) else { return };
    engine.send(EngineCommand::StartMeasures(MeasureRequest::default()));
    let failed = wait_until(&engine, |snapshot| {
        matches!(snapshot.measures, MeasuresState::Failed(_))
    });
    let MeasuresState::Failed(reason) = failed.measures else {
        unreachable!()
    };
    assert!(reason.contains("серия не открыта"), "{reason}");
}

// ---- Переключение показанной стороны при той же паре источников ----

use super::api::{Comparison, SettingsSlot as Slot, SideSource};
use crate::view::{ComparisonLayout, Side};

/// Открывает серию с эхом в наборе A, показывает `Single(Left)` пары `(left, right)` и переключает на `Single(Right)`.
/// Отдаёт снимок после переключения: картинка нового вида дошла (или движок сообщил ошибку).
fn switch_single_side(left: SideSource, right: SideSource, label: &str) -> (EngineSnapshot, EngineSnapshot) {
    let dir = TestDir::new(label);
    let engine = EngineHandle::spawn(config(dir.path()), Box::new(|| {})).unwrap();
    let series_dir = write_long_series(dir.path(), "20261129-150000_cam2", 6);
    engine.send(EngineCommand::SetSettings {
        slot: Slot::A,
        settings: echo(0.7),
    });
    engine.send(EngineCommand::SetViewport(PixelExtent {
        width: 160,
        height: 120,
    }));
    let comparison = |side| Comparison {
        left,
        right,
        layout: ComparisonLayout::Single(side),
    };
    engine.send(EngineCommand::SetComparison(comparison(Side::Left)));
    engine.send(EngineCommand::OpenSeries(series_dir));
    engine.send(EngineCommand::Playback(PlaybackCommand::Seek(3)));
    let before = wait_until(&engine, |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == 3) && snapshot.picture.is_some()
    });
    let generation = before.picture.as_ref().unwrap().generation;
    engine.send(EngineCommand::SetComparison(comparison(Side::Right)));
    let after = wait_until(&engine, |snapshot| {
        snapshot.error.is_some()
            || snapshot
                .picture
                .as_ref()
                .is_some_and(|picture| picture.generation > generation)
    });
    (before, after)
}

#[test]
fn switching_single_left_to_single_right_onto_the_removed_view_recomputes_instead_of_failing() {
    let dir = TestDir::new("switch-removed-gate");
    if spawn_or_skip(&dir).is_none() {
        return;
    }
    let (before, after) = switch_single_side(SideSource::SetA, SideSource::Removed(Slot::A), "switch-removed");
    assert_eq!(after.error, None, "переключение на вид «что убрано» дало ошибку");
    assert!(
        !before.memory.is_empty() && !after.memory.is_empty(),
        "память стадий набора A сброшена переключением: {:?}",
        after.memory
    );
    assert_ne!(
        before.picture.unwrap().rgba8,
        after.picture.unwrap().rgba8,
        "картинка осталась прежней: вид «что убрано» не показан"
    );
}

#[test]
fn switching_to_an_ordinary_side_that_was_not_computed_recomputes_instead_of_failing() {
    let dir = TestDir::new("switch-ordinary-gate");
    if spawn_or_skip(&dir).is_none() {
        return;
    }
    let (_, after) = switch_single_side(SideSource::Product, SideSource::SetB, "switch-ordinary");
    assert_eq!(after.error, None, "переключение на несчитанную сторону дало ошибку");
    assert!(after.picture.is_some());
}
