//! Записи входа и выхода кадра, полная сетка, настройки и долгая память.

use serde_json::{Value, json};
use video_stabilization::{ALGORITHM_VERSION, StabilizerLongMemory};

use super::super::*;
use super::rig::{INSTANCE, Scenario, frame_ts, horizon_config, sequence_of, tilted_gravity};

/// Порядок записей кадров в файле: `(вид, frame_id)` для `stab_input` и `stab_frame`.
fn frame_order(file: &crate::vulkan_backend::camera::journal::test_probe::JournalFile) -> Vec<(String, u64)> {
    file.lines
        .iter()
        .filter(|line| matches!(line["k"].as_str(), Some("stab_input" | "stab_frame")))
        .map(|line| {
            (
                line["k"].as_str().unwrap().to_owned(),
                line["frame_id"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn every_fed_frame_has_one_input_record_with_its_own_key() {
    let outcome = Scenario::new(10).run();
    let inputs = outcome.file.of_kind("stab_input");
    assert_eq!(inputs.len(), 10, "ровно одна запись входа на каждый поданный кадр");
    for (index, record) in inputs.iter().enumerate() {
        assert_eq!(record["instance"], INSTANCE);
        assert_eq!(record["frame_id"], index as u64 + 1, "внутренний счётчик стабилизатора");
        assert_eq!(
            record["seq"],
            sequence_of(index),
            "номер кадра потока — из паспорта, не frame_id"
        );
        assert_eq!(record["sensor_ns"], frame_ts(index));
        assert_eq!(record["ingest"], "pushed");
        assert_eq!(record["stream"], json!({"camera": "2", "epoch": 1}));
        assert_eq!(record["valid_area"], json!([0, 0, 4096, 3072]));
        assert_eq!(record["output_extent"], json!([3840, 2160]));
        assert_eq!(record["user_zoom_crop"], json!([0, 384, 4096, 2304]));
        assert_eq!(record["lens_facing"], "back");
        assert_eq!(
            record["timing"],
            json!({
                "exposure_start_ns": frame_ts(index),
                "exposure_ns": 8_000_000,
                "readout_skew_ns": 12_000_000,
                "rows": 3072,
                "fallback": "none"
            })
        );
        assert_eq!(
            record["geometry"]["ois"], "active_unreported",
            "режим Hybrid: OIS работает, отсчётов нет"
        );
        assert_eq!(record["geometry"]["gyro_axes"].as_array().unwrap().len(), 9);
        assert_eq!(
            record["geometry"]["source"], "assumed",
            "профиля у стенда нет: геометрия придумана, и запись это называет"
        );
    }
}

#[test]
fn the_input_record_names_the_profile_as_the_geometry_source_when_the_profile_knows_the_camera() {
    let mut scenario = Scenario::new(6);
    scenario.motion_profile = Some(Arc::new(
        camera_motion::DeviceMotionProfile::parse(include_str!(
            "../../../../../../../device-profiles/oneplus-cph2447/camera-motion.json"
        ))
        .expect("профиль телефона"),
    ));
    let outcome = scenario.run();
    let inputs = outcome.file.of_kind("stab_input");
    assert_eq!(inputs.len(), 6);
    for record in inputs {
        assert_eq!(record["geometry"]["source"], "profile");
        let focal = record["geometry"]["focal_px"].as_f64().expect("фокус");
        assert!(
            (focal - 2865.85).abs() < 1.0,
            "измеренный фокус главной камеры, не доля ширины: {focal}"
        );
    }
}

#[test]
fn every_output_has_one_frame_record_keyed_by_the_output_frame_and_lagging_by_the_look_ahead_depth() {
    let outcome = Scenario::new(10).run();
    let frames = outcome.file.of_kind("stab_frame");
    assert_eq!(frames.len(), 7, "10 кадров при глубине 3 дают 7 выходов");
    assert_eq!(outcome.grids.len(), 7, "в шейдер ушли те же 7 кадров");
    for (output, record) in frames.iter().enumerate() {
        assert_eq!(record["instance"], INSTANCE);
        assert_eq!(record["frame_id"], output as u64 + 1);
        assert_eq!(
            record["seq"],
            sequence_of(output),
            "ключ ВЫХОДНОГО кадра, а не поданного последним"
        );
        assert_eq!(record["sensor_ns"], frame_ts(output));
        assert_eq!(record["mode"], "action");
        assert_eq!(record["outcome"], "ready");
        assert_eq!(record["grid_source"], "solved");
        assert_eq!(
            outcome.grids[output].input_index, output,
            "запись описывает тот кадр, что реально вышел"
        );
    }
    // Выход кадра `f` появляется сразу после входа кадра `f + 3`: отставание равно глубине look-ahead.
    let order = frame_order(&outcome.file);
    for output_frame_id in 1..=7_u64 {
        let position = order
            .iter()
            .position(|entry| *entry == ("stab_frame".to_owned(), output_frame_id))
            .expect("запись выхода есть");
        assert_eq!(
            order[position - 1],
            ("stab_input".to_owned(), output_frame_id + 3),
            "выход {output_frame_id} идёт сразу после входа {}",
            output_frame_id + 3
        );
    }
}

#[test]
fn frame_records_carry_the_applied_correction_zoom_margin_and_look_ahead_facts() {
    let outcome = Scenario::new(12).run();
    let frames = outcome.file.of_kind("stab_frame");
    assert!(!frames.is_empty());
    let mut moved = false;
    for record in &frames {
        let correction = record["correction"].as_array().unwrap();
        assert_eq!(correction.len(), 3);
        moved |= correction.iter().any(|axis| axis.as_f64().unwrap().abs() > 1e-5);
        assert!(record["auto_zoom"].as_f64().unwrap() >= 1.0);
        assert!(record["crop_scale"].as_f64().unwrap() >= 1.0);
        assert!(
            record["edge_margin_px"].as_f64().unwrap() >= 1.9,
            "ограничитель держит выборку не ближе страховочного отступа (2 px): {record}"
        );
        assert!(record["grid_shift_max_px"].as_f64().unwrap() >= 0.0);
        assert_eq!(record["limiter"].as_array().unwrap().len(), 3);
        let window = &record["look_ahead"];
        assert!(
            window["future_frames"].as_u64().unwrap() >= 1,
            "у кадра есть будущее окна: {record}"
        );
        assert!(window["half_width_ns"].as_i64().unwrap() > 0);
        assert_eq!(record["horizon"]["behavior"], "disabled");
        assert!(
            record["horizon"]["file_tilt_rad"].is_null(),
            "опоры горизонта нет — наклон в файле `null`, а не нуль: {record}"
        );
    }
    assert!(moved, "на тряске поправка не нулевая хотя бы на одном кадре");
}

#[test]
fn source_rect_is_the_plan_crop_when_there_is_one_and_no_field_when_there_is_none() {
    let without_plan = Scenario::new(5).run();
    assert!(
        without_plan
            .file
            .of_kind("stab_input")
            .iter()
            .all(|record| record.get("source_rect").is_none()),
        "плана нет (`None` ушёл в `set_active_source_rect`): поля нет — ни нулевого прямоугольника, ни `valid_area`"
    );
    let mut with_plan = Scenario::new(5);
    with_plan.plan_source_crop = Some(PixelRect {
        left: 100,
        top: 80,
        size: PixelSize::new(3800, 2800),
    });
    let outcome = with_plan.run();
    assert!(
        outcome
            .file
            .of_kind("stab_input")
            .iter()
            .all(|record| record["source_rect"] == json!([100, 80, 3800, 2800])),
        "то, что передано `set_active_source_rect`"
    );
}

#[test]
fn gravity_and_the_camera_echo_are_recorded_exactly_as_passed() {
    let mut scenario = Scenario::new(6);
    scenario.config = horizon_config();
    scenario.gravity = Some(tilted_gravity());
    scenario.lens_echo = LensResultEcho {
        optical_stabilization: Some(camera_contract::lens_echo::OpticalStabilizationEcho::On),
        focal_length: camera_contract::lens_echo::FocalLengthMm::new(6.9),
    };
    let outcome = scenario.run();
    for record in outcome.file.of_kind("stab_input") {
        let gravity = &record["gravity"];
        assert_eq!(gravity["t_ns"], 0);
        assert_eq!(gravity["x"].as_f64().unwrap() as f32, 9.66_f32);
        assert_eq!(gravity["y"].as_f64().unwrap() as f32, 1.70_f32);
        assert_eq!(gravity["z"].as_f64().unwrap() as f32, 0.0_f32);
        assert_eq!(record["push"]["gravity_gate"], "used");
        assert_eq!(record["camera"]["ois_mode"], "on");
        assert_eq!(record["camera"]["focal_length_mm"].as_f64().unwrap() as f32, 6.9_f32);
    }
    // Вендорский режим OIS не теряется.
    let mut vendor = Scenario::new(3);
    vendor.lens_echo = LensResultEcho {
        optical_stabilization: Some(camera_contract::lens_echo::OpticalStabilizationEcho::Other(9)),
        focal_length: None,
    };
    let vendor = vendor.run();
    assert!(
        vendor
            .file
            .of_kind("stab_input")
            .iter()
            .all(|record| record["camera"] == json!({"ois_mode": {"other": 9}}))
    );
    let plain = Scenario::new(3).run();
    for record in plain.file.of_kind("stab_input") {
        assert!(record.get("gravity").is_none(), "гравитацию не подавали — поля нет");
        assert_eq!(record["camera"], json!({}), "камера ничего не сообщила — пустой объект");
    }
}

#[test]
fn full_grid_records_carry_exactly_the_grid_that_went_to_the_shader() {
    let mut wanted = Scenario::new(9);
    wanted.full_grid = true;
    let outcome = wanted.run();
    let grids = outcome.file.of_kind("stab_grid");
    assert_eq!(grids.len(), outcome.grids.len(), "полная сетка на каждый выход");
    assert!(!grids.is_empty());
    for (record, delivered) in grids.iter().zip(&outcome.grids) {
        assert_eq!(record["frame_id"], delivered.input_index as u64 + 1);
        assert_eq!(record["seq"], sequence_of(delivered.input_index));
        assert_eq!(record["sensor_ns"], frame_ts(delivered.input_index));
        let uv: Vec<f32> = record["uv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap() as f32)
            .collect();
        let shader: Vec<f32> = delivered.shader_uv.iter().flatten().copied().collect();
        assert_eq!(uv, shader, "узлы в журнале — те же биты, что ушли в шейдер");
        assert_eq!(
            record["cols"].as_u64().unwrap() * record["rows"].as_u64().unwrap() * 2,
            uv.len() as u64
        );
    }

    let summary_only = Scenario::new(9).run();
    assert!(
        summary_only.file.of_kind("stab_grid").is_empty(),
        "полная сетка не запрошена — записей сетки нет"
    );
    assert!(
        !summary_only.file.of_kind("stab_frame").is_empty(),
        "а решение по кадру пишется всегда"
    );
}

#[test]
fn config_record_at_creation_is_the_spec_the_stabilizer_was_built_from() {
    let outcome = Scenario::new(2).run();
    let configs = outcome.file.of_kind("stab_config");
    assert_eq!(configs.len(), 1, "создание записано один раз");
    let record = configs[0];
    assert_eq!(record["reason"], "created");
    assert_eq!(record["instance"], INSTANCE);
    assert_eq!(record["algorithm_version"], ALGORITHM_VERSION);
    assert_eq!(record["mode"], "action");
    assert_eq!(record["look_ahead_frames"], 3);
    let window = StabilizerConfig::new(outcome.spec).unwrap().look_ahead_window();
    assert_eq!(
        record["latency_budget_ns"].as_i64().unwrap(),
        i64::try_from(window.time_budget.as_nanos()).unwrap()
    );
    let parsed: StabilizerConfigSpec = serde_json::from_value(record["spec"].clone()).unwrap();
    assert_eq!(
        parsed, outcome.spec,
        "повтор разбирает настройки тем же типом и получает те же значения"
    );
}

#[test]
fn memory_in_the_input_record_restores_the_same_long_memory_the_stabilizer_holds() {
    let outcome = Scenario::new(12).run();
    let inputs = outcome.file.of_kind("stab_input");
    let memory = |record: &Value| -> Vec<f64> {
        record["memory"]["w"]
            .as_array()
            .unwrap()
            .iter()
            .map(|word| word.as_f64().unwrap())
            .collect()
    };
    let last = memory(inputs.last().unwrap());
    assert_eq!(
        last,
        outcome.final_memory.words.to_vec(),
        "память после последнего вызова — слова стабилизатора"
    );
    assert_eq!(
        inputs.last().unwrap()["memory"]["v"],
        outcome.final_memory.layout_version
    );
    assert_ne!(
        memory(inputs[0]),
        last,
        "память меняется от кадра к кадру: это не константа"
    );

    let restored = StabilizerLongMemory::from_words(outcome.final_memory.layout_version, &last).unwrap();
    assert_eq!(
        restored.to_words(),
        outcome.final_memory,
        "слова из журнала читаются обратно в ту же память (повтор на ПК)"
    );
}

#[test]
fn frame_meta_from_a_passport_carries_the_stream_sequence_and_the_lens_echo() {
    use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
    use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
    use camera_contract::fixtures::camera_id;
    use camera_contract::frame_passport::{
        CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, RawFramePassport, StreamPassport,
    };
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
    use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};

    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 2304),
    };
    let stream = StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: PixelSize::new(4096, 3072),
        readout: ReadoutAspect::SixteenByNine,
        valid_area,
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(PixelSize::new(4096, 3072)),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Rggb,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64, 64, 64, 64],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).unwrap(),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    };
    let mut three_a =
        camera_contract::three_a::ThreeAResultState::unreported(camera_contract::three_a::RequestOrigin::Repeating);
    three_a.lens_echo = LensResultEcho {
        optical_stabilization: Some(camera_contract::lens_echo::OpticalStabilizationEcho::Off),
        focal_length: camera_contract::lens_echo::FocalLengthMm::new(5.4),
    };
    let passport = |capture: FrameCaptureMeta| RawFramePassport {
        stream: Arc::new(stream.clone()),
        sequence: FrameSequence(5150),
        sensor_timestamp: SensorTimestamp::from_nanos(77),
        capture,
    };
    let paired = passport(FrameCaptureMeta::Paired(FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(1),
            sensor_timestamp: Some(SensorTimestamp::from_nanos(77)),
            exposure_time: None,
            sensitivity_iso: None,
            reported_frame_duration: None,
            rolling_shutter_skew: None,
            three_a,
        },
        color: CaptureColorHints::default(),
    }));
    let meta = StabilizerFrameMeta::from_passport(
        &paired,
        camera_contract::ids::LensFacing::Back,
        valid_area,
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        None,
    );
    assert_eq!(meta.sequence, FrameSequence(5150));
    assert_eq!(
        meta.lens_echo, three_a.lens_echo,
        "эхо объектива дошло из ответа камеры"
    );

    let unpaired = passport(FrameCaptureMeta::Missing {
        reason: camera_contract::frame_passport::MissingCaptureMeta::PairingTimedOut,
    });
    let meta = StabilizerFrameMeta::from_passport(
        &unpaired,
        camera_contract::ids::LensFacing::Back,
        valid_area,
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        None,
    );
    assert_eq!(meta.sequence, FrameSequence(5150));
    assert_eq!(
        meta.lens_echo,
        LensResultEcho::UNREPORTED,
        "ответа камеры нет — эха нет"
    );
}
