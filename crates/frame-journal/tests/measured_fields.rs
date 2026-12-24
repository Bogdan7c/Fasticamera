#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Таблица полей-замеров сверяется с настоящим файлом журнала: опечатка в пути или виде роняет тест, а замаскированные
//! строки двух записей с разными замерами обязаны совпасть.

mod common;

use common::{TempDir, begin, end, fast_config, read_lines, scene_start_for, service_in};
use frame_journal::measured::{MEASURED_FIELDS, MEASURED_PLACEHOLDER, mask_measured};
use frame_journal::record::{
    BaseRecord, EncoderDrainTimings, EncoderOutputRecord, EncoderPresentOutcome, EncoderPresentRecord,
    EncoderSubmitKind, EncoderWriteMode, EventRecord, HintReportOutcome, HintTargetUpdate, MuxerBackend, MuxerTrack,
    MuxerWriteRecord, PerformanceHintRecord, SceneJournalId, ScreenPresentedRecord, SpeedEncoderRecord,
    VideoStepCpuRecord, VideoStepGpuRecord, VideoStepOutcome, VideoStepRecord,
};
use frame_journal::{BeginOutcome, JournalDesired, JournalLayer, JournalService, LayerSet};
use serde_json::Value;

/// По записи каждого вида из таблицы; все необязательные поля заполнены. `cost` — значение каждого замера.
fn emit_all(service: &JournalService, cost: u64) {
    let sink = service.sink();
    let moment = i64::try_from(cost).unwrap();
    sink.emit_base(|| {
        BaseRecord::VideoStep(VideoStepRecord {
            seq: 7,
            sensor_ns: 1_000,
            slot: 1,
            route: frame_journal::record::StaticLabel::new("direct"),
            wait_ns: cost,
            cpu_ns: cost,
            outcome: VideoStepOutcome::Submitted,
        })
    });
    sink.emit_base(|| {
        BaseRecord::VideoStepGpu(VideoStepGpuRecord {
            seq: 7,
            sensor_ns: 1_000,
            slot: 1,
            gpu_total_ns: cost,
            denoise_align_ns: Some(cost),
            isp_warp_ns: Some(cost),
            encoder_compose_ns: Some(cost),
        })
    });
    sink.emit_base(|| {
        BaseRecord::ScreenPresented(ScreenPresentedRecord {
            swapchain_gen: 1,
            present_id: 2,
            actual_ns: moment,
            desired_ns: Some(5_000),
        })
    });
    sink.emit_base(|| {
        BaseRecord::Event(EventRecord::scene_started(
            SceneJournalId::new(&format!("scene-{cost}")).unwrap(),
            0,
            10,
        ))
    });
    sink.emit_speed_encoder(|| {
        SpeedEncoderRecord::VideoStepCpu(VideoStepCpuRecord {
            seq: 7,
            sensor_ns: 1_000,
            slot: 1,
            collect_ns: cost,
            prepare_ns: cost,
            record_ns: cost,
            encoder_ns: cost,
            submit_ns: cost,
            finish_ns: cost,
            queued_frames: 1,
            encoder_images_in_flight: 2,
            encoder_images_held: 3,
        })
    });
    sink.emit_speed_encoder(|| {
        SpeedEncoderRecord::EncoderPresent(EncoderPresentRecord {
            seq: Some(7),
            sensor_ns: 1_000,
            pts_ns: 2_000,
            kind: EncoderSubmitKind::Live,
            present_id: Some(3),
            outcome: EncoderPresentOutcome::Presented,
            present_call_ns: cost,
            in_flight_after: 1,
        })
    });
    sink.emit_speed_encoder(|| {
        SpeedEncoderRecord::EncoderOutput(EncoderOutputRecord {
            backend: MuxerBackend::RustMov,
            write_mode: EncoderWriteMode::Decoupled,
            raw_pts_us: 2,
            dequeued_ns: moment,
            dequeue_wait_ns: Some(cost),
            drain: Some(EncoderDrainTimings {
                busy_ns: cost,
                release_ns: cost,
            }),
            handoff_wait_ns: Some(cost),
            queue_depth: Some(2),
        })
    });
    sink.emit_speed_encoder(|| {
        SpeedEncoderRecord::MuxerWrite(MuxerWriteRecord {
            backend: MuxerBackend::RustMov,
            track: MuxerTrack::Video,
            raw_pts_us: 2,
            lock_wait_ns: Some(cost),
            write_start_ns: moment,
            write_ns: cost,
            buffered_before_start: false,
        })
    });
    sink.emit_speed_encoder(|| {
        SpeedEncoderRecord::PerformanceHint(PerformanceHintRecord {
            seq: 7,
            sensor_ns: 1_000,
            target_ns: 16_000,
            actual_ns: cost,
            cpu_ns: cost,
            gpu_ns: cost,
            report: HintReportOutcome::Sent,
            target_update: HintTargetUpdate::Unchanged,
        })
    });
}

/// Строки двух журналов (видео и сцены) с замерами `cost`.
fn journal_lines(cost: u64) -> Vec<Value> {
    let temp = TempDir::new("measured");
    let service = service_in(&temp.path().join("journals"), fast_config());
    service.set_desired(JournalDesired::enabled(
        LayerSet::empty().with(JournalLayer::SpeedEncoder),
    ));

    let video = begin(&service, &format!("VID_{cost}.mov"));
    emit_all(&service, cost);
    end(&service);
    let mut lines = read_lines(&video);

    let scene_id = format!("scene-{cost}");
    let scene = match service.begin_scene_recording(scene_start_for(temp.path(), &scene_id)) {
        BeginOutcome::Started { path } => path,
        other => panic!("begin_scene_recording: {other:?}"),
    };
    end(&service);
    lines.extend(read_lines(&scene));
    lines
}

#[test]
fn every_table_path_exists_in_a_real_journal_line() {
    let lines = journal_lines(5);
    for entry in MEASURED_FIELDS {
        let pointer = format!("/{}", entry.path.replace('.', "/"));
        let found = lines.iter().any(|line| {
            line["k"] == entry.kind
                && entry.event.is_none_or(|event| line["event"] == event)
                && line.pointer(&pointer).is_some()
        });
        assert!(found, "в журнале нет поля {entry:?}");
        assert!(!entry.reason.is_empty(), "у поля нет причины: {entry:?}");
    }
}

#[test]
fn masking_hides_only_the_measurements() {
    let mask = |mut line: Value| {
        mask_measured(&mut line);
        // Метки и номера в этом тесте берутся из настоящих часов службы, поэтому здесь они не сравниваются.
        if let Some(object) = line.as_object_mut() {
            for clock_field in ["t", "n", "started_ns", "ended_ns"] {
                object.remove(clock_field);
            }
        }
        line
    };
    let first: Vec<Value> = journal_lines(5).into_iter().map(mask).collect();
    let second: Vec<Value> = journal_lines(900).into_iter().map(mask).collect();
    assert_eq!(first, second, "разные замеры не должны различать прогоны");

    let step = first.iter().find(|line| line["k"] == "video_step").unwrap();
    assert_eq!(step["cpu_ns"], MEASURED_PLACEHOLDER);
    assert_eq!(step["slot"], 1, "решение не маскируется");
    let hint = first.iter().find(|line| line["k"] == "performance_hint").unwrap();
    assert_eq!(hint["target_ns"], 16_000, "цель подсказки — решение");
}

#[test]
fn masking_does_not_invent_an_absent_field() {
    let mut line = serde_json::json!({"k": "video_step_gpu", "gpu_total_ns": 4});
    mask_measured(&mut line);
    assert_eq!(
        line,
        serde_json::json!({"k": "video_step_gpu", "gpu_total_ns": MEASURED_PLACEHOLDER})
    );
}
