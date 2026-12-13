#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Записи слоя `exposure` как данные: точные строки (текст, а не `serde_json::Value`), необязательные поля, «не число
//! → null», чтение обратно. Журнал и файл здесь не нужны: проверяется то, что уходит в строку.

mod common;

use common::three_a as sample;
use frame_journal::record::{
    AeArea, AeMeteringVerdict, AeProposalReviewRecord, AeRequestExposure, AeRequestSource, AeStampEcho, AeStats,
    ExposureRecord, ProposalVerdict, StatsVerdict, ThreeAParseError, ThreeARecord,
};
use serde_json::{Value, json};

fn line_of(record: ExposureRecord) -> String {
    serde_json::to_string(&record).unwrap()
}

/// Читает записанную строку так, как её читает инструмент: к телу добавляется метка `t`.
fn read_back(line: &str) -> ThreeARecord {
    let stamped = format!("{{\"t\":42,{}", line.strip_prefix('{').unwrap());
    let (stamp, record) = ThreeARecord::parse_line(&stamped).unwrap();
    assert_eq!(stamp, 42);
    record
}

#[test]
fn ae_frame_line_is_exact() {
    assert_eq!(
        line_of(ExposureRecord::AeFrame(sample::ae_frame(10))),
        concat!(
            r#"{"k":"ae_frame","seq":10,"sensor_ns":10000,"#,
            r#""stats":{"period":3,"verdict":"computed","reason":"periodic"},"#,
            r#""authority":"automatic","tracking":"running","#,
            r#""area":{"kind":"point","request":7,"rect":[0.25,0.5,0.125,0.125]},"#,
            r#""lock":"unlocked","bias_ev":-0.5,"target_log2_s_iso":-9.5,"convergence":"searching","#,
            r#""quality":"measured","display_gain_ev":0.25,"directive_generation":12,"#,
            r#""proposal":{"measured_sensor_ns":5000,"target_log2_s_iso":-9.5,"convergence":"searching","#,
            r#""quality":"measured","area":{"kind":"whole_frame"}}}"#,
        )
    );
}

#[test]
fn ae_frame_without_optional_parts_writes_none_of_them() {
    assert_eq!(
        line_of(ExposureRecord::AeFrame(sample::ae_frame_bare(11))),
        concat!(
            r#"{"k":"ae_frame","seq":11,"sensor_ns":11000,"#,
            r#""stats":{"period":15,"verdict":"skipped_by_period"},"#,
            r#""authority":"manual","tracking":"paused","area":{"kind":"whole_frame"},"#,
            r#""lock":"locked","bias_ev":0.0}"#,
        )
    );
}

#[test]
fn every_stats_verdict_has_its_own_wire_form() {
    let wire = |verdict: StatsVerdict| serde_json::to_value(AeStats { period: 2, verdict }).unwrap();
    assert_eq!(
        wire(StatsVerdict::NotNeeded),
        json!({"period": 2, "verdict": "not_needed"})
    );
    assert_eq!(
        wire(StatsVerdict::Computed {
            reason: frame_journal::record::StatsReason::ColdStartCover
        }),
        json!({"period": 2, "verdict": "computed", "reason": "cold_start_cover"})
    );
}

#[test]
fn ae_metering_line_is_exact_and_skipped_frames_carry_no_measurement() {
    assert_eq!(
        line_of(ExposureRecord::AeMetering(sample::ae_metering(12))),
        concat!(
            r#"{"k":"ae_metering","seq":12,"sensor_ns":12000,"area":{"kind":"whole_frame"},"verdict":"accepted","#,
            r#""measurement":{"required_log2_s_iso":-9.5,"quality":"measured","scene_log2_luminance":-3.25,"#,
            r#""clipped_fraction":0.125,"dark_fraction":0.0,"used_weight":1.0,"protection_ev":-0.5,"#,
            r#""mean_luminance":0.1875,"mean_green_level":0.25}}"#,
        )
    );
    let mut skipped = sample::ae_metering(13);
    skipped.verdict = AeMeteringVerdict::SkippedNoExposureStamp;
    skipped.measurement = None;
    assert_eq!(
        line_of(ExposureRecord::AeMetering(skipped)),
        r#"{"k":"ae_metering","seq":13,"sensor_ns":13000,"area":{"kind":"whole_frame"},"verdict":"skipped_no_exposure_stamp"}"#
    );
}

/// Каждый исход счётчиков рендера имеет своё имя на проводе: по ним сверяется журнал со старой диагностикой (E21).
#[test]
fn metering_verdict_names_match_the_render_counters() {
    let names: Vec<String> = [
        AeMeteringVerdict::Accepted,
        AeMeteringVerdict::Failed,
        AeMeteringVerdict::RejectedForeignArea,
        AeMeteringVerdict::RejectedStale,
        AeMeteringVerdict::IgnoredManual,
        AeMeteringVerdict::IgnoredHolding,
        AeMeteringVerdict::SkippedNoPairedExposure,
        AeMeteringVerdict::SkippedNoExposureStamp,
        AeMeteringVerdict::SkippedMeterBusy,
        AeMeteringVerdict::SkippedAreaUnavailable,
        AeMeteringVerdict::StatisticsStale,
    ]
    .into_iter()
    .map(|verdict| serde_json::to_value(verdict).unwrap().as_str().unwrap().to_owned())
    .collect();
    assert_eq!(
        names,
        [
            "accepted",
            "failed",
            "rejected_foreign_area",
            "rejected_stale",
            "ignored_manual",
            "ignored_holding",
            "skipped_no_paired_exposure",
            "skipped_no_exposure_stamp",
            "skipped_meter_busy",
            "skipped_area_unavailable",
            "statistics_stale",
        ]
    );
}

#[test]
fn ae_proposal_review_line_is_exact_and_every_gate_outcome_is_distinct() {
    assert_eq!(
        line_of(ExposureRecord::AeProposalReview(sample::ae_proposal_review())),
        r#"{"k":"ae_proposal_review","measured_sensor_ns":995000,"verdict":"accepted_replanned","target_log2_s_iso":-9.5,"shift_ev":0.75}"#
    );
    let waiting = AeProposalReviewRecord {
        measured_sensor_ns: 1,
        verdict: ProposalVerdict::WaitingForStreamStart,
        target_log2_s_iso: None,
        shift_ev: None,
    };
    assert_eq!(
        line_of(ExposureRecord::AeProposalReview(waiting)),
        r#"{"k":"ae_proposal_review","measured_sensor_ns":1,"verdict":"waiting_for_stream_start"}"#
    );
    let names: Vec<String> = [
        ProposalVerdict::AcceptedReplanned,
        ProposalVerdict::AcceptedBelowThreshold,
        ProposalVerdict::WaitingForStreamStart,
        ProposalVerdict::RejectedStale,
        ProposalVerdict::RejectedForeignCamera,
        ProposalVerdict::IgnoredPaused,
    ]
    .into_iter()
    .map(|verdict| serde_json::to_value(verdict).unwrap().as_str().unwrap().to_owned())
    .collect();
    assert_eq!(
        names,
        [
            "accepted_replanned",
            "accepted_below_threshold",
            "waiting_for_stream_start",
            "rejected_stale",
            "rejected_foreign_camera",
            "ignored_paused",
        ]
    );
}

#[test]
fn ae_request_line_is_exact() {
    assert_eq!(
        line_of(ExposureRecord::AeRequest(sample::ae_request(21))),
        concat!(
            r#"{"k":"ae_request","ticket":21,"cause":"submitted","line":"primary","#,
            r#""last_result":{"frame_number":41,"sensor_ns":990000},"#,
            r#""plan":"sensor","exposure_ns":8333333,"iso":200,"#,
            r#""source":{"kind":"auto","measured_sensor_ns":985000,"target_log2_s_iso":-9.25},"#,
            r#""frame_duration_ns":16666666,"stamp":{"kind":"from_target","compensation_ev":-0.5},"#,
            r#""split":{"anchor":"free","reach":{"kind":"between","darkest_log2_s_iso":-20.0,"brightest_log2_s_iso":-2.5},"#,
            r#""low_light":"fast_frame_rate","motion_cap":"inactive","#,
            r#""adjustments":[{"parameter":"exposure_target","requested":0.0,"applied":-0.25,"cause":"target_not_reached"}]},"#,
            r#""flicker":"50hz","intent":"video_record","stream_generation":3}"#,
        )
    );
}

/// Ручной запрос без якоря, без поправок и без необязательных чисел: пишется только то, что известно.
#[test]
fn ae_request_manual_without_optionals_is_compact() {
    let mut record = sample::ae_request(22);
    record.cause = frame_journal::record::AeRequestCause::JournalFileStart;
    record.last_result = None;
    record.frame_duration_ns = None;
    record.stamp = frame_journal::record::AeStampRecord::Explicit;
    record.exposure = AeRequestExposure::Sensor {
        exposure_ns: 8_333_333,
        iso: 200,
        source: AeRequestSource::Manual,
    };
    record.split.low_light = None;
    record.split.motion_cap = None;
    record.split.adjustments = Default::default();
    record.split.reach = frame_journal::record::AeReach::Unbounded;
    record.split.anchor = Some(frame_journal::record::SplitAnchorKind::Both);
    record.stream_generation = None;
    assert_eq!(
        line_of(ExposureRecord::AeRequest(record)),
        concat!(
            r#"{"k":"ae_request","ticket":22,"cause":"journal_file_start","line":"primary","#,
            r#""plan":"sensor","exposure_ns":8333333,"iso":200,"source":{"kind":"manual"},"#,
            r#""stamp":{"kind":"explicit"},"split":{"anchor":"both","reach":{"kind":"unbounded"}},"#,
            r#""flicker":"50hz","intent":"video_record"}"#,
        )
    );
}

#[test]
fn ae_point_released_line_is_exact() {
    assert_eq!(
        line_of(ExposureRecord::AePointReleased(sample::ae_point_released())),
        r#"{"k":"ae_point_released","request":7,"cause":"scene_changed","outcome":"released"}"#
    );
    // Возврат из фона при кадре целиком: точки не было, номера тапа нет.
    let mut no_point = sample::ae_point_released();
    no_point.request = None;
    no_point.cause = frame_journal::record::PointReleaseReason::ReturnedToApp;
    no_point.outcome = frame_journal::record::PointReleaseResult::NoPoint;
    assert_eq!(
        line_of(ExposureRecord::AePointReleased(no_point)),
        r#"{"k":"ae_point_released","cause":"returned_to_app","outcome":"no_point"}"#
    );
}

#[test]
fn exposure_frame_line_is_exact_and_a_lost_stamp_has_no_compensation() {
    assert_eq!(
        line_of(ExposureRecord::ExposureFrame(sample::exposure_frame(30))),
        concat!(
            r#"{"k":"exposure_frame","seq":30,"sensor_ns":30000,"origin":"repeating","ticket":5,"#,
            r#""stamp":{"state":"echoed_from_target","compensation_ev":0.25},"#,
            r#""ae_state":"converged","scene_flicker":"60hz"}"#,
        )
    );
    let mut lost = sample::exposure_frame(31);
    lost.origin = frame_journal::record::ResultOrigin::Unknown;
    lost.ticket = None;
    lost.stamp = AeStampEcho::Lost;
    lost.ae_state = None;
    lost.scene_flicker = None;
    assert_eq!(
        line_of(ExposureRecord::ExposureFrame(lost)),
        r#"{"k":"exposure_frame","seq":31,"sensor_ns":31000,"origin":"unknown","stamp":{"state":"lost"}}"#
    );
}

/// Каждая запись читается обратно ровно в то, что было записано (инструмент и повтор на ПК читают теми же типами).
#[test]
fn every_exposure_record_reads_back_unchanged() {
    let records = [
        ExposureRecord::AeFrame(sample::ae_frame(1)),
        ExposureRecord::AeFrame(sample::ae_frame_bare(2)),
        ExposureRecord::AeMetering(sample::ae_metering(3)),
        ExposureRecord::AeProposalReview(sample::ae_proposal_review()),
        ExposureRecord::AeRequest(sample::ae_request(4)),
        ExposureRecord::AeRequest(sample::ae_request_full_adjustments()),
        ExposureRecord::AePointReleased(sample::ae_point_released()),
        ExposureRecord::ExposureFrame(sample::exposure_frame(5)),
    ];
    for record in records {
        assert_eq!(read_back(&line_of(record)), ThreeARecord::Exposure(record));
    }
}

/// Число, которое не конечно, не ломает запись: пишется `null`, а чтение даёт «не число» (правило сессии 03).
#[test]
fn a_non_finite_number_is_written_as_null_and_read_back_as_not_a_number() {
    let mut record = sample::ae_metering(14);
    let mut measurement = record.measurement.unwrap();
    measurement.scene_log2_luminance = f32::NEG_INFINITY;
    measurement.required_log2_s_iso = f64::NAN;
    record.measurement = Some(measurement);
    let line = line_of(ExposureRecord::AeMetering(record));
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["measurement"]["scene_log2_luminance"], Value::Null);
    assert_eq!(value["measurement"]["required_log2_s_iso"], Value::Null);

    let ThreeARecord::Exposure(ExposureRecord::AeMetering(read)) = read_back(&line) else {
        panic!("не ae_metering");
    };
    let read = read.measurement.unwrap();
    assert!(read.scene_log2_luminance.is_nan());
    assert!(read.required_log2_s_iso.is_nan());
    assert_eq!(read.clipped_fraction, 0.125, "остальные числа не пострадали");
}

#[test]
fn a_foreign_kind_is_not_a_three_a_record() {
    let error = ThreeARecord::parse_line(r#"{"t":1,"k":"camera_frame","seq":1}"#).unwrap_err();
    assert!(matches!(error, ThreeAParseError::NotThreeA(kind) if kind == "camera_frame"));
    assert!(matches!(
        ThreeARecord::parse_line("not json").unwrap_err(),
        ThreeAParseError::Malformed(_)
    ));
}

#[test]
fn point_area_without_a_rect_writes_only_the_request() {
    let area = AeArea::Point { request: 3, rect: None };
    assert_eq!(serde_json::to_string(&area).unwrap(), r#"{"kind":"point","request":3}"#);
}

/// Запрос вендорского AE: выдержки и ISO в нём нет, пишется компенсация в шагах HAL и замок; делёжа нет.
#[test]
fn a_vendor_auto_request_carries_no_exposure_values_and_no_split_anchor() {
    let mut record = sample::ae_request(23);
    record.exposure = AeRequestExposure::VendorAuto {
        compensation_steps: -2,
        lock: frame_journal::record::LockState::Locked,
    };
    record.stamp = frame_journal::record::AeStampRecord::Explicit;
    record.split.anchor = None;
    record.split.reach = frame_journal::record::AeReach::Unbounded;
    record.split.low_light = None;
    record.split.motion_cap = None;
    record.split.adjustments = Default::default();
    let line = line_of(ExposureRecord::AeRequest(record));
    assert_eq!(
        line,
        concat!(
            r#"{"k":"ae_request","ticket":23,"cause":"submitted","line":"primary","last_result":{"frame_number":41,"sensor_ns":990000},"#,
            r#""plan":"vendor_auto","compensation_steps":-2,"lock":"locked","frame_duration_ns":16666666,"#,
            r#""stamp":{"kind":"explicit"},"split":{"reach":{"kind":"unbounded"}},"#,
            r#""flicker":"50hz","intent":"video_record","stream_generation":3}"#,
        )
    );
    assert_eq!(
        read_back(&line),
        ThreeARecord::Exposure(ExposureRecord::AeRequest(record))
    );
}

/// Числа внутри вложенных перечислений читаются точно (не «почти»): `0.1` и треть не должны сдвинуться, а `null` в
/// них читается как «не число». Это числа, которые serde читает через буфер: `stamp`, `reach`, `rect`.
#[test]
fn numbers_nested_in_tagged_enums_read_back_exactly_and_null_reads_as_not_a_number() {
    let tenth = 0.1_f32;
    let third = 1.0_f64 / 3.0;
    let mut record = sample::ae_request(24);
    record.stamp = frame_journal::record::AeStampRecord::FromTarget { compensation_ev: tenth };
    record.split.reach = frame_journal::record::AeReach::Between {
        darkest_log2_s_iso: -third,
        brightest_log2_s_iso: third,
    };
    let mut frame = sample::ae_frame(25);
    frame.area = AeArea::Point {
        request: 2,
        rect: Some([tenth, 0.2, 0.3, 0.7]),
    };
    for exact in [ExposureRecord::AeRequest(record), ExposureRecord::AeFrame(frame)] {
        assert_eq!(read_back(&line_of(exact)), ThreeARecord::Exposure(exact));
    }

    let mut broken = record;
    broken.stamp = frame_journal::record::AeStampRecord::FromTarget {
        compensation_ev: f32::NAN,
    };
    broken.split.reach = frame_journal::record::AeReach::Between {
        darkest_log2_s_iso: f64::NEG_INFINITY,
        brightest_log2_s_iso: third,
    };
    let line = line_of(ExposureRecord::AeRequest(broken));
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["stamp"]["compensation_ev"], Value::Null);
    assert_eq!(value["split"]["reach"]["darkest_log2_s_iso"], Value::Null);
    let ThreeARecord::Exposure(ExposureRecord::AeRequest(read)) = read_back(&line) else {
        panic!("не ae_request");
    };
    let frame_journal::record::AeStampRecord::FromTarget { compensation_ev } = read.stamp else {
        panic!("не from_target");
    };
    assert!(compensation_ev.is_nan());
    let frame_journal::record::AeReach::Between {
        darkest_log2_s_iso,
        brightest_log2_s_iso,
    } = read.split.reach
    else {
        panic!("не between");
    };
    assert!(darkest_log2_s_iso.is_nan());
    assert_eq!(brightest_log2_s_iso, third, "соседнее число не пострадало");
}
