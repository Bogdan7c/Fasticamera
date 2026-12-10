//! Интеграционные тесты ограничителя границ с памятью на полном конвейере стабилизатора:
//! у предела выравнивания крен не дёргается вместе со сдвигом, а после остановки руки картинка стоит.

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
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::{
    HorizonLevelingCropPolicy, StabilizedFrame, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput,
    VideoStabilizer, device_quat_to_camera,
};

use common::{HandheldShot, assert_zero_black_pixels, integrate_device_pose_at, main_camera_geometry, synthesize_gyro};

/// Глубина окна для `Action`/`Horizon` при `60` кадр/с (бюджет `133 мс`).
const LOOK_AHEAD_FRAMES: usize = 8;

fn config(mode: StabilizationMode, behavior: HorizonBehavior, pan_response: PanResponseCurve) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response,
        },
        horizon_behavior: behavior,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("cfg")
}

fn record(shot: &HandheldShot<'_>, config: StabilizerConfig, frames: u64) -> Vec<StabilizedFrame> {
    let mut stabilizer = VideoStabilizer::new(config);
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

#[test]
fn shake_against_the_sensor_edge_does_not_wobble_the_levelled_horizon() {
    // 4K Leveling, телефон завален на 25° (линейная зона выравнивания): запас сенсора под сдвиг почти
    // съеден креном. Сильная тряска по обеим осям бьёт поправку о край. Раньше у края ужималась вся
    // поправка целиком — вместе с креном, и горизонт в файле качался в такт тряске.
    // Тряска идёт вокруг одной неподвижной оси (обе составляющие в фазе), чтобы сам наклон телефона не дрейфовал.
    let shake_rate = std::f64::consts::TAU * 4.0;
    let amplitude = 10.0_f64.to_radians();
    let gyro = synthesize_gyro(3_500_000_000, |t_s| {
        [
            amplitude * shake_rate * (shake_rate * t_s).cos(),
            0.7 * amplitude * shake_rate * (shake_rate * t_s).cos(),
            0.0,
        ]
    });
    let tilt = 20.0_f64.to_radians();
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [tilt.cos(), tilt.sin(), 0.0],
    };
    let frames = record(
        &shot,
        config(
            StabilizationMode::Horizon,
            HorizonBehavior::Leveling,
            PanResponseCurve::AdaptiveRelease,
        ),
        180,
    );

    let steady = &frames[30..150];
    let clamped_frames = steady
        .iter()
        .filter(|frame| frame.warp_grid.is_boundary_clamped())
        .count();
    assert!(
        clamped_frames > 20,
        "сценарий обязан бить о край сенсора, упёрлось кадров: {clamped_frames}"
    );
    let worst_tilt = steady
        .iter()
        .map(|frame| shot.file_horizon_tilt_deg(frame).abs())
        .fold(0.0, f64::max);
    assert!(
        worst_tilt < 0.5,
        "горизонт у края сенсора обязан оставаться ровным, завал до {worst_tilt:.2}°"
    );
    for frame in &frames {
        assert_zero_black_pixels(&frame.warp_grid, "тряска у края сенсора");
    }
}

#[test]
fn picture_stands_still_after_a_flick_into_the_edge_and_a_stop() {
    // Резкий рывок на 40° по обеим осям за 0.1 с и полная остановка: поправка на рывке упирается в край сенсора,
    // ограничитель набирает смещение и возвращает его, пока картинка ещё движется. После остановки руки
    // картинка обязана стоять: память ограничителя не имеет права «доползать» к центру сама.
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    let gyro = synthesize_gyro(3_500_000_000, |t_s| {
        if (1.0..1.1).contains(&t_s) {
            [flick_rate, flick_rate, 0.0]
        } else {
            [0.0, 0.0, 0.0]
        }
    });
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [1.0, 0.0, 0.0],
    };
    // «Жёсткое удержание» не сужает окно на рывке, поэтому поправка вырастает до половины рывка.
    let frames = record(
        &shot,
        config(
            StabilizationMode::Action,
            HorizonBehavior::Disabled,
            PanResponseCurve::LockedHold,
        ),
        180,
    );
    assert!(
        frames[55..80].iter().any(|frame| frame.warp_grid.is_boundary_clamped()),
        "рывок обязан довести поправку до края сенсора"
    );

    // Направление взгляда центра кадра в мире: поза корпуса, применённая к лучу центра выходного кадра.
    let axes = shot.geometry.gyro_axes();
    let (focal, principal) = (shot.geometry.focal_px(), shot.geometry.principal_point());
    let view_direction = |frame: &StabilizedFrame| {
        let pose = device_quat_to_camera(integrate_device_pose_at(&gyro, shot.center_ns(frame.frame_id)), axes);
        let px = frame.warp_grid.map_output_uv_to_buffer_px(0.5, 0.5);
        let ray = pose.rotate_vec([(px.x - principal.x) / focal, (px.y - principal.y) / focal, 1.0]);
        let length = (ray[0] * ray[0] + ray[1] * ray[1] + ray[2] * ray[2]).sqrt();
        [ray[0] / length, ray[1] / length, ray[2] / length]
    };
    // Рука остановилась на 1.1 с (кадр 66); окно фильтра 133 мс = 8 кадров; с кадра 80 картинка стоит.
    let after_stop: Vec<[f64; 3]> = frames[80..170].iter().map(view_direction).collect();
    let largest_step_deg = after_stop
        .windows(2)
        .map(|pair| {
            let dot = pair[0][0] * pair[1][0] + pair[0][1] * pair[1][1] + pair[0][2] * pair[1][2];
            (1.0 - dot).max(0.0).sqrt() * std::f64::consts::SQRT_2
        })
        .fold(0.0, f64::max)
        .to_degrees();
    assert!(
        largest_step_deg < 0.002,
        "после остановки руки картинка сдвинулась на {largest_step_deg:.4}° за кадр"
    );
}
