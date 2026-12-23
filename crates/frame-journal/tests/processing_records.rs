#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Записи слоёв `denoise` и `processing_zoom` как данные: точные строки (сравнение текста, а не `serde_json::Value`,
//! который расширил бы `f32` до `f64`), необязательные поля, «не число → null», границы ёмкости и словари.
//! Журнал и файл здесь не нужны: проверяется то, что уходит в строку.

mod common;

use common::processing as sample;
use frame_journal::record::{
    BaseRecord, DENOISE_ALIGN_TILE_CAPACITY, DenoiseAlignTiles, DenoiseAnchorMissing, DenoiseFoldAlignment,
    DenoiseRecord, DenoiseResetCause, DenoiseRestart, DenoiseRestartReason, EventRecord, InlineText, LookFingerprint,
    ParamChange, ParamChangeSet, ProcessingParamsCause, ProcessingParamsEffect, ProcessingParamsFailure,
    ProcessingRecordError, ProcessingStage, ProcessingStageSet, ProcessingZoomRecord, StaticLabel,
};
use serde_json::{Value, json};

fn denoise_line(record: DenoiseRecord) -> String {
    serde_json::to_string(&record).unwrap()
}

fn zoom_line(record: ProcessingZoomRecord) -> String {
    serde_json::to_string(&record).unwrap()
}

fn event_line(event: EventRecord) -> String {
    serde_json::to_string(&BaseRecord::Event(event)).unwrap()
}

#[test]
fn denoise_frame_line_of_a_folded_step_is_exact() {
    assert_eq!(
        denoise_line(DenoiseRecord::DenoiseFrame(sample::folded_frame(5))),
        concat!(
            r#"{"k":"denoise_frame","seq":5,"sensor_ns":5000,"slot":1,"#,
            r#""policy":{"state":"active","context":"video_1080p","strength":"standard","#,
            r#""layers":{"hot_pixels":true,"temporal":true,"alignment":true,"spatial":"chroma_half3x3"}},"#,
            r#""outcome":"folded","#,
            r#""fold":{"alignment":"motion","expected_error_px":0.25,"skipped_frames":0,"grid_carry":false,"soft_rebase":false,"keyframe_promoted":false},"#,
            r#""history":{"frames_held":5,"limit":8},"planned_gpu_mode":"fold","#,
            r#""noise":{"source":"device_table","iso":400,"exposure_ns":8000000,"shot":[0.5,0.25,0.25,0.5],"read":[1.0,2.0,2.0,1.0],"averaging_factor":0.75},"#,
            r#""knobs":{"temporal":{"strength":0.75,"strictness_sigmas":3.0,"shadow_strictness":1.5,"shadow_level":0.125},"#,
            r#""spatial":{"luma":0.5,"chroma":1.0,"shadow_boost":0.25,"fresh_boost":0.5,"detail_preserve":0.75}}}"#,
        )
    );
}

#[test]
fn denoise_frame_line_of_a_restart_names_the_request_cause_and_the_missing_anchor() {
    assert_eq!(
        denoise_line(DenoiseRecord::DenoiseFrame(sample::restarted_frame(6))),
        concat!(
            r#"{"k":"denoise_frame","seq":6,"sensor_ns":6000,"slot":2,"#,
            r#""policy":{"state":"active","context":"video_1080p","strength":"standard","#,
            r#""layers":{"hot_pixels":true,"temporal":true,"alignment":true,"spatial":"chroma_half3x3"}},"#,
            r#""outcome":"restarted","#,
            r#""restart":{"reason":"requested","cause":"recreated_new_extent","anchor_missing":"gpu_fallback_reset"},"#,
            r#""history":{"frames_held":0,"limit":8},"planned_gpu_mode":"restart","#,
            r#""noise":{"source":"device_table","iso":400,"exposure_ns":8000000,"shot":[0.5,0.25,0.25,0.5],"read":[1.0,2.0,2.0,1.0],"averaging_factor":0.75},"#,
            r#""knobs":{"temporal":{"strength":0.75,"strictness_sigmas":3.0,"shadow_strictness":1.5,"shadow_level":0.125},"#,
            r#""spatial":{"luma":0.5,"chroma":1.0,"shadow_boost":0.25,"fresh_boost":0.5,"detail_preserve":0.75}}}"#,
        )
    );
}

/// Все необязательные части кадра: каждая пишется под своим именем, а отсутствующие не пишутся вовсе.
#[test]
fn denoise_frame_optional_parts_appear_only_when_known() {
    let mut record = sample::restarted_frame(7);
    record.restart = Some(DenoiseRestart {
        reason: DenoiseRestartReason::MotionUnreliable,
        cause: None,
        motion: Some(StaticLabel::new("excessive_motion_blur")),
        anchor_missing: Some(DenoiseAnchorMissing::NoGyroBase),
        expected_error_px: Some(1.5),
        tolerance_px: Some(1.0),
        no_model: Some(StaticLabel::new("iso_outside_table")),
    });
    record.refusal = Some(StaticLabel::new("facts_missing"));
    record.noise.iso = None;
    record.noise.exposure_ns = None;
    record.noise.shot = None;
    record.noise.read = None;
    record.noise.averaging_factor = None;
    record.knobs.spatial = None;
    let value: Value = serde_json::from_str(&denoise_line(DenoiseRecord::DenoiseFrame(record))).unwrap();
    assert_eq!(
        value["restart"],
        json!({
            "reason": "motion_unreliable", "motion": "excessive_motion_blur", "anchor_missing": "no_gyro_base",
            "expected_error_px": 1.5, "tolerance_px": 1.0, "no_model": "iso_outside_table"
        })
    );
    assert_eq!(value["refusal"], "facts_missing");
    assert_eq!(
        value["planned_gpu_mode"], "restart",
        "режим GPU записан, пока он был запланирован"
    );
    assert_eq!(
        value["noise"],
        json!({"source": "device_table"}),
        "у модели без чисел остаётся лишь источник"
    );
    assert!(value["knobs"].get("spatial").is_none(), "слой выключен — ручек нет");
    assert!(value.get("fold").is_none());
}

/// Кадр без GPU-прохода временного слоя (отказ, сбой, обход): режима GPU в записи нет совсем, а не «fold».
#[test]
fn a_frame_without_a_planned_gpu_pass_has_no_planned_gpu_mode_on_the_wire() {
    let mut refused = sample::folded_frame(9);
    refused.outcome = frame_journal::record::DenoiseOutcome::Refused;
    refused.fold = None;
    refused.refusal = Some(StaticLabel::new("facts_missing"));
    refused.planned_gpu_mode = None;
    let line = denoise_line(DenoiseRecord::DenoiseFrame(refused));
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["outcome"], "refused");
    assert!(
        value.get("planned_gpu_mode").is_none(),
        "без запланированного прохода поля нет: {line}"
    );
    assert!(
        line.contains(r#""history":{"frames_held":5,"limit":8},"noise":"#),
        "соседние поля на месте: {line}"
    );
}

#[test]
fn fold_with_grid_carry_and_soft_rebase_writes_the_carried_frames() {
    let mut record = sample::folded_frame(8);
    let fold = record.fold.as_mut().unwrap();
    fold.alignment = DenoiseFoldAlignment::AssumedStatic;
    fold.expected_error_px = None;
    fold.skipped_frames = 2;
    fold.grid_carry = true;
    fold.carried_frames = Some(3);
    fold.soft_rebase = true;
    fold.keyframe_promoted = true;
    let value: Value = serde_json::from_str(&denoise_line(DenoiseRecord::DenoiseFrame(record))).unwrap();
    assert_eq!(
        value["fold"],
        json!({
            "alignment": "assumed_static", "skipped_frames": 2, "grid_carry": true, "carried_frames": 3,
            "soft_rebase": true, "keyframe_promoted": true
        })
    );
}

#[test]
fn denoise_align_line_is_exact_with_and_without_the_tile_copy() {
    assert_eq!(
        denoise_line(DenoiseRecord::DenoiseAlign(sample::align(5, 3))),
        concat!(
            r#"{"k":"denoise_align","seq":5,"sensor_ns":5000,"slot":1,"status":"applied_image_fit","model":"affine","#,
            r#""usable_tiles":20,"inlier_tiles":18,"attempted_tiles":24,"required_inliers":8,"residual_px":0.125,"#,
            r#""expected_error_px":0.25,"soft_rebase":false,"promoted_keyframe":false,"#,
            r#""model_f_ratio":4.5,"model_rss_perspective":0.75,"#,
            r#""frame_to_anchor":[[1.0,0.0,2.5],[0.0,1.0,-1.5],[0.0,0.0,1.0]],"tile_grid":[6,4],"#,
            r#""tiles":[{"status":"converged","offset_px":[0.0,-0.5],"gain":1.0,"bias":0.0},"#,
            r#"{"status":"no_texture_target","offset_px":[1.0,-1.5],"gain":1.0,"bias":0.0},"#,
            r#"{"status":"converged","offset_px":[2.0,-2.5],"gain":1.0,"bias":0.0}]}"#,
        )
    );
    let without = denoise_line(DenoiseRecord::DenoiseAlign(sample::align(5, 0)));
    assert!(
        !without.contains(r#","tiles":"#),
        "копию плиток не снимали — поля нет: {without}"
    );
    assert!(without.ends_with(r#""tile_grid":[6,4]}"#), "{without}");

    // F-тест не считался (чистый перенос, отказ): поля остаются в строке и равны null, а не пропадают.
    let mut skipped = sample::align(5, 0);
    skipped.model_f_ratio = None;
    skipped.model_rss_perspective = None;
    let value: Value = serde_json::from_str(&denoise_line(DenoiseRecord::DenoiseAlign(skipped))).unwrap();
    let fields = value.as_object().unwrap();
    assert_eq!(fields.get("model_f_ratio"), Some(&Value::Null));
    assert_eq!(fields.get("model_rss_perspective"), Some(&Value::Null));
}

#[test]
fn a_full_grid_of_24_tiles_fits_and_25_do_not() {
    assert_eq!(DENOISE_ALIGN_TILE_CAPACITY, 24);
    let full = sample::align(1, 24);
    let value: Value = serde_json::from_str(&denoise_line(DenoiseRecord::DenoiseAlign(full))).unwrap();
    assert_eq!(value["tiles"].as_array().unwrap().len(), 24);
    assert_eq!(value["tiles"][23]["offset_px"], json!([23.0, -23.5]));

    let too_many: Vec<_> = (0..25).map(sample::tile).collect();
    let error = DenoiseAlignTiles::new(&too_many).unwrap_err();
    assert_eq!((error.capacity, error.requested), (24, 25), "обрезки нет: ошибка");
    assert_eq!(
        DenoiseAlignTiles::new(&too_many[..3]).unwrap(),
        DenoiseAlignTiles::new(&too_many[..3]).unwrap()
    );
}

#[test]
fn tiles_collected_from_an_iterator_equal_tiles_copied_from_a_slice_and_overflow_is_an_error() {
    let tiles: Vec<_> = (0..24).map(sample::tile).collect();
    let from_slice = DenoiseAlignTiles::new(&tiles).unwrap();
    let from_iterator = DenoiseAlignTiles::from_tiles(tiles.iter().copied()).unwrap();
    assert_eq!(from_iterator, from_slice);
    assert_eq!(from_iterator.as_slice().len(), 24);
    assert_eq!(
        DenoiseAlignTiles::from_tiles(std::iter::empty())
            .unwrap()
            .as_slice()
            .len(),
        0
    );
    let error = DenoiseAlignTiles::from_tiles((0..30).map(sample::tile)).unwrap_err();
    assert_eq!(
        (error.capacity, error.requested),
        (24, 30),
        "обрезки нет: ошибка с числом плиток"
    );
}

/// Число, которое не конечно, не ломает запись: на его месте `null`, остальное целое.
#[test]
fn a_non_finite_number_is_written_as_null_and_the_rest_of_the_line_survives() {
    let mut record = sample::align(2, 0);
    record.residual_px = f32::NAN;
    record.frame_to_anchor[0][2] = f32::INFINITY;
    let value: Value = serde_json::from_str(&denoise_line(DenoiseRecord::DenoiseAlign(record))).unwrap();
    assert_eq!(value["residual_px"], Value::Null);
    assert_eq!(value["frame_to_anchor"][0], json!([1.0, 0.0, null]));
    assert_eq!(value["inlier_tiles"], 18);
}

#[test]
fn processing_params_line_is_exact_and_lists_changes_in_vocabulary_order() {
    assert_eq!(
        zoom_line(ProcessingZoomRecord::ProcessingParams(sample::params(5))),
        concat!(
            r#"{"k":"processing_params","seq":5,"sensor_ns":5000,"cause":"resolved","changed":["white","exposure_gain"],"#,
            r#""white_xy":[0.3127,0.329],"wb_gains":[2.0,1.0,1.5],"black":[64.0,64.0,64.0,64.0],"white_level":1023.0,"#,
            r#""ccm":[1.5,-0.25,-0.25,-0.5,1.75,-0.25,0.0,-0.5,1.5],"gamut":"display_p3","output_profile":"sdr_video","#,
            r#""tone_base":"filmic","exposure_gain":1.0,"lens_shading":"map","#,
            r#""stages":["levels","white_balance","demosaic","color","gamut_compression","tone","look_color","#,
            r#""output_gamut_compression","oetf","awb_statistics"],"look_fingerprint":"00abcdef01234567"}"#,
        )
    );
}

/// Запись смены набора стадий: `changed` только `stages`, набор — новый; отпечаток с ведущими нулями остаётся шестнадцатью цифрами.
#[test]
fn a_stage_set_only_params_line_names_stages_and_keeps_a_sixteen_digit_fingerprint() {
    let mut record = sample::params(9);
    record.changed = ParamChangeSet::empty().with(ParamChange::Stages);
    record.stages = ProcessingStageSet::empty()
        .with(ProcessingStage::Levels)
        .with(ProcessingStage::Oetf);
    record.look_fingerprint = LookFingerprint(0xf);
    let value: Value = serde_json::from_str(&zoom_line(ProcessingZoomRecord::ProcessingParams(record))).unwrap();
    assert_eq!(value["changed"], json!(["stages"]));
    assert_eq!(value["stages"], json!(["levels", "oetf"]));
    assert_eq!(value["look_fingerprint"], "000000000000000f");
}

/// Каждый повод записи `processing_params` назван в строке под своим именем, а `changed` у повторов пуст: полные значения
/// несут все четыре причины. Строки сравниваются целиком (общий хвост со значениями — один на все причины).
#[test]
fn every_processing_params_cause_has_its_exact_line_with_full_values() {
    const VALUES: &str = concat!(
        r#""white_xy":[0.3127,0.329],"wb_gains":[2.0,1.0,1.5],"black":[64.0,64.0,64.0,64.0],"white_level":1023.0,"#,
        r#""ccm":[1.5,-0.25,-0.25,-0.5,1.75,-0.25,0.0,-0.5,1.5],"gamut":"display_p3","output_profile":"sdr_video","#,
        r#""tone_base":"filmic","exposure_gain":1.0,"lens_shading":"map","#,
        r#""stages":["levels","white_balance","demosaic","color","gamut_compression","tone","look_color","#,
        r#""output_gamut_compression","oetf","awb_statistics"],"look_fingerprint":"00abcdef01234567"}"#,
    );
    let stages_only = ParamChangeSet::empty().with(ParamChange::Stages);
    let cases = [
        (
            ProcessingParamsCause::Resolved,
            sample::params(5).changed,
            r#""cause":"resolved","changed":["white","exposure_gain"]"#,
        ),
        (
            ProcessingParamsCause::StagesChanged,
            stages_only,
            r#""cause":"stages_changed","changed":["stages"]"#,
        ),
        (
            ProcessingParamsCause::JournalFileStart,
            ParamChangeSet::empty(),
            r#""cause":"journal_file_start","changed":[]"#,
        ),
        (
            ProcessingParamsCause::LayerEnabled,
            ParamChangeSet::empty(),
            r#""cause":"layer_enabled","changed":[]"#,
        ),
    ];
    for (cause, changed, head) in cases {
        let mut record = sample::params(7);
        record.cause = cause;
        record.changed = changed;
        assert_eq!(
            zoom_line(ProcessingZoomRecord::ProcessingParams(record)),
            format!(r#"{{"k":"processing_params","seq":7,"sensor_ns":7000,{head},{VALUES}"#),
            "причина {cause:?}"
        );
    }
}

#[test]
fn processing_stage_set_behaves_like_a_set_and_writes_names_in_pass_order() {
    // Порядок вставки не важен: строка идёт в порядке прохода ISP.
    let set: ProcessingStageSet = [ProcessingStage::Oetf, ProcessingStage::Levels, ProcessingStage::LookLut]
        .into_iter()
        .collect();
    assert_eq!(serde_json::to_string(&set).unwrap(), r#"["levels","look_lut","oetf"]"#);
    assert!(set.contains(ProcessingStage::LookLut) && !set.contains(ProcessingStage::Tone));
    assert_eq!(serde_json::to_string(&ProcessingStageSet::empty()).unwrap(), "[]");
    // Каждая из двенадцати стадий различима и помнится.
    let all: ProcessingStageSet = ProcessingStage::ALL.into_iter().collect();
    assert_eq!(all.iter().collect::<Vec<_>>(), ProcessingStage::ALL.to_vec());
    assert_eq!(
        serde_json::to_string(&all).unwrap(),
        concat!(
            r#"["levels","lens_shading","white_balance","demosaic","color","gamut_compression","tone","look_color","#,
            r#""look_lut","output_gamut_compression","oetf","awb_statistics"]"#
        )
    );
}

#[test]
fn param_change_set_behaves_like_a_set_and_writes_names_in_vocabulary_order() {
    // Порядок вставки не важен: строка всегда идёт в порядке словаря.
    let set: ParamChangeSet = [ParamChange::LensShading, ParamChange::Stream, ParamChange::Look]
        .into_iter()
        .collect();
    assert_eq!(
        serde_json::to_string(&set).unwrap(),
        r#"["stream","look","lens_shading"]"#
    );
    assert!(set.contains(ParamChange::Look) && !set.contains(ParamChange::White));
    assert_eq!(serde_json::to_string(&ParamChangeSet::empty()).unwrap(), "[]");
    assert!(ParamChangeSet::empty().is_empty() && !set.is_empty());
    // Дважды один вход — один элемент.
    assert_eq!(
        serde_json::to_string(
            &ParamChangeSet::empty()
                .with(ParamChange::Gamut)
                .with(ParamChange::Gamut)
        )
        .unwrap(),
        r#"["gamut"]"#
    );
    // Каждый из десяти входов различим и помнится.
    let all: ParamChangeSet = ParamChange::ALL.into_iter().collect();
    assert_eq!(all.iter().collect::<Vec<_>>(), ParamChange::ALL.to_vec());
    assert_eq!(
        serde_json::to_string(&all).unwrap(),
        r#"["stream","white","levels","gamut","output_profile","exposure_gain","look","tone_base","lens_shading","stages"]"#
    );
}

#[test]
fn zoom_plan_records_are_exact() {
    assert_eq!(
        zoom_line(ProcessingZoomRecord::ZoomPlan(sample::zoom_plan(5))),
        concat!(
            r#"{"k":"zoom_plan","seq":5,"sensor_ns":5000,"kind":"sharp","source":"ingest_book","sampling":"area_box","#,
            r#""crop":[256.0,192.0,3520.0,2640.0],"output_cells":[960,540],"read_step_milli":1833,"zoom":1.5,"switches":3}"#,
        )
    );
    assert_eq!(
        zoom_line(ProcessingZoomRecord::ZoomPlanChanged(sample::zoom_plan_changed(5))),
        r#"{"k":"zoom_plan_changed","seq":5,"sensor_ns":5000,"from":"wide","to":"sharp","switches":3}"#
    );
}

#[test]
fn stream_change_has_a_frame_key_only_for_a_new_passport() {
    assert_eq!(
        zoom_line(ProcessingZoomRecord::StreamChange(sample::stream_change_new_passport())),
        r#"{"k":"stream_change","generation":4,"camera":"2","cause":"new_passport","seq":77,"sensor_ns":77000}"#
    );
    assert_eq!(
        zoom_line(ProcessingZoomRecord::StreamChange(sample::stream_change_inactive())),
        r#"{"k":"stream_change","generation":5,"cause":"stream_inactive"}"#
    );
}

#[test]
fn a_camera_id_longer_than_the_inline_capacity_is_a_build_error_not_a_truncation() {
    let error = InlineText::<16>::new("this-id-is-far-too-long").map_err(ProcessingRecordError::from);
    assert!(matches!(error, Err(ProcessingRecordError::CameraId(too_long)) if too_long.capacity == 16));
    let tiles_error = DenoiseAlignTiles::new(&(0..30).map(sample::tile).collect::<Vec<_>>())
        .map_err(ProcessingRecordError::from)
        .unwrap_err();
    assert!(matches!(tiles_error, ProcessingRecordError::AlignTiles(over) if over.requested == 30));
}

#[test]
fn base_events_of_the_denoiser_and_the_params_are_exact() {
    assert_eq!(
        event_line(EventRecord::DenoiseReset {
            seq: 9,
            sensor_ns: 9000,
            reason: DenoiseRestartReason::Requested,
            cause: Some(DenoiseResetCause::RecreatedAfterVramRelease),
        }),
        r#"{"k":"event","event":"denoise_reset","seq":9,"sensor_ns":9000,"reason":"requested","cause":"recreated_after_vram_release"}"#
    );
    assert_eq!(
        event_line(EventRecord::DenoiseReset {
            seq: 9,
            sensor_ns: 9000,
            reason: DenoiseRestartReason::FirstFrame,
            cause: None,
        }),
        r#"{"k":"event","event":"denoise_reset","seq":9,"sensor_ns":9000,"reason":"first_frame"}"#
    );
    assert_eq!(
        event_line(EventRecord::DenoiseGpuReset {
            seq: 9,
            sensor_ns: 9000,
            usable_tiles: 3,
            inlier_tiles: 1,
            required_inliers: 8,
        }),
        r#"{"k":"event","event":"denoise_gpu_reset","seq":9,"sensor_ns":9000,"usable_tiles":3,"inlier_tiles":1,"required_inliers":8}"#
    );
    assert_eq!(
        event_line(EventRecord::ProcessingParamsFailed {
            seq: 9,
            sensor_ns: 9000,
            reason: ProcessingParamsFailure::InvalidNeutral,
            effect: ProcessingParamsEffect::ReusedPrevious,
        }),
        r#"{"k":"event","event":"processing_params_failed","seq":9,"sensor_ns":9000,"reason":"invalid_neutral","effect":"reused_previous"}"#
    );
    assert_eq!(
        event_line(EventRecord::ProcessingParamsFailed {
            seq: 10,
            sensor_ns: 10000,
            reason: ProcessingParamsFailure::NoMetadataYet,
            effect: ProcessingParamsEffect::FrameDropped,
        }),
        r#"{"k":"event","event":"processing_params_failed","seq":10,"sensor_ns":10000,"reason":"no_metadata_yet","effect":"frame_dropped"}"#
    );
}

/// Словари закрыты и пишутся теми именами, которые читает инструмент на ПК (метки с цифрами заданы явно).
#[test]
fn vocabulary_labels_are_the_exact_wire_names() {
    use frame_journal::record::{
        DenoiseAlignModel, DenoiseAlignStatus, DenoiseContext, DenoiseNoiseSource, DenoiseOutcome,
        DenoisePlannedGpuMode, DenoisePolicyState, DenoiseSpatialMode, DenoiseStrength, DenoiseTileStatus,
        StreamChangeCause, ZoomPlanKind, ZoomPlanSource, ZoomSampling,
    };
    fn names<T: serde::Serialize>(values: &[T]) -> Vec<String> {
        values
            .iter()
            .map(|value| serde_json::to_value(value).unwrap().as_str().unwrap().to_owned())
            .collect()
    }
    assert_eq!(
        names(&[
            DenoisePolicyState::Active,
            DenoisePolicyState::DaylightBypass,
            DenoisePolicyState::BurstBypass,
            DenoisePolicyState::ManualOff
        ]),
        ["active", "daylight_bypass", "burst_bypass", "manual_off"]
    );
    assert_eq!(
        names(&[
            DenoiseContext::Viewfinder,
            DenoiseContext::StillSingle,
            DenoiseContext::StillBurst,
            DenoiseContext::Video1080p,
            DenoiseContext::Video4k30,
            DenoiseContext::Video4k60
        ]),
        [
            "viewfinder",
            "still_single",
            "still_burst",
            "video_1080p",
            "video_4k30",
            "video_4k60"
        ]
    );
    assert_eq!(
        names(&[
            DenoiseStrength::Light,
            DenoiseStrength::Standard,
            DenoiseStrength::Strong
        ]),
        ["light", "standard", "strong"]
    );
    assert_eq!(
        names(&[
            DenoiseSpatialMode::Off,
            DenoiseSpatialMode::Bilateral5x5,
            DenoiseSpatialMode::Bilateral3x3,
            DenoiseSpatialMode::ChromaHalf,
            DenoiseSpatialMode::ChromaHalf3x3
        ]),
        ["off", "bilateral5x5", "bilateral3x3", "chroma_half", "chroma_half3x3"]
    );
    assert_eq!(
        names(&[
            DenoiseOutcome::Folded,
            DenoiseOutcome::Restarted,
            DenoiseOutcome::Refused,
            DenoiseOutcome::Failed,
            DenoiseOutcome::Bypassed,
            DenoiseOutcome::NoFrameYet
        ]),
        ["folded", "restarted", "refused", "failed", "bypassed", "no_frame_yet"]
    );
    assert_eq!(
        names(&[
            DenoiseRestartReason::FirstFrame,
            DenoiseRestartReason::Requested,
            DenoiseRestartReason::StreamChanged,
            DenoiseRestartReason::OutOfOrder,
            DenoiseRestartReason::NoNoiseModel,
            DenoiseRestartReason::ExposureUnreported,
            DenoiseRestartReason::MotionUnavailable,
            DenoiseRestartReason::MotionUnreliable
        ]),
        [
            "first_frame",
            "requested",
            "stream_changed",
            "out_of_order",
            "no_noise_model",
            "exposure_unreported",
            "motion_unavailable",
            "motion_unreliable"
        ]
    );
    assert_eq!(
        names(&[
            DenoiseResetCause::Seek,
            DenoiseResetCause::Reenabled,
            DenoiseResetCause::LensChanged,
            DenoiseResetCause::ModeChanged,
            DenoiseResetCause::StreamRestarted,
            DenoiseResetCause::ReturnedFromBackground,
            DenoiseResetCause::SurfaceLost,
            DenoiseResetCause::ProcessingFailed,
            DenoiseResetCause::Explicit,
            DenoiseResetCause::RecreatedNewExtent,
            DenoiseResetCause::RecreatedAfterVramRelease,
            DenoiseResetCause::SceneStart
        ]),
        [
            "seek",
            "reenabled",
            "lens_changed",
            "mode_changed",
            "stream_restarted",
            "returned_from_background",
            "surface_lost",
            "processing_failed",
            "explicit",
            "recreated_new_extent",
            "recreated_after_vram_release",
            "scene_start"
        ]
    );
    assert_eq!(
        names(&[
            DenoiseAnchorMissing::GpuFallbackReset,
            DenoiseAnchorMissing::AnchorRebuild,
            DenoiseAnchorMissing::NoiseNotReady,
            DenoiseAnchorMissing::NoGyroBase
        ]),
        [
            "gpu_fallback_reset",
            "anchor_rebuild",
            "noise_not_ready",
            "no_gyro_base"
        ]
    );
    assert_eq!(
        names(&[
            DenoisePlannedGpuMode::Fold,
            DenoisePlannedGpuMode::Restart,
            DenoisePlannedGpuMode::Rebase
        ]),
        ["fold", "restart", "rebase"]
    );
    assert_eq!(
        names(&[
            DenoiseNoiseSource::DeviceTable,
            DenoiseNoiseSource::PhoneProfile,
            DenoiseNoiseSource::Unavailable
        ]),
        ["device_table", "phone_profile", "unavailable"]
    );
    assert_eq!(
        names(&[
            DenoiseAlignStatus::AppliedImageFit,
            DenoiseAlignStatus::FallbackGyro,
            DenoiseAlignStatus::FallbackReset
        ]),
        ["applied_image_fit", "fallback_gyro", "fallback_reset"]
    );
    assert_eq!(
        names(&[
            DenoiseAlignModel::None,
            DenoiseAlignModel::Affine,
            DenoiseAlignModel::Perspective,
            DenoiseAlignModel::Translation
        ]),
        ["none", "affine", "perspective", "translation"]
    );
    assert_eq!(
        names(&[
            DenoiseTileStatus::Converged,
            DenoiseTileStatus::NotConverged,
            DenoiseTileStatus::Degenerate,
            DenoiseTileStatus::Diverged,
            DenoiseTileStatus::LeftTheFrame,
            DenoiseTileStatus::NoTextureTarget,
            DenoiseTileStatus::NoTextureReference
        ]),
        [
            "converged",
            "not_converged",
            "degenerate",
            "diverged",
            "left_the_frame",
            "no_texture_target",
            "no_texture_reference"
        ]
    );
    assert_eq!(names(&[ZoomPlanKind::Wide, ZoomPlanKind::Sharp]), ["wide", "sharp"]);
    assert_eq!(
        names(&[
            ZoomPlanSource::IngestBook,
            ZoomPlanSource::Neighbour,
            ZoomPlanSource::ChainDefault
        ]),
        ["ingest_book", "neighbour", "chain_default"]
    );
    assert_eq!(
        names(&[ZoomSampling::Native, ZoomSampling::AreaBox]),
        ["native", "area_box"]
    );
    assert_eq!(
        names(&[StreamChangeCause::NewPassport, StreamChangeCause::StreamInactive]),
        ["new_passport", "stream_inactive"]
    );
    assert_eq!(
        names(&[
            ProcessingParamsFailure::NoMetadataYet,
            ProcessingParamsFailure::Sensor,
            ProcessingParamsFailure::InvalidNeutral,
            ProcessingParamsFailure::Levels,
            ProcessingParamsFailure::Resolve
        ]),
        ["no_metadata_yet", "sensor", "invalid_neutral", "levels", "resolve"]
    );
    assert_eq!(
        names(&[
            ProcessingParamsEffect::ReusedPrevious,
            ProcessingParamsEffect::FrameDropped
        ]),
        ["reused_previous", "frame_dropped"]
    );
}
