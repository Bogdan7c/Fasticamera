//! Записи слоя «Обработка и зум»: что уходит в файл журнала из фактов владельцев (границы: слой выключен, камера
//! без имени, слишком длинное имя, нет смены вида плана).

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::viewfinder_crop::ViewfinderCrop;
use frame_journal::record::{ProcessingParamsEffect, ProcessingParamsFailure, StreamChangeCause};
use frame_journal::{JournalLayer, LayerSet};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::exposure::ExposureGain;
use isp_vulkan::viewfinder::{IspStage, IspStageSet, PreviewGridPlan, PreviewResolutionPolicy};

use super::*;
use crate::vulkan_backend::camera::journal::RenderJournal;
use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;

fn frame(sequence: u64) -> AwbFrameIdentity {
    AwbFrameIdentity {
        sequence,
        sensor_timestamp_nanos: 1_000 + i64::try_from(sequence).unwrap_or(0),
        frame_number: None,
    }
}

fn processing_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::ProcessingZoom)
}

/// План полного сенсора `1920×1440` (чтение 1:1).
fn full_sensor_plan() -> PreviewGridPlan {
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(1920, 1440),
    };
    PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees0,
        PreviewResolutionPolicy::FullSensor,
    )
    .expect("план полного сенсора строится")
}

fn plan_facts(kind: PlanKind, origin: PlanOrigin, switches: u64) -> ZoomPlanFacts {
    ZoomPlanFacts {
        kind,
        origin,
        plan: full_sensor_plan(),
        zoom_ratio: 2.0,
        switches,
    }
}

#[test]
fn a_zoom_plan_record_carries_the_plan_the_step_used_and_a_change_is_written_only_when_the_kind_differs() {
    let probe = JournalProbe::recording_with_layers("processing-zoom-plan", processing_layer(), 4);
    let journal = RenderJournal::new(probe.sink());
    // Первый шаг автомата: предыдущего вида нет — смены быть не может.
    journal.note_zoom_plan(frame(1), plan_facts(PlanKind::Wide, PlanOrigin::IngestBook, 0), None);
    // Тот же вид: запись плана есть, смены нет.
    journal.note_zoom_plan(
        frame(2),
        plan_facts(PlanKind::Wide, PlanOrigin::Neighbour, 0),
        Some(PlanKind::Wide),
    );
    // Вид сменился на чёткий: смена с обоими видами и счётчиком после неё.
    journal.note_zoom_plan(
        frame(3),
        plan_facts(PlanKind::Sharp, PlanOrigin::IngestBook, 1),
        Some(PlanKind::Wide),
    );
    let file = probe.finish();

    let plans = file.of_kind("zoom_plan");
    assert_eq!(plans.len(), 3, "план на каждый шаг: {plans:?}");
    assert_eq!(plans[1]["source"], "neighbour");
    assert_eq!(
        (plans[2]["kind"].clone(), plans[2]["switches"].clone()),
        ("sharp".into(), 1.into())
    );
    assert_eq!(plans[2]["sampling"], "native", "полный сенсор читается 1:1");
    assert_eq!(plans[2]["crop"], serde_json::json!([0.0, 0.0, 1920.0, 1440.0]));
    assert_eq!(plans[2]["zoom"], 2.0);
    assert_eq!(plans[2]["read_step_milli"], 1000, "шаг чтения 1:1 — тысяча тысячных");
    let changes = file.of_kind("zoom_plan_changed");
    assert_eq!(changes.len(), 1, "смена одна: {changes:?}");
    assert_eq!(
        (
            changes[0]["seq"].as_u64(),
            changes[0]["from"].clone(),
            changes[0]["to"].clone()
        ),
        (Some(3), "wide".into(), "sharp".into())
    );
}

#[test]
fn a_params_failure_is_a_base_event_that_exists_without_the_layer() {
    // Слой выключен вовсе: событие основы сбоя всё равно пишется (FR4).
    let probe = JournalProbe::recording("processing-params-failed");
    let journal = RenderJournal::new(probe.sink());
    journal.note_params_failed(
        frame(7),
        ProcessingParamsFailure::InvalidNeutral,
        ProcessingParamsEffect::ReusedPrevious,
    );
    journal.note_params_failed(
        frame(8),
        ProcessingParamsFailure::NoMetadataYet,
        ProcessingParamsEffect::FrameDropped,
    );
    let file = probe.finish();
    let failed = file.events("processing_params_failed");
    assert_eq!(failed.len(), 2);
    assert_eq!(
        (
            failed[0]["seq"].as_u64(),
            failed[0]["reason"].clone(),
            failed[0]["effect"].clone()
        ),
        (Some(7), "invalid_neutral".into(), "reused_previous".into())
    );
    assert_eq!(
        (failed[1]["reason"].clone(), failed[1]["effect"].clone()),
        ("no_metadata_yet".into(), "frame_dropped".into())
    );
}

#[test]
fn layer_records_are_absent_when_the_layer_is_off_and_the_closure_never_runs() {
    let probe = JournalProbe::recording("processing-layer-off");
    let journal = RenderJournal::new(probe.sink());
    journal.note_zoom_plan(
        frame(1),
        plan_facts(PlanKind::Wide, PlanOrigin::IngestBook, 0),
        Some(PlanKind::Sharp),
    );
    journal.note_stream_change(StreamChangeFacts {
        generation: 3,
        camera: None,
        cause: StreamChangeCause::StreamInactive,
        first_frame: None,
    });
    let file = probe.finish();
    assert!(file.of_kind("zoom_plan").is_empty());
    assert!(file.of_kind("zoom_plan_changed").is_empty());
    assert!(file.of_kind("stream_change").is_empty());
}

#[test]
fn a_stream_change_keys_the_first_frame_and_an_inactive_one_has_no_frame() {
    let probe = JournalProbe::recording_with_layers("processing-stream-change", processing_layer(), 4);
    let journal = RenderJournal::new(probe.sink());
    let camera = CameraId::new("3").expect("камера");
    journal.note_stream_change(StreamChangeFacts {
        generation: 5,
        camera: Some(&camera),
        cause: StreamChangeCause::NewPassport,
        first_frame: Some(frame(41)),
    });
    journal.note_stream_change(StreamChangeFacts {
        generation: 6,
        camera: None,
        cause: StreamChangeCause::StreamInactive,
        first_frame: None,
    });
    // Идентификатор длиннее встроенного текста: запись не обрезается, а теряется (счёт потерь полосы).
    let too_long = CameraId::new("x".repeat(CAMERA_ID_CAPACITY + 1)).expect("камера");
    journal.note_stream_change(StreamChangeFacts {
        generation: 7,
        camera: Some(&too_long),
        cause: StreamChangeCause::NewPassport,
        first_frame: Some(frame(42)),
    });
    let file = probe.finish();
    let changes = file.of_kind("stream_change");
    assert_eq!(changes.len(), 2, "длинный идентификатор в журнал не попал: {changes:?}");
    assert_eq!(
        (
            changes[0]["generation"].as_u64(),
            changes[0]["camera"].clone(),
            changes[0]["cause"].clone(),
            changes[0]["seq"].as_u64(),
            changes[0]["sensor_ns"].as_i64(),
        ),
        (Some(5), "3".into(), "new_passport".into(), Some(41), Some(1_041))
    );
    assert!(changes[1].get("seq").is_none() && changes[1].get("camera").is_none());
    assert_eq!(changes[1]["cause"], "stream_inactive");
}

/// Факты `processing_params` с отпечатком, который считает тест (счётчик вызовов видно снаружи).
fn params_facts<'a>(
    params: &'a isp_model::params::IspParams,
    reason: ParamsRecordReason,
    stages: IspStageSet,
    fingerprint: &'a dyn Fn() -> u64,
) -> ResolvedParamsFacts<'a> {
    ResolvedParamsFacts {
        reason,
        params,
        white: Chromaticity::D65,
        exposure_gain: ExposureGain::UNITY,
        stages,
        look_fingerprint: fingerprint,
    }
}

#[test]
fn a_params_record_carries_the_stage_set_in_pass_order_and_a_sixteen_digit_fingerprint() {
    let probe = JournalProbe::recording_with_layers("processing-params-stages", processing_layer(), 4);
    let mut journal = RenderJournal::new(probe.sink());
    let params = crate::vulkan_backend::camera::isp_params::tests::sample_params();
    let stages = IspStageSet::ALL.without(IspStage::LensShading).without(IspStage::Tone);
    journal.note_processing_params(
        frame(5),
        params_facts(&params, ParamsRecordReason::StagesChanged, stages, &|| {
            0x0000_beef_0000_0001
        }),
    );
    let file = probe.finish();
    let records = file.of_kind("processing_params");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["cause"], "stages_changed");
    assert_eq!(records[0]["changed"], serde_json::json!(["stages"]));
    assert_eq!(
        records[0]["stages"],
        serde_json::json!([
            "levels",
            "white_balance",
            "demosaic",
            "color",
            "gamut_compression",
            "look_color",
            "look_lut",
            "output_gamut_compression",
            "oetf",
            "awb_statistics"
        ])
    );
    assert_eq!(records[0]["look_fingerprint"], "0000beef00000001");
}

#[test]
fn the_look_fingerprint_is_computed_only_when_the_layer_is_on() {
    use std::cell::Cell;
    let params = crate::vulkan_backend::camera::isp_params::tests::sample_params();
    let calls = Cell::new(0_u32);
    let fingerprint = || {
        calls.set(calls.get() + 1);
        1_u64
    };
    // Слой выключен: запись не собирается, отпечаток не считается.
    let off = JournalProbe::recording("processing-fingerprint-off");
    let mut journal_off = RenderJournal::new(off.sink());
    journal_off.note_processing_params(
        frame(1),
        params_facts(
            &params,
            ParamsRecordReason::Resolved {
                changed: Default::default(),
            },
            IspStageSet::ALL,
            &fingerprint,
        ),
    );
    assert_eq!(calls.get(), 0, "слой выключен — отпечаток не считался");
    assert!(off.finish().of_kind("processing_params").is_empty());
    // Слой включён: ровно один расчёт на запись.
    let on = JournalProbe::recording_with_layers("processing-fingerprint-on", processing_layer(), 4);
    let mut journal_on = RenderJournal::new(on.sink());
    journal_on.note_processing_params(
        frame(2),
        params_facts(
            &params,
            ParamsRecordReason::Resolved {
                changed: Default::default(),
            },
            IspStageSet::ALL,
            &fingerprint,
        ),
    );
    assert_eq!(calls.get(), 1, "слой включён — отпечаток посчитан один раз");
    assert_eq!(on.finish().of_kind("processing_params").len(), 1);
}

/// Запись `processing_params` без повода камеры: только повтор состояния (если он должен журналу).
fn note_without_own_reason(journal: &mut RenderJournal, params: &isp_model::params::IspParams, sequence: u64) {
    journal.note_processing_params(
        frame(sequence),
        params_facts(params, ParamsRecordReason::NoReasonOfItsOwn, IspStageSet::ALL, &|| 7),
    );
}

/// Поле записи без метки времени `t` и без полей кадра/причины: то, что обязано совпасть у повтора и у пересчёта.
fn values_of(record: &serde_json::Value) -> serde_json::Value {
    let mut values = record.clone();
    for field in ["t", "n", "seq", "sensor_ns", "cause", "changed"] {
        values.as_object_mut().unwrap().remove(field);
    }
    values
}

#[test]
fn every_new_file_gets_one_repeat_with_full_values_and_a_repeat_without_a_new_file_is_silent() {
    let mut probe = JournalProbe::idle_with(
        "processing-repeat-files",
        frame_journal::JournalDesired::enabled(processing_layer()),
        JournalProbe::quick_config(),
    );
    let mut journal = RenderJournal::new(probe.sink());
    let params = crate::vulkan_backend::camera::isp_params::tests::sample_params();
    // Поток начался давно: пересчёт на первом кадре (уйдёт в предысторию и вылетит из неё за окном).
    journal.note_processing_params(
        frame(1),
        params_facts(
            &params,
            ParamsRecordReason::Resolved {
                changed: frame_journal::record::ParamChangeSet::empty()
                    .with(frame_journal::record::ParamChange::Stream),
            },
            IspStageSet::ALL,
            &|| 7,
        ),
    );
    note_without_own_reason(&mut journal, &params, 2);

    probe.begin_recording();
    note_without_own_reason(&mut journal, &params, 3);
    note_without_own_reason(&mut journal, &params, 4);
    let first_file = probe.finish_current_file();

    probe.begin_recording();
    note_without_own_reason(&mut journal, &params, 5);
    note_without_own_reason(&mut journal, &params, 6);
    let second_file = probe.finish_current_file();

    let in_first: Vec<_> = first_file.of_kind("processing_params");
    let repeats_in_first: Vec<_> = in_first
        .iter()
        .filter(|record| record["seq"] == 3 || record["seq"] == 4)
        .collect();
    assert_eq!(repeats_in_first.len(), 1, "один повтор на файл: {in_first:?}");
    assert_eq!(repeats_in_first[0]["seq"], 3, "повтор — на первом кадре файла");
    assert_eq!(repeats_in_first[0]["cause"], "journal_file_start");
    assert_eq!(repeats_in_first[0]["changed"], serde_json::json!([]));
    let resolved = in_first
        .iter()
        .find(|record| record["seq"] == 1)
        .expect("пересчёт в предыстории");
    assert_eq!(resolved["cause"], "resolved");
    assert_eq!(
        values_of(repeats_in_first[0]),
        values_of(resolved),
        "повтор несёт те же полные значения"
    );

    let in_second = second_file.of_kind("processing_params");
    assert_eq!(in_second.len(), 1, "{in_second:?}");
    assert_eq!(
        (in_second[0]["seq"].as_u64(), in_second[0]["cause"].as_str()),
        (Some(5), Some("journal_file_start"))
    );
}

#[test]
fn a_resolve_on_the_frame_a_repeat_is_owed_writes_one_record_with_the_resolve_cause() {
    let mut probe = JournalProbe::idle_with(
        "processing-repeat-precedence",
        frame_journal::JournalDesired::enabled(processing_layer()),
        JournalProbe::quick_config(),
    );
    let mut journal = RenderJournal::new(probe.sink());
    let params = crate::vulkan_backend::camera::isp_params::tests::sample_params();
    note_without_own_reason(&mut journal, &params, 1);
    probe.begin_recording();
    // Первый кадр файла: пересчёт — он и есть повтор.
    journal.note_processing_params(
        frame(2),
        params_facts(
            &params,
            ParamsRecordReason::Resolved {
                changed: frame_journal::record::ParamChangeSet::empty().with(frame_journal::record::ParamChange::White),
            },
            IspStageSet::ALL,
            &|| 7,
        ),
    );
    note_without_own_reason(&mut journal, &params, 3);
    // Смена набора стадий на первом кадре следующего файла тоже гасит повтор.
    let file = probe.finish_current_file();
    probe.begin_recording();
    journal.note_processing_params(
        frame(4),
        params_facts(&params, ParamsRecordReason::StagesChanged, IspStageSet::ALL, &|| 7),
    );
    note_without_own_reason(&mut journal, &params, 5);
    let next_file = probe.finish_current_file();

    let seqs_and_causes =
        |file: &crate::vulkan_backend::camera::journal::test_probe::JournalFile| -> Vec<(u64, String)> {
            file.of_kind("processing_params")
                .iter()
                .filter(|record| record["seq"].as_u64().unwrap() >= 2)
                .map(|record| {
                    (
                        record["seq"].as_u64().unwrap(),
                        record["cause"].as_str().unwrap().to_owned(),
                    )
                })
                .collect()
        };
    assert_eq!(seqs_and_causes(&file), vec![(2, "resolved".to_owned())]);
    assert_eq!(seqs_and_causes(&next_file), vec![(4, "stages_changed".to_owned())]);
}

#[test]
fn turning_the_layer_on_mid_stream_writes_one_layer_enabled_record() {
    let mut probe = JournalProbe::idle_with(
        "processing-repeat-layer",
        frame_journal::JournalDesired::enabled(LayerSet::empty()),
        JournalProbe::quick_config(),
    );
    let mut journal = RenderJournal::new(probe.sink());
    let params = crate::vulkan_backend::camera::isp_params::tests::sample_params();
    // Камера крутится при выключенном слое: ничего не пишется.
    note_without_own_reason(&mut journal, &params, 1);
    // Слой включили в настройках (вне записи действует сразу).
    probe.set_desired(frame_journal::JournalDesired::enabled(processing_layer()));
    note_without_own_reason(&mut journal, &params, 2);
    note_without_own_reason(&mut journal, &params, 3);
    probe.begin_recording();
    note_without_own_reason(&mut journal, &params, 4);
    let file = probe.finish_current_file();

    let seqs_and_causes: Vec<(u64, &str)> = file
        .of_kind("processing_params")
        .iter()
        .map(|record| (record["seq"].as_u64().unwrap(), record["cause"].as_str().unwrap()))
        .collect();
    assert_eq!(
        seqs_and_causes,
        vec![(2, "layer_enabled"), (4, "journal_file_start")],
        "включение слоя — один повтор на первом кадре; файл — свой повтор"
    );
}
