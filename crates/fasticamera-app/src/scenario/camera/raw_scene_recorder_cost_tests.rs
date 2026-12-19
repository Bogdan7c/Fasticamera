//! Тесты перевода итога закрытия в цену рекордера: миллисекунды, «не читали» отдельно от нулей, потерянный рекордер.

use camera_screen::RawSceneEndReason;
use raw_series::scene::{SceneCapacity, SceneCounters, SceneEnding};
use raw_series_recorder::{GateStatus, RecorderCounters, RecorderRunReport, ScenePhase, SceneSnapshot};

use super::*;
use crate::scene_recording::SummaryOutcome;

fn summary(count: usize, p50: u64, p95: u64, max: u64, total: u64) -> PhaseSummary {
    PhaseSummary {
        count,
        p50: Duration::from_millis(p50),
        p95: Duration::from_millis(p95),
        max: Duration::from_millis(max),
        total: Duration::from_millis(total),
    }
}

fn snapshot() -> SceneSnapshot {
    SceneSnapshot {
        phase: ScenePhase::Ended,
        gate: GateStatus::Closed,
        main: Default::default(),
        secondary: None,
        capacity: SceneCapacity {
            limit_bytes: 1,
            used_bytes: 0,
        },
        useful_remaining: None,
        warm_up_end: None,
        ending: Some(SceneEnding::Stopped),
        counters: RecorderCounters {
            frames_without_full_result: 2,
            sensor_samples_rejected: 5,
            ..RecorderCounters::default()
        },
    }
}

fn closing(recorder: RecorderClosing) -> SceneClosingReport {
    SceneClosingReport {
        scene_id: "scene".to_owned(),
        end_reason: RawSceneEndReason::Stopped,
        ending: Some(SceneEnding::Stopped),
        recorder,
        summary: SummaryOutcome::Written(SceneCounters::default()),
        stop_duration: Duration::from_micros(12_345),
        finish_duration: Duration::from_millis(480),
    }
}

fn stopped(run: RecorderRunReport) -> SceneClosingReport {
    closing(RecorderClosing::Stopped {
        snapshot: Box::new(snapshot()),
        run: Box::new(run),
    })
}

#[test]
fn phases_become_milliseconds_with_the_storage_split_from_the_rest_and_unmeasured_phases_stay_empty() {
    let run = RecorderRunReport {
        costs: RecorderCosts {
            main: StageCosts {
                stage_frame: Some(summary(100, 8, 11, 30, 900)),
                write_blob: Some(summary(100, 1, 2, 4, 120)),
                wait_for_cell: None,
                switch_stream: Some(summary(2, 40, 55, 55, 95)),
            },
            secondary: None,
            writer: WriterCosts {
                frame_call: Some(summary(100, 15, 18, 40, 1_600)),
                frame_bytes_to_storage: Some(summary(100, 13, 15, 35, 1_350)),
                frame_other_work: Some(summary(100, 2, 3, 9, 250)),
                sensor_round: Some(summary(900, 0, 1, 6, 300)),
                audio_item: None,
                control_command: None,
            },
        },
        sensors: Vec::new(),
    };

    let cost = RecorderCostReport::of(&stopped(run)).expect("рекордер остановлен штатно");

    let writer = cost.stages.writer;
    let storage = writer.frame_bytes_to_storage.expect("накопитель");
    let rest = writer.frame_other_work.expect("остаток");
    assert_eq!(storage.p50_ms, 13.0);
    assert_eq!(storage.total_ms, 1_350.0);
    assert_eq!(rest.p95_ms, 3.0);
    assert_eq!(writer.frame_call.expect("вызов").count, 100);
    assert_eq!(writer.audio_item, None, "фаза без замеров — не нуль");
    assert_eq!(cost.stages.main.write_blob.expect("капля").max_ms, 4.0);
    assert_eq!(cost.stages.main.wait_for_cell, None);
    let switching = cost.stages.main.switch_stream.expect("две смены потока");
    assert_eq!((switching.count, switching.max_ms), (2, 55.0));
    assert_eq!(cost.stages.secondary, None, "второго потока не было");
    assert_eq!(cost.stop_ms, 12.35, "округление до сотых мс");
    assert_eq!(cost.finish_ms, 480.0);
    assert_eq!(cost.counters.frames_without_full_result, 2);
    assert_eq!(cost.counters.sensor_samples_rejected, 5);
}

#[test]
fn a_sensor_that_was_never_read_is_not_read_and_a_read_one_keeps_its_counts_and_subscription_rejects() {
    let run = RecorderRunReport {
        costs: RecorderCosts::default(),
        sensors: vec![
            SensorOutcome {
                name: "gyro".to_owned(),
                kind: SensorKind::Gyroscope,
                reading: SensorReading::NotRead,
            },
            SensorOutcome {
                name: "light".to_owned(),
                kind: SensorKind::Vendor,
                reading: SensorReading::Read(SensorCount {
                    samples_recorded: 40,
                    samples_lost: 3,
                    loss_events: 1,
                    samples_rejected: 0,
                    subscription_rejects: SubscriptionRejects::NonFinite(7),
                }),
            },
            SensorOutcome {
                name: "gravity".to_owned(),
                kind: SensorKind::Gravity,
                reading: SensorReading::Read(SensorCount {
                    samples_recorded: 10,
                    samples_lost: 0,
                    loss_events: 0,
                    samples_rejected: 0,
                    subscription_rejects: SubscriptionRejects::NoSubscription,
                }),
            },
        ],
    };

    let cost = RecorderCostReport::of(&stopped(run)).expect("рекордер остановлен штатно");
    let json = serde_json::to_value(&cost.sensors).expect("сериализуется");

    assert_eq!(json[0]["state"], "not_read");
    assert!(
        json[0].get("samples_recorded").is_none(),
        "у «не читали» нет чисел, нулей тоже"
    );
    assert_eq!(json[1]["state"], "read");
    assert_eq!(json[1]["samples_recorded"], 40);
    assert_eq!(json[1]["samples_lost"], 3);
    assert_eq!(json[1]["subscription_non_finite"], 7);
    assert_eq!(json[2]["samples_recorded"], 10);
    assert!(
        json[2].get("subscription_non_finite").is_none(),
        "без своей подписки счёта подписки нет, а не ноль"
    );
}

#[test]
fn a_lost_recorder_has_no_cost_instead_of_zeros() {
    assert_eq!(RecorderCostReport::of(&closing(RecorderClosing::WriterLost)), None);
}

#[test]
fn the_second_camera_stage_is_reported_only_when_the_scene_had_one() {
    let run = RecorderRunReport {
        costs: RecorderCosts {
            secondary: Some(StageCosts {
                stage_frame: Some(summary(50, 4, 6, 9, 220)),
                ..StageCosts::default()
            }),
            ..RecorderCosts::default()
        },
        sensors: Vec::new(),
    };

    let cost = RecorderCostReport::of(&stopped(run)).expect("рекордер остановлен штатно");
    let json = serde_json::to_value(cost.stages).expect("сериализуется");

    assert_eq!(json["secondary"]["stage_frame"]["p50_ms"], 4.0);
    assert!(
        json["main"].get("stage_frame").is_none(),
        "неизмеренная фаза не пишется нулём"
    );
}

/// Имена ключей, которые читает белый список `scripts/smoke_checks_raw_scene.py` (STAGE_PHASES, WRITER_PHASES,
/// RECORDER_COUNTER_FIELDS): переименование здесь без правки скрипта молча обнулило бы строку результата.
#[test]
fn the_report_keys_are_exactly_the_ones_the_row_script_whitelists() {
    let full = summary(1, 1, 1, 1, 1);
    let run = RecorderRunReport {
        costs: RecorderCosts {
            main: StageCosts {
                stage_frame: Some(full),
                write_blob: Some(full),
                wait_for_cell: Some(full),
                switch_stream: Some(full),
            },
            secondary: None,
            writer: WriterCosts {
                frame_call: Some(full),
                frame_bytes_to_storage: Some(full),
                frame_other_work: Some(full),
                sensor_round: Some(full),
                audio_item: Some(full),
                control_command: Some(full),
            },
        },
        sensors: Vec::new(),
    };

    let cost = RecorderCostReport::of(&stopped(run)).expect("рекордер остановлен штатно");
    let json = serde_json::to_value(&cost).expect("сериализуется");
    let keys = |value: &serde_json::Value| -> Vec<String> {
        let mut names: Vec<String> = value.as_object().expect("объект").keys().cloned().collect();
        names.sort();
        names
    };

    assert_eq!(
        keys(&json["stages"]["main"]),
        ["stage_frame", "switch_stream", "wait_for_cell", "write_blob"]
    );
    assert_eq!(
        keys(&json["stages"]["writer"]),
        [
            "audio_item",
            "control_command",
            "frame_bytes_to_storage",
            "frame_call",
            "frame_other_work",
            "sensor_round"
        ]
    );
    assert_eq!(
        keys(&json["counters"]),
        [
            "audio_items_rejected",
            "frames_discarded_on_stream_change",
            "frames_dropped_while_paused",
            "frames_without_full_result",
            "memory_rows_rejected",
            "sensor_samples_rejected",
            "staging_cells_reallocated",
            "stream_changes"
        ]
    );
    assert_eq!(
        keys(&json["stages"]["writer"]["frame_call"]),
        ["count", "max_ms", "p50_ms", "p95_ms", "total_ms"]
    );
    assert!(json["stop_ms"].is_number() && json["finish_ms"].is_number());
}
