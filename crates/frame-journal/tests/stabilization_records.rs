#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Записи слоя `stabilization` как данные: точные строки, чтение теми же типами, числа крайних значений, «не число»
//! и границы ёмкости. Журнал и файл здесь не нужны: проверяется то, что уходит в строку и возвращается из неё.

mod common;

use common::stab;
use frame_journal::record::{
    BoundedSeq, GYRO_SAMPLES_PER_RECORD, GyroSample, GyroSamplesRecord, STAB_GRID_NODE_CAPACITY, STAB_MEMORY_WORDS,
    StabConfigRecord, StabGridRecord, StabInputRecord, StabMemory, StabRecordError, StabSpecJson, StabStreamKey,
    StabilizationRecord,
};
use serde_json::{Value, json};

/// Строка журнала записи: `{"t":42,"k":...}` так, как её пишет поток записи (метка и тело на одном уровне).
fn line_of(record: &StabilizationRecord) -> String {
    let mut value = serde_json::to_value(record).unwrap();
    let object = value.as_object_mut().unwrap();
    object.insert("t".to_owned(), json!(42));
    serde_json::to_string(&value).unwrap()
}

/// Строка, которую пишет сама запись, без метки: ключи в порядке полей (проверка точного текста).
fn body_of(record: &StabilizationRecord) -> String {
    serde_json::to_string(record).unwrap()
}

#[test]
fn stab_input_line_is_exact_and_reads_back_to_the_same_record() {
    let record = StabilizationRecord::StabInput(stab::input(5));
    assert_eq!(
        body_of(&record),
        concat!(
            r#"{"k":"stab_input","instance":2,"frame_id":5,"seq":105,"sensor_ns":5000000,"ingest":"pushed","#,
            r#""stream":{"camera":"0","epoch":3},"#,
            r#""timing":{"exposure_start_ns":999000,"exposure_ns":8000000,"readout_skew_ns":12000000,"rows":3000,"fallback":"none"},"#,
            r#""geometry":{"focal_px":2840.5,"principal":[2016.0,1512.0],"gyro_axes":[0.0,1.0,0.0,-1.0,0.0,0.0,0.0,0.0,1.0],"ois":"absent","clock_offset_ns":3000000,"source":"profile"},"#,
            r#""valid_area":[0,0,4032,3024],"output_extent":[3840,2160],"source_rect":[8,6,4016,3012],"lens_facing":"back","#,
            r#""gravity":{"t_ns":990000,"x":0.25,"y":9.75,"z":-0.5},"gyro_hwm_ns":1001000,"#,
            r#""push":{"coverage":"ok","window_from_ns":990000,"window_to_ns":1010000,"samples":8,"first_ns":991000,"last_ns":1009000,"max_spacing_ns":2500000,"step_rotation":[0.001,-0.002,0.0005],"step_dt_ns":16666666,"gravity_gate":"used","gravity_age_ns":10000},"#,
            r#""camera":{"ois_mode":"off","focal_length_mm":6.9},"#,
            r#""memory":{"v":1,"w":[0.5,-0.25,1e-9]}}"#,
        )
    );
    let (t, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(t, 42);
    assert_eq!(back, record);
    assert_eq!(line_of(&back), line_of(&record), "строка → тип → та же строка");
}

#[test]
fn optional_input_parts_appear_only_when_known() {
    let mut input = stab::input(1);
    input.user_zoom_crop = Some([100, 50, 3000, 2000]);
    input.lens_facing = None;
    input.gravity = None;
    input.gyro_hwm_ns = None;
    input.camera = Default::default();
    let push = input.push.as_mut().unwrap();
    push.first_ns = None;
    push.last_ns = None;
    push.max_spacing_ns = None;
    push.gravity_age_ns = None;
    let text = body_of(&StabilizationRecord::StabInput(input));
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["user_zoom_crop"], json!([100, 50, 3000, 2000]));
    for absent in ["lens_facing", "gravity", "gyro_hwm_ns"] {
        assert!(value.get(absent).is_none(), "{absent} не пишется без значения: {text}");
    }
    assert_eq!(value["camera"], json!({}), "камера без данных — пустой объект");
    assert!(value["push"].get("first_ns").is_none());
    let (_, back) = StabilizationRecord::parse_line(&line_of(&StabilizationRecord::StabInput(input))).unwrap();
    assert_eq!(back, StabilizationRecord::StabInput(input));
}

#[test]
fn an_input_that_never_reached_the_stabilizer_has_no_geometry_push_or_source_rect() {
    use frame_journal::record::StabIngest;
    let mut input = stab::input(6);
    input.ingest = StabIngest::NoGeometry;
    input.geometry = None;
    input.push = None;
    input.source_rect = None;
    let record = StabilizationRecord::StabInput(input);
    let value: Value = serde_json::from_str(&body_of(&record)).unwrap();
    for absent in ["geometry", "push", "source_rect"] {
        assert!(value.get(absent).is_none(), "поля `{absent}` нет в строке: {value}");
    }
    assert_eq!(value["ingest"], "no_geometry");
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record, "строка без этих полей читается обратно в `None`");
    let back: StabilizationRecord = serde_json::from_str(&body_of(&record)).unwrap();
    assert_eq!(back, record);
}

#[test]
fn a_vendor_ois_mode_keeps_its_code() {
    use frame_journal::record::CameraOisMode;
    let mut input = stab::input(2);
    input.camera.ois_mode = Some(CameraOisMode::Other(7));
    let record = StabilizationRecord::StabInput(input);
    let value: Value = serde_json::from_str(&body_of(&record)).unwrap();
    assert_eq!(value["camera"]["ois_mode"], json!({"other": 7}));
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record);
    for (mode, name) in [(CameraOisMode::Off, "off"), (CameraOisMode::On, "on")] {
        assert_eq!(
            serde_json::to_value(mode).unwrap(),
            json!(name),
            "прежние значения не изменились"
        );
    }
}

#[test]
fn stab_frame_line_is_exact_and_reads_back() {
    let record = StabilizationRecord::StabFrame(stab::frame(5));
    assert_eq!(
        body_of(&record),
        concat!(
            r#"{"k":"stab_frame","instance":2,"frame_id":5,"seq":105,"sensor_ns":5000000,"mode":"action","outcome":"ready","#,
            r#""correction":[0.01,-0.02,0.003],"auto_zoom":1.05,"crop_scale":1.2,"clamped":false,"grid_boundary_flag":false,"grid_source":"solved","edge_margin_px":14.5,"#,
            r#""limiter":[0.5,-0.5,0.0],"#,
            r#""look_ahead":{"future_frames":8,"future_span_ns":133000000,"past_span_ns":600000000,"half_width_ns":200000000,"narrowing":0.75},"#,
            r#""horizon":{"behavior":"leveling","reference":"gravity","camera_roll_rad":0.1,"applied_roll_rad":0.1,"leveling_roll_rad":0.08,"file_tilt_rad":0.0,"at_limit":false},"#,
            r#""angular_speed_rad_s":0.4,"grid_shift_max_px":6.25}"#,
        )
    );
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record);
}

#[test]
fn grid_flags_are_written_as_they_are_and_read_back() {
    use frame_journal::record::StabGridSource;
    let sources = [
        (StabGridSource::Solved, "solved"),
        (StabGridSource::FallbackIdentity, "fallback_identity"),
        (StabGridSource::Unsolved, "unsolved"),
    ];
    for (source, name) in sources {
        let mut frame = stab::frame(4);
        frame.grid_boundary_flag = true;
        frame.grid_source = source;
        let record = StabilizationRecord::StabFrame(frame);
        let value: serde_json::Value = serde_json::from_str(&body_of(&record)).unwrap();
        assert_eq!(value["grid_source"], name);
        assert_eq!(value["grid_boundary_flag"], true);
        let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
        assert_eq!(back, record, "{name} читается теми же битами");
    }
}

#[test]
fn degraded_frame_carries_reason_and_gap() {
    use frame_journal::record::{StabDegradedReason, StabOutcome};
    let mut frame = stab::frame(9);
    frame.outcome = StabOutcome::Degraded;
    frame.reason = Some(StabDegradedReason::Gap);
    frame.gap_from_ns = Some(1_000);
    frame.gap_to_ns = Some(31_000);
    frame.horizon.at_limit = true;
    frame.horizon.residual_roll_rad = Some(0.02);
    let record = StabilizationRecord::StabFrame(frame);
    let value: Value = serde_json::from_str(&body_of(&record)).unwrap();
    assert_eq!(value["outcome"], "degraded");
    assert_eq!(value["reason"], "gap");
    assert_eq!(value["gap_from_ns"], 1_000);
    assert_eq!(value["gap_to_ns"], 31_000);
    assert_eq!(value["horizon"]["residual_roll_rad"], 0.02);
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record);
}

#[test]
fn gyro_samples_line_is_exact_and_columns_are_in_time_order() {
    let record = StabilizationRecord::GyroSamples(stab::gyro(1_000_000, 3));
    assert_eq!(
        body_of(&record),
        concat!(
            r#"{"k":"gyro_samples","count":3,"ts":[1000000,3500000,6000000],"#,
            r#""x":[0.0,0.125,0.25],"y":[-0.5,-0.5,-0.5],"z":[0.0625,0.0625,0.0625]}"#,
        )
    );
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    let StabilizationRecord::GyroSamples(back) = back else {
        panic!("прочитан другой вид");
    };
    let times: Vec<i64> = back.samples().map(|sample| sample.t_ns).collect();
    assert_eq!(times, vec![1_000_000, 3_500_000, 6_000_000]);
    assert_eq!(StabilizationRecord::GyroSamples(back), record);
}

#[test]
fn gyro_samples_full_record_holds_exactly_the_capacity_and_one_more_is_an_error() {
    let full = stab::gyro(0, GYRO_SAMPLES_PER_RECORD);
    assert_eq!(full.len(), 32);
    let over: Vec<GyroSample> = (0..=GYRO_SAMPLES_PER_RECORD as i64)
        .map(|t_ns| GyroSample {
            t_ns,
            x: 0.0,
            y: 0.0,
            z: 0.0,
        })
        .collect();
    let error = GyroSamplesRecord::from_samples(&over).unwrap_err();
    assert!(
        matches!(error, StabRecordError::GyroSamples(exceeded) if exceeded.requested == 33 && exceeded.capacity == 32)
    );
    // Пустая пачка допустима как значение и читается обратно пустой.
    let empty = GyroSamplesRecord::from_samples(&[]).unwrap();
    assert!(empty.is_empty());
    let text = body_of(&StabilizationRecord::GyroSamples(empty));
    assert_eq!(text, r#"{"k":"gyro_samples","count":0,"ts":[],"x":[],"y":[],"z":[]}"#);
}

#[test]
fn gyro_samples_with_inconsistent_lengths_do_not_read() {
    let wrong_n = r#"{"t":1,"k":"gyro_samples","count":3,"ts":[1,2],"x":[0.0,0.0],"y":[0.0,0.0],"z":[0.0,0.0]}"#;
    assert!(
        StabilizationRecord::parse_line(wrong_n).is_err(),
        "count не сходится с массивами"
    );
    let ragged = r#"{"t":1,"k":"gyro_samples","count":2,"ts":[1,2],"x":[0.0],"y":[0.0,0.0],"z":[0.0,0.0]}"#;
    assert!(StabilizationRecord::parse_line(ragged).is_err(), "массивы разной длины");
    let too_many = format!(
        r#"{{"t":1,"k":"gyro_samples","count":33,"ts":[{ts}],"x":[{zs}],"y":[{zs}],"z":[{zs}]}}"#,
        ts = vec!["1"; 33].join(","),
        zs = vec!["0.0"; 33].join(",")
    );
    assert!(
        StabilizationRecord::parse_line(&too_many).is_err(),
        "33 отсчёта — больше ёмкости"
    );
}

#[test]
fn stab_control_line_is_exact() {
    let record = StabilizationRecord::StabControl(stab::control(77));
    assert_eq!(
        body_of(&record),
        r#"{"k":"stab_control","instance":2,"op":"orientation_freeze","orientation":"portrait90","before_frame_id":77}"#
    );
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record);
    let mut reset = stab::control(1);
    reset.op = frame_journal::record::StabControlOp::Reset;
    reset.orientation = None;
    assert_eq!(
        body_of(&StabilizationRecord::StabControl(reset)),
        r#"{"k":"stab_control","instance":2,"op":"reset","before_frame_id":1}"#
    );
}

#[test]
fn stab_grid_line_is_exact_and_reads_back() {
    let record = StabilizationRecord::StabGrid(stab::grid(5, 2, 2));
    assert_eq!(
        body_of(&record),
        r#"{"k":"stab_grid","instance":2,"frame_id":5,"seq":105,"sensor_ns":5000000,"cols":2,"rows":2,"uv":[0.0,0.5,1.0,1.5,2.0,2.5,3.0,3.5]}"#
    );
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record);
}

#[test]
fn stab_grid_at_the_default_17x17_fits_and_larger_is_an_explicit_error() {
    let default_grid = stab::grid(1, 17, 17);
    assert_eq!(default_grid.uv().len(), STAB_GRID_NODE_CAPACITY * 2);
    let record = StabilizationRecord::StabGrid(default_grid);
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    assert_eq!(back, record, "полная сетка 17×17 читается обратно целиком");

    let too_large = vec![0.0f32; 18 * 17 * 2];
    let error = StabGridRecord::new(1, 1, 1, 1, 18, 17, &too_large).unwrap_err();
    assert!(
        matches!(
            error,
            StabRecordError::GridTooLarge {
                columns: 18,
                rows: 17,
                capacity_nodes: 289
            }
        ),
        "{error:?}"
    );
    let wrong_count = vec![0.0f32; 7];
    assert!(matches!(
        StabGridRecord::new(1, 1, 1, 1, 2, 2, &wrong_count).unwrap_err(),
        StabRecordError::GridShape {
            expected: 8,
            actual: 7,
            ..
        }
    ));
    assert!(matches!(
        StabGridRecord::new(1, 1, 1, 1, 0, 3, &[]).unwrap_err(),
        StabRecordError::GridShape { .. }
    ));
    // Чтение строки с лишними значениями тоже отказывает, а не обрезает.
    let bad_line =
        r#"{"t":1,"k":"stab_grid","instance":1,"frame_id":1,"seq":1,"sensor_ns":1,"cols":2,"rows":2,"uv":[0.0,0.0]}"#;
    assert!(StabilizationRecord::parse_line(bad_line).is_err());
}

#[test]
fn stab_config_nests_the_spec_object_as_json_not_as_a_string() {
    let record = stab::config();
    let text = serde_json::to_string(&record).unwrap();
    assert_eq!(
        text,
        concat!(
            r#"{"instance":2,"reason":"created","algorithm_version":7,"mode":"standard","look_ahead_frames":4,"#,
            r#""latency_budget_ns":66000000,"#,
            r#""spec":{"grid":{"cols":17,"rows":17},"look_ahead_frames":4,"note":"line\nbreak"}}"#,
        )
    );
    assert!(
        !text.contains('\n'),
        "строка журнала одна, перенос внутри значения экранирован"
    );
    let back: StabConfigRecord = serde_json::from_str(&text).unwrap();
    assert_eq!(back, record);
    assert_eq!(serde_json::to_string(&back).unwrap(), text);
    assert_eq!(back.spec.as_value()["grid"]["cols"], 17, "объект читается как объект");
}

#[test]
fn stab_spec_rejects_anything_but_an_object_and_builds_from_a_serializable() {
    for garbage in [json!(null), json!(42), json!("{\"a\":1}"), json!([1, 2])] {
        assert_eq!(
            StabSpecJson::from_value(garbage.clone()).unwrap_err(),
            StabRecordError::SpecNotObject,
            "{garbage}"
        );
    }
    #[derive(serde::Serialize)]
    struct Settings {
        window: u32,
        gain: f64,
    }
    let spec = StabSpecJson::from_serializable(&Settings { window: 5, gain: 0.5 }).unwrap();
    assert_eq!(spec.as_value(), &json!({"window": 5, "gain": 0.5}));
    assert_eq!(
        StabSpecJson::from_serializable(&5u32).unwrap_err(),
        StabRecordError::SpecNotObject
    );
    // Мусор вместо объекта не проходит и при чтении строки журнала.
    assert!(serde_json::from_str::<StabSpecJson>("\"oops\"").is_err());
}

#[test]
fn memory_and_camera_id_have_explicit_capacity_errors() {
    let words = vec![0.5f64; STAB_MEMORY_WORDS];
    assert_eq!(StabMemory::new(2, &words).unwrap().w.len(), 32);
    let too_many = vec![0.5f64; STAB_MEMORY_WORDS + 1];
    assert!(matches!(
        StabMemory::new(2, &too_many).unwrap_err(),
        StabRecordError::MemoryWords(exceeded) if exceeded.requested == 33
    ));
    assert!(
        StabStreamKey::new("1234567890123456", 1).is_ok(),
        "16 байт — ровно ёмкость"
    );
    assert!(matches!(
        StabStreamKey::new("12345678901234567", 1).unwrap_err(),
        StabRecordError::CameraId(_)
    ));
    let bounded: BoundedSeq<f64, 2> = serde_json::from_str("[1.0,2.0]").unwrap();
    assert_eq!(bounded.as_slice(), &[1.0, 2.0]);
    assert!(serde_json::from_str::<BoundedSeq<f64, 2>>("[1.0,2.0,3.0]").is_err());
}

/// Числа крайних значений читаются теми же битами: `f64` через строку и обратно.
#[test]
fn extreme_f64_values_round_trip_bit_for_bit() {
    let extremes = [
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        5e-324, // наименьшее ненормализованное
        -0.0,
        0.1 + 0.2,
        std::f64::consts::PI,
        1.0e-300,
        123_456_789.123_456_78,
        2.0f64.powi(-1022) * 1.999_999_999_999_999_8,
    ];
    for expected in extremes {
        let mut input = stab::input(1);
        input.geometry.as_mut().unwrap().focal_px = expected;
        let record = StabilizationRecord::StabInput(input);
        let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
        let StabilizationRecord::StabInput(back) = back else {
            panic!("прочитан другой вид");
        };
        assert_eq!(
            back.geometry.unwrap().focal_px.to_bits(),
            expected.to_bits(),
            "{expected:e}"
        );
    }
    // Тот же вход через производный `Deserialize` перечисления (буферизующий путь с тегом).
    let record = StabilizationRecord::StabInput(StabInputRecord {
        geometry: Some(frame_journal::record::StabGeometry {
            focal_px: f64::MIN_POSITIVE,
            ..stab::input(1).geometry.unwrap()
        }),
        ..stab::input(1)
    });
    let back: StabilizationRecord = serde_json::from_str(&body_of(&record)).unwrap();
    assert_eq!(back, record);
}

/// Случайные биты `f32` (включая ненормализованные и крайние экспоненты) переживают строку и обратно.
#[test]
fn random_f32_bit_patterns_round_trip_through_both_read_paths() {
    // Детерминированный генератор (LCG): тест воспроизводим.
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 32) as u32
    };
    let mut checked = 0;
    let mut patterns = vec![0u32, 0x8000_0000, 1, 0x007F_FFFF, 0x0080_0000, 0x7F7F_FFFF, 0xFF7F_FFFF];
    patterns.extend((0..4000).map(|_| next()));
    for bits in patterns {
        let value = f32::from_bits(bits);
        if !value.is_finite() {
            continue;
        }
        let mut input = stab::input(1);
        input.gravity = Some(frame_journal::record::StabGravity {
            t_ns: 1,
            x: value,
            y: value,
            z: value,
        });
        let record = StabilizationRecord::StabInput(input);
        let text = line_of(&record);
        let (_, direct) = StabilizationRecord::parse_line(&text).unwrap();
        let StabilizationRecord::StabInput(direct) = direct else {
            panic!("прочитан другой вид");
        };
        assert_eq!(direct.gravity.unwrap().x.to_bits(), bits, "прямой путь, {value:e}");
        let buffered: StabilizationRecord = serde_json::from_str(&text).unwrap();
        let StabilizationRecord::StabInput(buffered) = buffered else {
            panic!("прочитан другой вид");
        };
        assert_eq!(buffered.gravity.unwrap().x.to_bits(), bits, "путь через тег, {value:e}");
        checked += 1;
    }
    assert!(checked > 3900);
}

/// Нечисло никогда не попадает в JSON токеном `NaN`/`Infinity`: на его месте `null`, а запись остаётся читаемой.
#[test]
fn non_finite_numbers_are_written_as_null_and_read_back_as_not_a_number() {
    let mut frame = stab::frame(3);
    frame.correction = [f64::NAN, 0.5, f64::INFINITY];
    frame.auto_zoom = f64::NEG_INFINITY;
    frame.horizon.camera_roll_rad = Some(f64::NAN);
    let record = StabilizationRecord::StabFrame(frame);
    let text = line_of(&record);
    assert!(
        !text.contains("NaN") && !text.contains("nf"),
        "в JSON нет токенов нечисла: {text}"
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["correction"], json!([null, 0.5, null]));
    assert_eq!(value["auto_zoom"], json!(null));
    assert_eq!(value["horizon"]["camera_roll_rad"], json!(null));
    assert_eq!(value["crop_scale"], 1.2, "соседние конечные числа не тронуты");

    let (_, back) = StabilizationRecord::parse_line(&text).unwrap();
    let StabilizationRecord::StabFrame(back) = back else {
        panic!("прочитан другой вид");
    };
    assert!(back.correction[0].is_nan() && back.correction[2].is_nan());
    assert_eq!(back.correction[1], 0.5);
    assert!(back.auto_zoom.is_nan());
    assert_eq!(
        back.horizon.camera_roll_rad, None,
        "нечисло в необязательном поле — «нет значения»"
    );
}

#[test]
fn non_finite_gyro_and_grid_values_keep_their_position() {
    let samples = [
        GyroSample {
            t_ns: 1,
            x: f32::NAN,
            y: 0.0,
            z: 0.0,
        },
        GyroSample {
            t_ns: 2,
            x: 1.0,
            y: f32::INFINITY,
            z: 0.0,
        },
    ];
    let record = StabilizationRecord::GyroSamples(GyroSamplesRecord::from_samples(&samples).unwrap());
    let text = body_of(&record);
    assert_eq!(
        text,
        r#"{"k":"gyro_samples","count":2,"ts":[1,2],"x":[null,1.0],"y":[0.0,null],"z":[0.0,0.0]}"#
    );
    let (_, back) = StabilizationRecord::parse_line(&line_of(&record)).unwrap();
    let StabilizationRecord::GyroSamples(back) = back else {
        panic!("прочитан другой вид");
    };
    let read: Vec<GyroSample> = back.samples().collect();
    assert!(
        read[0].x.is_nan() && read[1].y.is_nan(),
        "нечисло осталось на своём месте"
    );
    assert_eq!(read[1].x, 1.0);
    assert_eq!(read[0].t_ns, 1);
}

#[test]
fn other_kinds_are_not_stabilization_records() {
    let base = r#"{"t":1,"k":"camera_frame","seq":1,"sensor_ns":1,"meta":"missing"}"#;
    assert!(matches!(
        StabilizationRecord::parse_line(base).unwrap_err(),
        frame_journal::record::ParseLineError::NotStabilization(kind) if kind == "camera_frame"
    ));
    assert!(StabilizationRecord::parse_line("not json").is_err());
    assert!(
        StabilizationRecord::parse_line(r#"{"k":"stab_control"}"#).is_err(),
        "нет метки t"
    );
}

/// Ключ `n` в строке журнала с схемы 3 — сквозной номер записи, а не число отсчётов: запись читается и с номером
/// (схема 3), и в прежнем виде, где `n` был числом отсчётов (схемы 1–2); число отсчётов тогда следует из массивов.
#[test]
fn gyro_samples_read_with_the_ordinal_or_the_old_count_in_n() {
    let with_ordinal =
        r#"{"t":1,"n":987654321,"k":"gyro_samples","count":2,"ts":[1,2],"x":[0.0,0.5],"y":[0.0,0.0],"z":[0.0,0.0]}"#;
    let (_, record) = StabilizationRecord::parse_line(with_ordinal).unwrap();
    let StabilizationRecord::GyroSamples(batch) = record else {
        panic!("ждали gyro_samples");
    };
    assert_eq!(batch.len(), 2, "порядковый номер не принят за число отсчётов");

    let old_form = r#"{"t":1,"k":"gyro_samples","n":2,"ts":[1,2],"x":[0.0,0.5],"y":[0.0,0.0],"z":[0.0,0.0]}"#;
    let (_, record) = StabilizationRecord::parse_line(old_form).unwrap();
    let StabilizationRecord::GyroSamples(old_batch) = record else {
        panic!("ждали gyro_samples");
    };
    assert_eq!(
        old_batch.samples().collect::<Vec<_>>(),
        batch.samples().collect::<Vec<_>>()
    );
}
