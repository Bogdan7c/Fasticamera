//! Интеграционные тесты живой ориентации: поворот телефона до записи не пересобирает стабилизатор,
//! «верх» ролика переезжает плавно, а нажатие «Запись» замораживает его для всего файла.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings, VideoFps,
};
use video_stabilization::{
    OrientationUpdate, StabilizationLatencyBudgets, StabilizedFrame, StabilizerConfig, StabilizerConfigSpec,
    StabilizerOutput, UP_TRANSITION_DURATION, VideoOrientationHint, VideoStabilizer, look_ahead_frames,
};

use common::{FRAME_DT_NS, HandheldShot, frame_rotation_in_buffer_rad, main_camera_geometry, synthesize_gyro};

/// Телефон стоит в портретном хвате: «вверх» — это ось `+y` устройства.
const PORTRAIT_UP_IN_DEVICE: [f64; 3] = [0.0, 1.0, 0.0];

/// Глубина очереди `Horizon` при `60 к/с` и бюджетах по умолчанию (`133 мс` — `8` кадров).
fn default_horizon_depth() -> usize {
    look_ahead_frames(
        StabilizationMode::Horizon,
        VideoFps::Fps60,
        StabilizationLatencyBudgets::DEFAULT,
    )
}

fn portrait_horizon_lock(shot: &HandheldShot<'_>) -> VideoStabilizer {
    let mut stabilizer = VideoStabilizer::new(
        StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: StabilizationMode::Horizon,
                sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
                pan_response: PanResponseCurve::AdaptiveRelease,
            },
            horizon_behavior: HorizonBehavior::Full360Lock,
            look_ahead_frames: default_horizon_depth(),
            orientation_hint: VideoOrientationHint::Portrait90,
            ..StabilizerConfigSpec::default()
        })
        .expect("portrait horizon cfg"),
    );
    stabilizer.ingest_gyro_samples(shot.gyro);
    stabilizer
}

/// Подаёт кадр и возвращает готовый кадр, если очередь его выдала.
fn push(stabilizer: &mut VideoStabilizer, shot: &HandheldShot<'_>, frame_id: u64) -> Option<StabilizedFrame> {
    match stabilizer.push_frame(shot.input(frame_id), Some(shot.gravity(frame_id))) {
        StabilizerOutput::Ready(frame) => Some(frame),
        StabilizerOutput::Buffering { .. } => None,
        other => panic!("неожиданный результат стабилизатора: {other:?}"),
    }
}

#[test]
fn live_orientation_change_moves_up_smoothly_without_rebuilding_the_stabilizer() {
    let gyro = synthesize_gyro(3_000_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(1920, 1080),
        initial_up_in_device: PORTRAIT_UP_IN_DEVICE,
    };
    let mut stabilizer = portrait_horizon_lock(&shot);
    let depth = default_horizon_depth() as u64;

    let mut rotation_in_buffer = Vec::new();
    for frame_id in 0..150_u64 {
        if frame_id == 60 {
            // Система сообщила новую ориентацию (в жизни — после поворота телефона): пересборки нет.
            assert_eq!(
                stabilizer.set_live_orientation(VideoOrientationHint::Landscape0),
                OrientationUpdate::TransitionStarted
            );
            assert_eq!(stabilizer.orientation(), VideoOrientationHint::Landscape0);
            assert_eq!(stabilizer.config().orientation_hint(), VideoOrientationHint::Landscape0);
        }
        let ready = push(&mut stabilizer, &shot, frame_id);
        // Очередь look-ahead не сбрасывалась: после начального накопления кадр выходит на каждый вход.
        assert_eq!(
            ready.is_some(),
            frame_id >= depth,
            "кадр {frame_id}: очередь не должна перезапускаться"
        );
        if let Some(frame) = ready {
            let in_buffer = frame_rotation_in_buffer_rad(&frame.warp_grid);
            assert!(
                (frame.horizon.preview_counter_rotation_rad() - in_buffer).abs() < 0.2_f64.to_radians(),
                "кадр {}: отчёт и геометрия расходятся",
                frame.frame_id
            );
            rotation_in_buffer.push(in_buffer.to_degrees());
        }
    }

    let before = rotation_in_buffer[40];
    let after = *rotation_in_buffer.last().expect("кадры есть");
    assert!(
        before.abs() < 0.3,
        "в портрете с портретным «верхом» кадр не повёрнут: {before:.2}°"
    );
    assert!(
        (after.abs() - 90.0).abs() < 0.3,
        "после переезда «верх» повернулся на 90°: {after:.2}°"
    );

    // Плавность: самый быстрый шаг smoothstep за кадр — 1.5 · 90° · (кадр / длительность переезда).
    let fastest_step = 1.5 * 90.0 * (FRAME_DT_NS as f64 / UP_TRANSITION_DURATION.as_nanos() as f64);
    let largest_step = rotation_in_buffer
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .fold(0.0, f64::max);
    assert!(
        largest_step <= fastest_step + 0.1,
        "«верх» прыгнул на {largest_step:.2}° за кадр (допустимо {fastest_step:.2}°)"
    );
    let moving_frames = rotation_in_buffer
        .windows(2)
        .filter(|pair| (pair[1] - pair[0]).abs() > 0.05)
        .count();
    let expected_frames = (UP_TRANSITION_DURATION.as_nanos() as i64 / FRAME_DT_NS) as usize;
    assert!(
        moving_frames.abs_diff(expected_frames) <= 2,
        "переезд занял {moving_frames} кадров вместо ~{expected_frames}"
    );
}

#[test]
fn freeze_for_recording_pins_up_for_every_frame_emitted_after_it() {
    let gyro = synthesize_gyro(3_000_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(1920, 1080),
        initial_up_in_device: PORTRAIT_UP_IN_DEVICE,
    };
    let mut stabilizer = portrait_horizon_lock(&shot);

    let mut recorded = Vec::new();
    for frame_id in 0..140_u64 {
        if frame_id == 60 {
            stabilizer.set_live_orientation(VideoOrientationHint::Landscape0);
        }
        if frame_id == 66 {
            // «Запись» нажата посреди переезда: файл целиком пишется с альбомным «верхом».
            stabilizer.freeze_orientation_for_recording(VideoOrientationHint::Landscape0);
            assert!(stabilizer.is_orientation_frozen());
        }
        if frame_id == 90 {
            // Телефон повернули во время записи: «верх» файла не меняется.
            assert_eq!(
                stabilizer.set_live_orientation(VideoOrientationHint::Portrait90),
                OrientationUpdate::IgnoredWhileFrozen
            );
            assert_eq!(stabilizer.orientation(), VideoOrientationHint::Landscape0);
        }
        let ready = push(&mut stabilizer, &shot, frame_id);
        if let (Some(frame), true) = (ready, frame_id >= 66) {
            recorded.push(frame_rotation_in_buffer_rad(&frame.warp_grid).to_degrees());
        }
    }
    assert!(recorded.len() > 60);
    let first = recorded[0];
    assert!(
        (first.abs() - 90.0).abs() < 0.3,
        "первый кадр записи уже с «верхом» файла: {first:.2}°"
    );
    for (index, rotation) in recorded.iter().enumerate() {
        assert!(
            (rotation - first).abs() < 0.05,
            "кадр записи {index}: «верх» файла изменился ({rotation:.2}° против {first:.2}°)"
        );
    }

    // После остановки записи ориентация снова следует за телефоном.
    stabilizer.release_orientation_after_recording();
    assert_eq!(
        stabilizer.set_live_orientation(VideoOrientationHint::Portrait90),
        OrientationUpdate::TransitionStarted
    );
    // Сброс истории (новая сессия) ориентацию не теряет.
    stabilizer.reset();
    assert_eq!(stabilizer.orientation(), VideoOrientationHint::Portrait90);
}
