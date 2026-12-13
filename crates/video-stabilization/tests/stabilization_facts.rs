//! Факты выходного кадра ([`StabilizationFacts`]) на полном стабилизаторе: поправка, упор в край, запас до
//! края, окно фильтра, сдвиг относительно «неподвижной камеры». Ожидания считаются независимо от
//! стабилизатора: по синтетическому гироскопу (`integrate_device_pose_at`), по самой сетке кадра и по
//! геометрии камеры.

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
use shell_contract::motion::GyroSample;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings,
};
use video_stabilization::rotation::UnitQuat;
use video_stabilization::{
    GridSource, HorizonLevelingCropPolicy, StabilizedFrame, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput,
    VideoStabilizer, device_quat_to_camera,
};

use common::{FRAME_DT_NS, GyroFeeder, HandheldShot, integrate_device_pose_at, main_camera_geometry, synthesize_gyro};

const LOOK_AHEAD_FRAMES: usize = 8;
const READOUT_SKEW_MS: u64 = 8;
/// Запас безопасной рамки по умолчанию (`StabilizerConfigSpec::default().safety_margin_px`), пиксели.
const SAFETY_MARGIN_PX: f64 = 2.0;

fn config(mode: StabilizationMode, pan_response: PanResponseCurve) -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response,
        },
        horizon_behavior: HorizonBehavior::Disabled,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

fn shot(gyro: &[GyroSample]) -> HandheldShot<'_> {
    HandheldShot {
        gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [0.0, 1.0, 0.0],
    }
}

/// Прогоняет `frames` кадров и собирает все выданные кадры (с хвостом `flush`) по порядку.
fn record(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    frames: u64,
    active_source_rect: Option<PixelRect>,
) -> Vec<StabilizedFrame> {
    record_with_readout(shot, config, frames, active_source_rect, READOUT_SKEW_MS)
}

/// То же, что [`record`], с заданным перекосом затвора (`0` — без rolling shutter).
fn record_with_readout(
    shot: &HandheldShot<'_>,
    config: StabilizerConfig,
    frames: u64,
    active_source_rect: Option<PixelRect>,
    readout_skew_ms: u64,
) -> Vec<StabilizedFrame> {
    let mut stabilizer = VideoStabilizer::new(config);
    stabilizer.set_active_source_rect(active_source_rect);
    let mut feeder = GyroFeeder::new(shot.gyro);
    let mut frames_out = Vec::new();
    let mut collect = |output: StabilizerOutput| match output {
        StabilizerOutput::Buffering { .. } => {}
        StabilizerOutput::Ready(frame) | StabilizerOutput::Passthrough(frame) => frames_out.push(frame),
        StabilizerOutput::Degraded { frame, .. } => frames_out.push(frame),
    };
    for frame_id in 0..frames {
        feeder.feed_until(&mut stabilizer, shot.gyro_high_water_ns(frame_id, readout_skew_ms));
        collect(stabilizer.push_frame(
            shot.input_with_readout(frame_id, readout_skew_ms),
            Some(shot.gravity(frame_id)),
        ));
    }
    stabilizer.flush().into_iter().for_each(&mut collect);
    frames_out
}

fn center_ns(shot: &HandheldShot<'_>, frame_id: u64) -> f64 {
    shot.input_with_readout(frame_id, READOUT_SKEW_MS)
        .timing
        .center_mid_exposure_nanos(shot.geometry.clock_offset())
}

/// Остаточный коэффициент параболического окна Уэлча (форма окна `Action` при чувствительности `50`)
/// на частоте `omega` при полуширине `half_width_s`: сколько от гармоники тряски ещё проходит в сглаженную
/// траекторию. `K(ωH) = 3·(sin x − x·cos x) / x³`, `x = ω·H`.
fn welch_residual_gain(omega_rad_s: f64, half_width_s: f64) -> f64 {
    let x = omega_rad_s * half_width_s;
    (3.0 * (x.sin() - x * x.cos()) / x.powi(3)).abs()
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0), |(sum, count), value| (sum + value, count + 1));
    sum / f64::from(count)
}

#[test]
fn correction_cancels_a_known_shake_with_the_right_sign_and_size() {
    // Тряска `1.5°` на `6 Гц` вокруг оси устройства `x`: за 100 кадров ровно 10 периодов.
    let amplitude_rad = 1.5_f64.to_radians();
    let omega = std::f64::consts::TAU * 6.0;
    let gyro = synthesize_gyro(3_500_000_000, |t_s| {
        [amplitude_rad * omega * (omega * t_s).cos(), 0.0, 0.0]
    });
    let shot = shot(&gyro);
    let frames = record(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        180,
        None,
    );
    let steady = &frames[40..140];

    // Независимая оценка: поправка гасит отклонение корпуса от сглаженного пути, то есть равна
    // `−(поза корпуса − средняя поза)`; поза — прямое интегрирование тех же отсчётов гироскопа в осях камеры.
    // Постоянная составляющая позы зависит от того, где началось интегрирование, поэтому сравниваем
    // отклонения от среднего за целое число периодов.
    let axes = shot.geometry.gyro_axes();
    let raw_pose_y: Vec<f64> = steady
        .iter()
        .map(|frame| {
            let pose = integrate_device_pose_at(&gyro, center_ns(&shot, frame.frame_id));
            device_quat_to_camera(pose, axes).to_rotation_vector()[1]
        })
        .collect();
    let raw_mean = mean(raw_pose_y.iter().copied());
    let correction_y: Vec<f64> = steady.iter().map(|frame| frame.facts.correction_rad()[1]).collect();
    let correction_mean = mean(correction_y.iter().copied());

    // Допуск: сглаженный путь пропускает гармонику с коэффициентом окна на этой частоте (по формуле Уэлча от
    // фактической полуширины окна кадра), плюс `2 %` амплитуды на дискретность кадров и взвешивание.
    let half_width_s = steady[0].facts.look_ahead.half_width_ns as f64 / 1e9;
    let tolerance_rad = (welch_residual_gain(omega, half_width_s) + 0.02) * amplitude_rad;
    let mut worst_rad = 0.0_f64;
    for (raw, correction) in raw_pose_y.iter().zip(&correction_y) {
        worst_rad = worst_rad.max(((correction - correction_mean) + (raw - raw_mean)).abs());
    }
    assert!(
        worst_rad <= tolerance_rad,
        "поправка не гасит тряску: расхождение {worst_rad} рад при допуске {tolerance_rad} рад"
    );
    // Размах самой тряски заметно больше допуска: проверка не тривиальна.
    let swing_rad = raw_pose_y
        .iter()
        .fold(0.0_f64, |max, raw| max.max((raw - raw_mean).abs()));
    assert!(
        swing_rad > 5.0 * tolerance_rad,
        "тряска слишком мала для проверки: {swing_rad}"
    );
    // Прочие оси без движения.
    for frame in steady {
        assert!(frame.facts.correction_rad()[0].abs() < 1e-9 && frame.facts.correction_rad()[2].abs() < 1e-9);
    }
}

/// Рывок на `40°` по обеим осям за `0.1 с` на `1.0 с` и полная неподвижность до и после.
fn flick_gyro() -> Vec<GyroSample> {
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    synthesize_gyro(3_500_000_000, |t_s| {
        if (1.0..1.1).contains(&t_s) {
            [flick_rate, flick_rate, 0.0]
        } else {
            [0.0, 0.0, 0.0]
        }
    })
}

/// Параметры главной камеры и окна выхода `3840×2160` из полного сенсора `4096×3072`, из которых считаются
/// ожидания независимо от кода сетки: фокус, оптический центр, половины вписанного окна (в пикселях при кропе 1).
struct MainCameraWindow {
    focal_px: f64,
    principal_px: [f64; 2],
}

impl MainCameraWindow {
    fn of(shot: &HandheldShot<'_>) -> Self {
        let principal = shot.geometry.principal_point();
        Self {
            focal_px: shot.geometry.focal_px(),
            principal_px: [principal.x, principal.y],
        }
    }

    /// Половины окна выхода на сенсоре при кропе `crop_scale`: вписанное `16:9` окно полной ширины `4096`.
    fn half_extent_px(crop_scale: f64) -> [f64; 2] {
        [2048.0 / crop_scale, 1152.0 / crop_scale]
    }

    /// Запас от окна неподвижной камеры до краёв прямоугольника `rect`, пиксели.
    fn still_margin_px(&self, crop_scale: f64, rect: PixelRect) -> f64 {
        let [half_w, half_h] = Self::half_extent_px(crop_scale);
        let (left, top) = (f64::from(rect.left), f64::from(rect.top));
        let (right, bottom) = (left + f64::from(rect.size.width), top + f64::from(rect.size.height));
        [
            self.principal_px[0] - half_w - left,
            right - (self.principal_px[0] + half_w),
            self.principal_px[1] - half_h - top,
            bottom - (self.principal_px[1] + half_h),
        ]
        .into_iter()
        .fold(f64::INFINITY, f64::min)
    }

    /// Пиксель источника, в который луч выхода `(x_local, y_local, 1)` попадает после поворота `correction`.
    fn project(&self, correction: UnitQuat, x_local: f64, y_local: f64) -> [f64; 2] {
        let ray = correction.rotate_vec([x_local, y_local, 1.0]);
        [
            self.principal_px[0] + self.focal_px * ray[0] / ray[2],
            self.principal_px[1] + self.focal_px * ray[1] / ray[2],
        ]
    }
}

const FULL_SENSOR: PixelRect = PixelRect {
    left: 0,
    top: 0,
    size: PixelSize::new(4096, 3072),
};

#[test]
fn flick_into_the_edge_is_reported_as_a_clamp_that_never_crosses_the_edge() {
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let camera = MainCameraWindow::of(&shot);
    let frames = record(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        180,
        None,
    );

    // Спокойные кадры до рывка: упора нет, ограничитель чист, запас равен геометрическому.
    for frame in &frames[..45] {
        let facts = &frame.facts;
        assert_eq!(facts.grid_source, GridSource::Solved);
        assert!(!facts.clamped, "кадр {}: упор в покое", frame.frame_id);
        assert_eq!(facts.limiter_offsets_rad, [0.0; 3]);
        let expected_margin = camera.still_margin_px(facts.crop_scale, FULL_SENSOR);
        assert!(
            (frame.edge_margin_px() - expected_margin).abs() < 0.05,
            "кадр {}: запас {} px, геометрия даёт {expected_margin} px",
            frame.frame_id,
            frame.edge_margin_px()
        );
        assert!(frame.edge_margin_px() > 100.0);
    }

    // Ограничитель работает: ни один кадр не выходит за край поля, а там, где запас съеден до безопасного
    // отступа, кадр помечен упором и ограничитель несёт смещение.
    let at_edge: Vec<&StabilizedFrame> = frames
        .iter()
        .filter(|frame| frame.edge_margin_px() < SAFETY_MARGIN_PX + 1.0)
        .collect();
    assert!(
        at_edge.len() >= 2,
        "рывок обязан довести выборку до края: {}",
        at_edge.len()
    );
    for frame in &frames {
        assert!(
            frame.edge_margin_px() >= SAFETY_MARGIN_PX - 1e-3,
            "кадр {}: выборка вышла за безопасный отступ ({} px)",
            frame.frame_id,
            frame.edge_margin_px()
        );
    }
    // У края кадр держится автозумом, а когда зума не хватает, ограничитель отступает смещением — тогда кадр
    // помечен упором. Один автозум упором не считается (он виден в `auto_zoom`).
    for frame in &at_edge {
        let facts = &frame.facts;
        assert!(
            facts.clamped || facts.auto_zoom > 1.0 + 1e-6,
            "кадр {}: у края без упора и без автозума",
            frame.frame_id
        );
        assert!(
            (frame.edge_margin_px() - SAFETY_MARGIN_PX).abs() < 0.1,
            "у работающего ограничителя запас у края равен безопасному отступу, а не нулю: {}",
            frame.edge_margin_px()
        );
    }
    let clamped_at_edge: Vec<&&StabilizedFrame> = at_edge.iter().filter(|frame| frame.facts.clamped).collect();
    assert!(
        !clamped_at_edge.is_empty(),
        "рывок обязан довести дело до упора со смещением"
    );
    for frame in clamped_at_edge {
        let [swing_x, swing_y, roll] = frame.facts.limiter_offsets_rad;
        assert!(
            swing_x.hypot(swing_y) + roll.abs() > 1e-3,
            "кадр {}: упор без смещения",
            frame.frame_id
        );
    }
    // Упор означает смещение ограничителя, а смещение — упор: на всех кадрах признаки согласованы.
    for frame in &frames {
        let [swing_x, swing_y, roll] = frame.facts.limiter_offsets_rad;
        let holds_offset = swing_x.hypot(swing_y).max(roll.abs()) > 1.75e-5;
        assert_eq!(frame.facts.clamped, holds_offset, "кадр {}", frame.frame_id);
    }
    // Автозум поднимался до своего предела, и это видно в фактах.
    assert!(frames.iter().any(|frame| frame.facts.auto_zoom > 1.07));
}

#[test]
fn edge_margin_is_measured_to_the_active_source_rect() {
    let gyro = synthesize_gyro(1_000_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let camera = MainCameraWindow::of(&shot);
    let narrowed = PixelRect {
        left: 300,
        top: 168,
        size: PixelSize::new(3796, 2736),
    };
    for rect in [FULL_SENSOR, narrowed] {
        let frames = record(
            &shot,
            config(StabilizationMode::Action, PanResponseCurve::LockedHold),
            30,
            Some(rect),
        );
        let frame = frames.last().expect("кадры");
        let facts = frame.facts;
        let expected_margin = camera.still_margin_px(facts.crop_scale, rect);
        assert!(
            (frame.edge_margin_px() - expected_margin).abs() < 0.05,
            "поле {rect:?}: запас {} px, геометрия даёт {expected_margin} px",
            frame.edge_margin_px()
        );
    }
}

#[test]
fn correction_fact_is_the_rotation_the_grid_actually_applies() {
    // Без rolling shutter сетка кадра — чистая проекция повёрнутых лучей, и по ней можно проверить факт
    // независимо: центр выхода обязан попасть туда, куда его переводит `correction`, а наибольший сдвиг узла
    // от неподвижной камеры — совпасть с проективным расчётом по тем же лучам.
    let gyro = flick_gyro();
    let shot = shot(&gyro);
    let camera = MainCameraWindow::of(&shot);
    let frames = record_with_readout(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        180,
        None,
        0,
    );
    let mut checked_with_large_rotation = 0;
    for frame in &frames[40..120] {
        let facts = &frame.facts;
        let rotation = UnitQuat::from_rotation_vector(facts.correction_rad());
        let [half_w, half_h] = MainCameraWindow::half_extent_px(facts.crop_scale);
        let (cols, rows) = (frame.warp_grid.cols(), frame.warp_grid.rows());

        // Центр кадра.
        let [expected_x, expected_y] = camera.project(rotation, 0.0, 0.0);
        let center = frame.warp_grid.map_output_uv_to_buffer_px(0.5, 0.5);
        assert!(
            (center.x - expected_x).abs() < 0.02 && (center.y - expected_y).abs() < 0.02,
            "кадр {}: центр ({}, {}), поправка даёт ({expected_x}, {expected_y})",
            frame.frame_id,
            center.x,
            center.y
        );

        // Наибольший сдвиг узла от неподвижной камеры.
        let mut expected_shift_px = 0.0_f64;
        for iy in 0..rows {
            for ix in 0..cols {
                let x_local = (ix as f64 / (cols - 1) as f64 - 0.5) * 2.0 * half_w / camera.focal_px;
                let y_local = (iy as f64 / (rows - 1) as f64 - 0.5) * 2.0 * half_h / camera.focal_px;
                let turned = camera.project(rotation, x_local, y_local);
                let still = camera.project(UnitQuat::IDENTITY, x_local, y_local);
                expected_shift_px = expected_shift_px.max((turned[0] - still[0]).hypot(turned[1] - still[1]));
            }
        }
        assert!(
            (frame.grid_shift_max_px() - expected_shift_px).abs() < 0.05,
            "кадр {}: сдвиг {} px, проекция даёт {expected_shift_px} px",
            frame.frame_id,
            frame.grid_shift_max_px()
        );
        if expected_shift_px > 100.0 {
            checked_with_large_rotation += 1;
        }
    }
    assert!(
        checked_with_large_rotation >= 5,
        "рывок обязан дать заметные повороты: {checked_with_large_rotation}"
    );
}

#[test]
fn still_camera_has_no_grid_shift_and_the_reference_matches_the_geometry() {
    let gyro = synthesize_gyro(1_500_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let camera = MainCameraWindow::of(&shot);
    let frames = record(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        60,
        None,
    );
    assert!(frames.len() >= 50);
    for frame in &frames {
        assert!(
            frame.grid_shift_max_px() < 0.01,
            "кадр {}: неподвижная камера сдвинула выборку на {} px",
            frame.frame_id,
            frame.grid_shift_max_px()
        );
        assert_eq!(frame.facts.correction_rad(), [0.0; 3]);

        // Отображение «неподвижной камеры» из геометрии: окно выхода вокруг оптического центра.
        let reference = frame.warp_grid.still_reference();
        let [half_w, half_h] = MainCameraWindow::half_extent_px(frame.facts.crop_scale);
        let expected_scale = [2.0 * half_w / 4096.0, 2.0 * half_h / 3072.0];
        let expected_offset = [
            (camera.principal_px[0] - half_w) / 4096.0,
            (camera.principal_px[1] - half_h) / 3072.0,
        ];
        for axis in 0..2 {
            assert!((f64::from(reference.scale[axis]) - expected_scale[axis]).abs() < 1e-6);
            assert!((f64::from(reference.offset[axis]) - expected_offset[axis]).abs() < 1e-6);
        }
    }
}

#[test]
fn passthrough_frames_report_what_was_really_applied() {
    // Режим `Off` с цифровым зумом `2×`: поворотов и фильтра нет, применён только кроп сетки.
    let gyro = synthesize_gyro(500_000_000, |_| [0.5, 0.0, 0.0]);
    let shot = shot(&gyro);
    let mut stabilizer = VideoStabilizer::new(config(StabilizationMode::Off, PanResponseCurve::LockedHold));
    stabilizer.ingest_gyro_samples(&gyro);
    let crop = PixelRect {
        left: 1024,
        top: 768,
        size: PixelSize::new(2048, 1536),
    };
    let mut input = shot.input_with_readout(10, READOUT_SKEW_MS);
    input.user_zoom_crop = Some(crop);
    let output = stabilizer.push_frame(input, None);
    let StabilizerOutput::Passthrough(frame) = output else {
        panic!("режим Off обязан отдать кадр без задержки, получили {output:?}");
    };
    let facts = frame.facts;
    assert_eq!(facts.correction_rad(), [0.0; 3]);
    assert_eq!(facts.grid_source, GridSource::Unsolved);
    assert_eq!(facts.auto_zoom, 1.0);
    assert!(!facts.clamped);
    assert_eq!(facts.limiter_offsets_rad, [0.0; 3]);
    assert_eq!(
        facts.look_ahead,
        video_stabilization::trajectory::SmoothingWindowFacts::UNUSED
    );
    // Зум `2×` по ширине: окно `2048×1152` внутри `4096×3072` — кроп вписанного окна равен `2`.
    assert!((facts.crop_scale - 2.0).abs() < 1e-6, "{}", facts.crop_scale);
    // Окно выборки `2048×1152` вокруг центра зума `(2048, 1536)`: слева и справа до краёв сенсора по `1024` px,
    // сверху и снизу по `960` px — наименьший запас `960`.
    assert!(
        (frame.edge_margin_px() - 960.0).abs() < 0.05,
        "{}",
        frame.edge_margin_px()
    );
    assert!(frame.grid_shift_max_px() < 0.01, "{}", frame.grid_shift_max_px());
}

#[test]
fn look_ahead_facts_follow_the_filter_window_of_each_frame() {
    let gyro = synthesize_gyro(3_000_000_000, |t_s| [0.01 * (t_s * 7.0).sin(), 0.0, 0.0]);
    let shot = shot(&gyro);
    let frames = record(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        150,
        None,
    );

    // Установившийся кадр: полное будущее на бюджет `133 мс` (8 кадров), прошлого `0.6 с`, окно полное: `H = W + T`.
    let steady = frames[80].facts.look_ahead;
    assert_eq!(steady.future_frames, LOOK_AHEAD_FRAMES);
    assert!(
        (steady.future_span_ns - 8 * FRAME_DT_NS).abs() < 100,
        "{}",
        steady.future_span_ns
    );
    assert!(steady.past_span_ns >= 590_000_000, "{}", steady.past_span_ns);
    assert_eq!(steady.narrowing, 1.0);
    assert!(
        (steady.half_width_ns - 150_000_000).abs() < 1_000_000,
        "{}",
        steady.half_width_ns
    );

    // Первый выданный кадр: прошлого нет, окно схлопнуто до одного периода кадра.
    let first = frames[0].facts.look_ahead;
    assert_eq!(first.past_span_ns, 0);
    assert!(
        (first.half_width_ns - FRAME_DT_NS).abs() < 1_000_000,
        "{}",
        first.half_width_ns
    );

    // Хвост `flush`: будущего всё меньше, у последнего кадра его нет.
    let last = frames.last().expect("кадры").facts.look_ahead;
    assert_eq!(last.future_frames, 0);
    assert_eq!(last.future_span_ns, 0);
}

#[test]
fn fast_pan_narrows_the_window_and_the_facts_say_by_how_much() {
    // Проводка `60°/с` при `AdaptiveRelease`: окно сужается вдвое (так задано описанием кривой).
    let rate_rad_s = 60.0_f64.to_radians();
    let gyro = synthesize_gyro(3_000_000_000, |_| [rate_rad_s, 0.0, 0.0]);
    let shot = shot(&gyro);
    let frames = record(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::AdaptiveRelease),
        150,
        None,
    );
    let window = frames[80].facts.look_ahead;
    assert!((0.45..=0.6).contains(&window.narrowing), "сужение {}", window.narrowing);
    let expected_half_width_ns = window.narrowing * 150_000_000.0;
    assert!(
        (window.half_width_ns as f64 - expected_half_width_ns).abs() < 1_000_000.0,
        "полуширина {} нс при сужении {}",
        window.half_width_ns,
        window.narrowing
    );
}

/// Конфигурация режима `Horizon` с удержанием `Leveling` без апскейла кропа: для проверок предела горизонта.
fn horizon_config() -> StabilizerConfig {
    StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Horizon,
            sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
            pan_response: PanResponseCurve::LockedHold,
        },
        horizon_behavior: HorizonBehavior::Leveling,
        horizon_leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        look_ahead_frames: LOOK_AHEAD_FRAMES,
        ..StabilizerConfigSpec::default()
    })
    .expect("конфигурация")
}

#[test]
fn grid_boundary_flag_is_the_legacy_counter_flag_and_differs_from_clamped_as_documented() {
    // 1. Телефон завален так, что выравнивание горизонта упирается в предел угла (`Leveling`). Старый счётчик
    //    `frames_at_bounds_limit` читает флаг сетки, а он поднимается и от предела горизонта; ограничитель же
    //    ничего не менял, поэтому `clamped` (упор в край) ложен. Сверять журнал со счётчиком надо по флагу сетки.
    let still_gyro = synthesize_gyro(2_000_000_000, |_| [0.0, 0.0, 0.0]);
    let mut tilted = shot(&still_gyro);
    let tilt = 20.0_f64.to_radians();
    tilted.initial_up_in_device = [tilt.sin(), tilt.cos(), 0.0];
    let frames = record(&tilted, horizon_config(), 90, None);
    let frame = &frames[60];
    assert!(
        frame.horizon.is_leveling_at_limit(),
        "сценарий обязан упереть горизонт в предел"
    );
    assert!(frame.horizon.residual_roll_rad().expect("упор горизонта").abs() > 0.1);
    assert!(frame.warp_grid.is_boundary_clamped());
    assert!(
        frame.facts.grid_boundary_flag,
        "флаг фактов обязан совпасть с флагом сетки"
    );
    assert!(!frame.facts.clamped, "ограничитель границ ничего не менял");
    assert_eq!(frame.facts.limiter_offsets_rad, [0.0; 3]);

    // 2. Горизонт в пределах угла: оба признака ложны.
    let mut upright = shot(&still_gyro);
    let small_tilt = 80.0_f64.to_radians();
    upright.initial_up_in_device = [small_tilt.sin(), small_tilt.cos(), 0.0];
    let frame = &record(&upright, horizon_config(), 90, None)[60];
    assert!(!frame.horizon.is_leveling_at_limit());
    assert_eq!(frame.horizon.residual_roll_rad(), None);
    assert!(!frame.facts.grid_boundary_flag && !frame.facts.clamped);

    // 3. Без горизонта оба признака совпадают на каждом кадре рывка.
    let flick = flick_gyro();
    let flicking = shot(&flick);
    let frames = record(
        &flicking,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        180,
        None,
    );
    assert!(frames.iter().any(|frame| frame.facts.clamped));
    for frame in &frames {
        assert_eq!(
            frame.facts.grid_boundary_flag, frame.facts.clamped,
            "кадр {}",
            frame.frame_id
        );
    }
}

#[test]
fn rolling_shutter_that_eats_the_whole_margin_gives_the_identity_fallback_reported_as_a_clamp() {
    // Вращение `12 рад/с` при считывании кадра `33 мс`: поворот за кадр `~0.2 рад` (≈ 570 px) больше любого
    // запаса сенсора, и даже нулевая поправка выводит сетку за край. Стабилизатор отдаёт тождественную сетку.
    let gyro = synthesize_gyro(3_000_000_000, |_| [12.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let frames = record_with_readout(
        &shot,
        config(StabilizationMode::Action, PanResponseCurve::LockedHold),
        150,
        None,
        33,
    );
    for frame in &frames[20..120] {
        let facts = &frame.facts;
        // К кадру ничего не применено, но запаса у сенсора не нашлось — это упор, и сетка помечена запасной.
        assert_eq!(
            facts.grid_source,
            GridSource::FallbackIdentity,
            "кадр {}",
            frame.frame_id
        );
        assert!(facts.clamped, "кадр {}", frame.frame_id);
        assert!(!facts.grid_boundary_flag, "запасная сетка не поднимает флаг сетки");
        assert_eq!(facts.correction_rad(), [0.0; 3]);
        assert_eq!(facts.auto_zoom, 1.0);
        assert_eq!(facts.crop_scale, 1.0);
        assert!(frame.grid_shift_max_px() < 0.01);
        // Тождественная сетка вписана в сенсор по всей ширине: узлы лежат на краю поля — запас нулевой, не отрицательный.
        assert!(frame.edge_margin_px().abs() < 1e-3, "{}", frame.edge_margin_px());
    }
}

#[test]
fn warp_grid_built_with_a_known_rotation_shifts_by_the_projection_of_that_rotation() {
    // Сетка строится напрямую, без стабилизатора: поворот известен по построению, а не берётся из фактов.
    use video_stabilization::{
        FrameRollingShutterLut, GridDimensions, RadialDistortion, WarpBuildParams, build_warp_grid,
    };

    let gyro = synthesize_gyro(100_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let camera = MainCameraWindow::of(&shot);
    let input = shot.input(10);
    let crop_scale = 1.18;
    let rotation = UnitQuat::from_rotation_vector([0.01, -0.03, 0.02]);
    let params = WarpBuildParams {
        grid: GridDimensions::default(),
        valid_area: FULL_SENSOR,
        output_extent: input.output_extent,
        geometry: &input.geometry,
        distortion: RadialDistortion::None,
        timing: &input.timing,
        camera_correction: rotation,
        total_crop_scale: crop_scale,
        framing: video_contract::DynamicFramingCenter::default(),
        applied_roll_deg: 0.0,
        applied_auto_zoom: 1.0,
        boundary_clamped: false,
        user_zoom_center_uv: [0.5, 0.5],
    };
    let grid = build_warp_grid(&params, &FrameRollingShutterLut::identity(input.timing.rows()));

    let [half_w, half_h] = MainCameraWindow::half_extent_px(crop_scale);
    let mut expected_shift_px = 0.0_f64;
    for iy in 0..grid.rows() {
        for ix in 0..grid.cols() {
            let x_local = (ix as f64 / (grid.cols() - 1) as f64 - 0.5) * 2.0 * half_w / camera.focal_px;
            let y_local = (iy as f64 / (grid.rows() - 1) as f64 - 0.5) * 2.0 * half_h / camera.focal_px;
            let turned = camera.project(rotation, x_local, y_local);
            let still = camera.project(UnitQuat::IDENTITY, x_local, y_local);
            expected_shift_px = expected_shift_px.max((turned[0] - still[0]).hypot(turned[1] - still[1]));
        }
    }
    // Поворот `~0.04 рад` при `f = 2866 px` — сотни пикселей: проверка не вырождена.
    assert!(expected_shift_px > 100.0, "{expected_shift_px}");
    assert!(
        (grid.max_shift_from_still_px() - expected_shift_px).abs() < 0.05,
        "сдвиг сетки {} px, проекция даёт {expected_shift_px} px",
        grid.max_shift_from_still_px()
    );
}

#[test]
fn still_reference_follows_the_framing_zoom_and_center() {
    // Активный центр кадрирования `VA4` с зумом `1.5×` по центру сенсора: неподвижная камера обязана тоже
    // сузить окно в `1.5` раза, иначе сдвиг был бы «насчитан» самим зумом.
    use video_stabilization::{
        FrameRollingShutterLut, GridDimensions, RadialDistortion, WarpBuildParams, build_warp_grid,
    };

    let gyro = synthesize_gyro(100_000_000, |_| [0.0, 0.0, 0.0]);
    let shot = shot(&gyro);
    let input = shot.input(10);
    let crop_scale = 1.18;
    let framing_zoom = 1.5;
    let framing = video_contract::DynamicFramingCenter {
        active: video_contract::FramingTrackToggle::On,
        center_x: video_contract::NormalizedCoord::CENTER,
        center_y: video_contract::NormalizedCoord::CENTER,
        zoom: video_contract::FramingZoom::try_new(framing_zoom as f32).expect("зум в пределах"),
    };
    let grid = build_warp_grid(
        &WarpBuildParams {
            grid: GridDimensions::default(),
            valid_area: FULL_SENSOR,
            output_extent: input.output_extent,
            geometry: &input.geometry,
            distortion: RadialDistortion::None,
            timing: &input.timing,
            camera_correction: UnitQuat::IDENTITY,
            total_crop_scale: crop_scale,
            framing,
            applied_roll_deg: 0.0,
            applied_auto_zoom: 1.0,
            boundary_clamped: false,
            user_zoom_center_uv: [0.5, 0.5],
        },
        &FrameRollingShutterLut::identity(input.timing.rows()),
    );
    let reference = grid.still_reference();
    let expected_scale_u = 1.0 / (crop_scale * framing_zoom);
    assert!((f64::from(reference.scale[0]) - expected_scale_u).abs() < 1e-6);
    // Центр окна — центр сенсора.
    assert!((f64::from(reference.offset[0]) + 0.5 * f64::from(reference.scale[0]) - 0.5).abs() < 1e-6);
    assert!((f64::from(reference.offset[1]) + 0.5 * f64::from(reference.scale[1]) - 0.5).abs() < 1e-6);
    // Без поворота сетка и есть неподвижная камера, но при активном центре кадрирования она слегка проективна
    // (центр окна смещён от оптической оси на `~8 px`), а отображение — касательная в центре. Измеренное
    // расхождение на краях окна — единицы пикселей (здесь `~3.7 px` на окне в тысячи); без учёта зума оно
    // было бы сотнями.
    assert!(
        grid.max_shift_from_still_px() < 6.0,
        "{}",
        grid.max_shift_from_still_px()
    );
}
