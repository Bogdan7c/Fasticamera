//! Поле обработки против живого стабилизатора (сессия `11a`, пакет `P1`): окно стабилизатора не выходит за
//! поле режима даже на сильной тряске, а на обычной ходьбе/беге кадры те же, что при обработке всего сенсора.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_motion::OpticalStabilization;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    FramingPolicy, HorizonLevelingCropPolicy, ProcessingFieldRequest, StabilizedFrame, StabilizerConfig,
    StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

use common::{HandheldShot, full_4_3_rect, main_camera_geometry, synthesize_gyro};

const FILE_4K: PixelSize = PixelSize::new(3840, 2160);
/// Запас у края сенсора по умолчанию, пиксели (`StabilizerConfigSpec::default`).
const SAFETY_MARGIN_PX: f32 = 2.0;

fn config(mode: StabilizationMode, behavior: HorizonBehavior) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response: PanResponseCurve::AdaptiveRelease,
        },
        horizon_behavior: behavior,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: 8,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

fn field_rect(mode: StabilizationMode, behavior: HorizonBehavior) -> PixelRect {
    ProcessingFieldRequest {
        mode,
        horizon_behavior: behavior,
        leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        framing: FramingPolicy::FullFieldOfView,
    }
    .resolve(full_4_3_rect().size, FILE_4K)
    .expect("поле")
    .centered_rect_in(full_4_3_rect())
}

/// Записывает съёмку со стабилизатором, которому разрешено ходить только по `active` (`None` — по всему сенсору).
fn record(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    active: Option<PixelRect>,
    frames: u64,
) -> Vec<StabilizedFrame> {
    let mut stabilizer = VideoStabilizer::new(config);
    stabilizer.set_active_source_rect(active);
    stabilizer.ingest_gyro_samples(shot.gyro);
    let mut ready = Vec::new();
    let mut collect = |output: StabilizerOutput| match output {
        StabilizerOutput::Ready(frame) => ready.push(frame),
        StabilizerOutput::Buffering { .. } => {}
        other => panic!("неожиданный результат стабилизатора: {other:?}"),
    };
    for frame_id in 0..frames {
        collect(stabilizer.push_frame(shot.input(frame_id), Some(shot.gravity(frame_id))));
    }
    stabilizer.flush().into_iter().for_each(&mut collect);
    ready
}

/// Шатание по двум осям: амплитуда `amplitude_deg`, частота `freq_hz`.
fn shake_gyro(amplitude_deg: f64, freq_hz: f64) -> Vec<shell_contract::motion::GyroSample> {
    let rate = std::f64::consts::TAU * freq_hz;
    let amplitude = amplitude_deg.to_radians();
    synthesize_gyro(3_500_000_000, |t_s| {
        [
            amplitude * rate * (rate * t_s).cos(),
            0.8 * amplitude * rate * (1.3 * rate * t_s).cos(),
            0.0,
        ]
    })
}

fn shot(gyro: &[shell_contract::motion::GyroSample]) -> HandheldShot<'_> {
    HandheldShot {
        gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: FILE_4K,
        initial_up_in_device: [1.0, 0.0, 0.0],
    }
}

/// Все узлы сетки кадра лежат внутри прямоугольника `rect` (с запасом `SAFETY_MARGIN_PX`).
fn grid_inside(frame: &StabilizedFrame, rect: PixelRect) -> bool {
    let valid = full_4_3_rect();
    let (width, height) = (f64::from(valid.size.width), f64::from(valid.size.height));
    let (left, right) = (
        f64::from(rect.left) + f64::from(SAFETY_MARGIN_PX),
        f64::from(rect.left + rect.size.width) - f64::from(SAFETY_MARGIN_PX),
    );
    let (top, bottom) = (
        f64::from(rect.top) + f64::from(SAFETY_MARGIN_PX),
        f64::from(rect.top + rect.size.height) - f64::from(SAFETY_MARGIN_PX),
    );
    frame.warp_grid.sensor_uv().iter().all(|uv| {
        let (x, y) = (f64::from(uv[0]) * width, f64::from(uv[1]) * height);
        x >= left - 1e-3 && x <= right + 1e-3 && y >= top - 1e-3 && y <= bottom + 1e-3
    })
}

/// Сильная ручная тряска (амплитуда, частота): Standard — `3°` на `8` Гц, Action — `5°` на `8` Гц. Это дрожь рук
/// и бег; поле режима обязано хватать без единого упора в край. (Медленные движения до `~4` Гц фильтр
/// стабилизации считает намеренными и не гасит, поэтому им поле не нужно.)
fn ordinary_motion(mode: StabilizationMode) -> (f64, f64) {
    match mode {
        StabilizationMode::Standard => (3.0, 8.0),
        _ => (5.0, 8.0),
    }
}

#[test]
fn violent_shake_never_takes_the_window_out_of_the_mode_field() {
    for mode in [StabilizationMode::Standard, StabilizationMode::Action] {
        let field = field_rect(mode, HorizonBehavior::Disabled);
        let gyro = shake_gyro(12.0, 4.0);
        let shot = shot(&gyro);
        let frames = record(&shot, config(mode, HorizonBehavior::Disabled), Some(field), 180);
        assert!(frames.len() > 150, "стабилизатор выдал кадры: {}", frames.len());
        let clamped = frames
            .iter()
            .filter(|frame| frame.warp_grid.is_boundary_clamped())
            .count();
        assert!(
            clamped > 20,
            "{mode:?}: сценарий обязан бить в край поля, упёрлось кадров: {clamped}"
        );
        for (index, frame) in frames.iter().enumerate() {
            assert!(
                grid_inside(frame, field),
                "{mode:?}: кадр {index}: окно вышло из поля {field:?} (чёрные края)"
            );
            assert!(frame.warp_grid.all_vertices_within_unit_bounds());
        }
    }
}

#[test]
fn ordinary_handheld_motion_gives_the_same_frames_as_processing_the_whole_sensor() {
    for mode in [StabilizationMode::Standard, StabilizationMode::Action] {
        let field = field_rect(mode, HorizonBehavior::Disabled);
        let (amplitude_deg, freq_hz) = ordinary_motion(mode);
        let gyro = shake_gyro(amplitude_deg, freq_hz);
        let shot = shot(&gyro);
        let limited = record(&shot, config(mode, HorizonBehavior::Disabled), Some(field), 180);
        let whole = record(&shot, config(mode, HorizonBehavior::Disabled), None, 180);
        assert_eq!(limited.len(), whole.len());
        let clamped = limited
            .iter()
            .filter(|frame| frame.warp_grid.is_boundary_clamped())
            .count();
        assert_eq!(
            clamped, 0,
            "{mode:?}: на обычной тряске поле не должно упираться ({clamped} кадров)"
        );
        for (index, (a, b)) in limited.iter().zip(&whole).enumerate() {
            assert_eq!(
                a.warp_grid.sensor_uv(),
                b.warp_grid.sensor_uv(),
                "{mode:?}: кадр {index}: сужение поля изменило стабилизацию"
            );
        }
    }
}

#[test]
fn narrowing_the_field_keeps_crop_scale_and_the_window_size() {
    // Окно (кроп) считается от полезной области: при поле уже сенсора размер окна тот же, что при всём сенсоре.
    for (mode, behavior) in [
        (StabilizationMode::Standard, HorizonBehavior::Disabled),
        (StabilizationMode::Action, HorizonBehavior::Disabled),
        (StabilizationMode::Horizon, HorizonBehavior::Full360Lock),
    ] {
        let field = field_rect(mode, behavior);
        let gyro = shake_gyro(0.2, 1.0);
        let shot = shot(&gyro);
        let narrow = record(&shot, config(mode, behavior), Some(field), 60);
        let whole = record(&shot, config(mode, behavior), None, 60);
        assert!(!narrow.is_empty() && narrow.len() == whole.len());
        for (a, b) in narrow.iter().zip(&whole) {
            assert!(
                (a.warp_grid.effective_crop_scale() - b.warp_grid.effective_crop_scale()).abs() < 1e-6,
                "{mode:?}: кроп окна изменился от сужения поля"
            );
        }
    }
}

#[test]
fn beyond_the_sensor_horizontal_limit_the_narrow_field_changes_nothing_in_the_frames_that_matter() {
    // Standard, дрожь `5°` на `8` Гц: она уже упирается в ширину сенсора (4096 px) и без сужения поля —
    // 160+ кадров с упором. Раз ширина поля та же, сужение по высоте не меняет ни одного кадра: вертикальный
    // запас старого поля (4096×3072) в этом режиме никто не использовал.
    let mode = StabilizationMode::Standard;
    let field = field_rect(mode, HorizonBehavior::Disabled);
    let gyro = shake_gyro(5.0, 8.0);
    let shot = shot(&gyro);
    let limited = record(&shot, config(mode, HorizonBehavior::Disabled), Some(field), 180);
    let whole = record(&shot, config(mode, HorizonBehavior::Disabled), None, 180);
    let clamped_whole = whole
        .iter()
        .filter(|frame| frame.warp_grid.is_boundary_clamped())
        .count();
    assert!(
        clamped_whole > 100,
        "сценарий обязан упираться и без сужения: {clamped_whole}"
    );
    assert!(
        limited
            .iter()
            .zip(&whole)
            .all(|(a, b)| a.warp_grid.sensor_uv() == b.warp_grid.sensor_uv())
    );
}
