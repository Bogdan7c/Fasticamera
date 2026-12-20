//! Образцы записей слоя `stabilization` для интеграционных тестов (только публичный API crate-а).

use frame_journal::record::{
    CameraOisMode, GravityGate, GyroCoverage, GyroSample, GyroSamplesRecord, OisGeometry, StabCameraState,
    StabConfigReason, StabConfigRecord, StabControlOp, StabControlRecord, StabFrameRecord, StabGeometry,
    StabGeometrySource, StabGravity, StabGridRecord, StabGridSource, StabHorizon, StabHorizonBehavior,
    StabHorizonReference, StabIngest, StabInputRecord, StabLensFacing, StabLookAhead, StabMemory, StabMode,
    StabOrientation, StabOutcome, StabPushReport, StabSpecJson, StabStreamKey, StabTiming, StabilizationRecord,
    TimingFallback,
};

/// Запись `stab_input` кадра `frame_id`: числа различимы по кадру.
pub fn input(frame_id: u64) -> StabInputRecord {
    StabInputRecord {
        instance: 2,
        frame_id,
        seq: 100 + frame_id,
        sensor_ns: 1_000_000 * frame_id as i64,
        ingest: StabIngest::Pushed,
        stream: StabStreamKey::new("0", 3).unwrap(),
        timing: StabTiming {
            exposure_start_ns: 999_000,
            exposure_ns: 8_000_000,
            readout_skew_ns: 12_000_000,
            rows: 3000,
            fallback: TimingFallback::None,
        },
        geometry: Some(StabGeometry {
            focal_px: 2840.5,
            principal: [2016.0, 1512.0],
            gyro_axes: [0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            ois: OisGeometry::Absent,
            clock_offset_ns: 3_000_000,
            source: Some(StabGeometrySource::Profile),
        }),
        valid_area: [0, 0, 4032, 3024],
        output_extent: [3840, 2160],
        user_zoom_crop: None,
        source_rect: Some([8, 6, 4016, 3012]),
        lens_facing: Some(StabLensFacing::Back),
        gravity: Some(StabGravity {
            t_ns: 990_000,
            x: 0.25,
            y: 9.75,
            z: -0.5,
        }),
        gyro_hwm_ns: Some(1_001_000),
        push: Some(StabPushReport {
            coverage: GyroCoverage::Ok,
            gap_from_ns: None,
            gap_to_ns: None,
            window_from_ns: 990_000,
            window_to_ns: 1_010_000,
            samples: 8,
            first_ns: Some(991_000),
            last_ns: Some(1_009_000),
            max_spacing_ns: Some(2_500_000),
            step_rotation: [0.001, -0.002, 0.0005],
            step_dt_ns: 16_666_666,
            gravity_gate: GravityGate::Used,
            gravity_age_ns: Some(10_000),
        }),
        camera: StabCameraState {
            ois_mode: Some(CameraOisMode::Off),
            focal_length_mm: Some(6.9),
        },
        memory: StabMemory::new(1, &[0.5, -0.25, 1.0e-9]).unwrap(),
    }
}

/// Запись `stab_frame` выходного кадра `frame_id`.
pub fn frame(frame_id: u64) -> StabFrameRecord {
    StabFrameRecord {
        instance: 2,
        frame_id,
        seq: 100 + frame_id,
        sensor_ns: 1_000_000 * frame_id as i64,
        mode: StabMode::Action,
        outcome: StabOutcome::Ready,
        reason: None,
        gap_from_ns: None,
        gap_to_ns: None,
        correction: [0.01, -0.02, 0.003],
        auto_zoom: 1.05,
        crop_scale: 1.2,
        clamped: false,
        grid_boundary_flag: false,
        grid_source: StabGridSource::Solved,
        edge_margin_px: 14.5,
        limiter: [0.5, -0.5, 0.0],
        look_ahead: StabLookAhead {
            future_frames: 8,
            future_span_ns: 133_000_000,
            past_span_ns: 600_000_000,
            half_width_ns: 200_000_000,
            narrowing: 0.75,
        },
        horizon: StabHorizon {
            behavior: StabHorizonBehavior::Leveling,
            reference: StabHorizonReference::Gravity,
            camera_roll_rad: Some(0.1),
            applied_roll_rad: 0.1,
            leveling_roll_rad: 0.08,
            file_tilt_rad: 0.0,
            at_limit: false,
            residual_roll_rad: None,
        },
        angular_speed_rad_s: 0.4,
        grid_shift_max_px: 6.25,
    }
}

/// Пачка из `count` отсчётов гироскопа с шагом 2,5 мс.
pub fn gyro(first_ns: i64, count: usize) -> GyroSamplesRecord {
    let samples: Vec<GyroSample> = (0..count)
        .map(|index| GyroSample {
            t_ns: first_ns + 2_500_000 * index as i64,
            x: 0.125 * index as f32,
            y: -0.5,
            z: 0.0625,
        })
        .collect();
    GyroSamplesRecord::from_samples(&samples).unwrap()
}

pub fn control(before_frame_id: u64) -> StabControlRecord {
    StabControlRecord {
        instance: 2,
        op: StabControlOp::OrientationFreeze,
        orientation: Some(StabOrientation::Portrait90),
        before_frame_id,
    }
}

/// Сетка `columns × rows`: узел `n` получает пару `(n, n + 0.5)`.
pub fn grid(frame_id: u64, columns: u32, rows: u32) -> StabGridRecord {
    let nodes = (columns * rows) as usize;
    let uv: Vec<f32> = (0..nodes).flat_map(|node| [node as f32, node as f32 + 0.5]).collect();
    StabGridRecord::new(
        2,
        frame_id,
        100 + frame_id,
        1_000_000 * frame_id as i64,
        columns,
        rows,
        &uv,
    )
    .unwrap()
}

/// Запись `stab_config` с вложенным объектом настроек.
pub fn config() -> StabConfigRecord {
    StabConfigRecord {
        instance: 2,
        reason: StabConfigReason::Created,
        algorithm_version: 7,
        mode: StabMode::Standard,
        look_ahead_frames: 4,
        latency_budget_ns: 66_000_000,
        spec: StabSpecJson::from_value(serde_json::json!({
            "look_ahead_frames": 4,
            "grid": {"cols": 17, "rows": 17},
            "note": "line\nbreak",
        }))
        .unwrap(),
    }
}

/// Все пять горячих видов (по одному).
pub fn one_of_each_hot(frame_id: u64) -> Vec<StabilizationRecord> {
    vec![
        StabilizationRecord::StabInput(input(frame_id)),
        StabilizationRecord::StabFrame(frame(frame_id)),
        StabilizationRecord::GyroSamples(gyro(1_000_000 * frame_id as i64, 3)),
        StabilizationRecord::StabControl(control(frame_id)),
        StabilizationRecord::StabGrid(grid(frame_id, 2, 2)),
    ]
}
