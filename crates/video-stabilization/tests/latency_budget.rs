//! Интеграционные тесты бюджета задержки на полном конвейере стабилизатора: бюджет из конфигурации
//! обязан менять и задержку выдачи кадра, и силу сглаживания — а не только глубину очереди.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "интеграционные тесты"
)]

#[path = "common/mod.rs"]
mod common;

use std::time::Duration;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings, VideoFps,
};
use video_stabilization::{
    MAX_LOOK_AHEAD_FRAMES, StabilizationLatencyBudgets, StabilizationLatencyBudgetsSpec, StabilizedFrame,
    StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoStabilizer, look_ahead_frames,
};

use common::{HandheldShot, main_camera_geometry, synthesize_gyro};

/// Частота качки от шага при ходьбе, Гц.
const STEP_SWAY_HZ: f64 = 2.0;
/// Амплитуда качки, градусы.
const STEP_SWAY_AMPLITUDE_DEG: f64 = 0.5;
/// Сколько кадров длится съёмка (`3 с` при `60 к/с`).
const SHOT_FRAMES: u64 = 180;
/// Длина записи гироскопа, нс: чуть длиннее съёмки и короче памяти интегратора (`1500` отсчётов `400 Гц`).
const GYRO_SPAN_NS: i64 = 3_400_000_000;
/// Кадры установившейся части, по которым меряется ход кропа (два полных периода качки).
const STEADY_FRAMES: std::ops::Range<u64> = 40..160;

fn budgets_with_standard(standard_ms: u64) -> StabilizationLatencyBudgets {
    StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
        standard: Duration::from_millis(standard_ms),
        ..StabilizationLatencyBudgetsSpec::default()
    })
    .expect("бюджет в пределах")
}

/// Стабилизатор `Standard` с потолком очереди на максимум: глубину определяет только бюджет времени.
fn standard_stabilizer(budgets: StabilizationLatencyBudgets) -> VideoStabilizer {
    VideoStabilizer::new(
        StabilizerConfig::new(StabilizerConfigSpec {
            settings: StabilizationSettings {
                mode: StabilizationMode::Standard,
                sensitivity: StabilizationSensitivity::try_from(50).expect("50"),
                pan_response: PanResponseCurve::LockedHold,
            },
            horizon_behavior: HorizonBehavior::Disabled,
            look_ahead_frames: MAX_LOOK_AHEAD_FRAMES,
            latency_budgets: budgets,
            ..StabilizerConfigSpec::default()
        })
        .expect("cfg"),
    )
}

/// Итог съёмки: сколько кадров стабилизатор продержал до первой выдачи и готовые кадры.
struct Recording {
    frames_held_before_first_output: usize,
    ready: Vec<StabilizedFrame>,
}

fn record(shot: &HandheldShot<'_>, budgets: StabilizationLatencyBudgets) -> Recording {
    let mut stabilizer = standard_stabilizer(budgets);
    stabilizer.ingest_gyro_samples(shot.gyro);
    let mut frames_held_before_first_output = 0;
    let mut ready = Vec::new();
    for frame_id in 0..SHOT_FRAMES {
        match stabilizer.push_frame(shot.input(frame_id), None) {
            StabilizerOutput::Buffering { .. } => frames_held_before_first_output += 1,
            StabilizerOutput::Ready(frame) => ready.push(frame),
            StabilizerOutput::Degraded { reason, .. } => {
                panic!("кадр {frame_id}: стабилизатор деградировал: {reason:?}")
            }
            StabilizerOutput::Passthrough(_) => {
                panic!("кадр {frame_id}: режим Standard не должен отдавать кадр без обработки")
            }
        }
    }
    Recording {
        frames_held_before_first_output,
        ready,
    }
}

/// Размах сдвига окна кадра по сенсору в установившейся части, пиксели буфера: на столько стабилизатор
/// двигает кроп навстречу качке. Чем сильнее сглаживание, тем больше этот размах.
fn crop_window_travel_px(ready: &[StabilizedFrame]) -> f64 {
    let centers: Vec<(f64, f64)> = ready
        .iter()
        .filter(|frame| STEADY_FRAMES.contains(&frame.frame_id))
        .map(|frame| {
            let center = frame.warp_grid.map_output_uv_to_buffer_px(0.5, 0.5);
            (center.x, center.y)
        })
        .collect();
    let span = |values: &dyn Fn(&(f64, f64)) -> f64| {
        let low = centers.iter().map(values).fold(f64::INFINITY, f64::min);
        let high = centers.iter().map(values).fold(f64::NEG_INFINITY, f64::max);
        high - low
    };
    span(&|center| center.0).max(span(&|center| center.1))
}

#[test]
fn chosen_budget_changes_both_the_emit_delay_and_the_smoothing_of_step_sway() {
    // Качка от шага: синус 2 Гц вокруг одной оси корпуса. Потолок очереди у всех прогонов одинаковый
    // (12 кадров), различается ТОЛЬКО бюджет времени из конфигурации — как при сравнении A/B на телефоне.
    let amplitude_rad = STEP_SWAY_AMPLITUDE_DEG.to_radians();
    let omega = 2.0 * std::f64::consts::PI * STEP_SWAY_HZ;
    let gyro = synthesize_gyro(GYRO_SPAN_NS, |t| [0.0, amplitude_rad * omega * (omega * t).cos(), 0.0]);
    let shot = HandheldShot {
        gyro: &gyro,
        geometry: main_camera_geometry(OpticalStabilization::Absent),
        output_extent: PixelSize::new(3840, 2160),
        initial_up_in_device: [0.0, 1.0, 0.0],
    };

    let mut previous_travel_px = 0.0;
    for standard_ms in [67_u64, 100, 133, 200] {
        let budgets = budgets_with_standard(standard_ms);
        let recording = record(&shot, budgets);

        // Задержка выдачи — ровно бюджет в кадрах при 60 к/с: 4, 6, 8, 12.
        let expected_depth = look_ahead_frames(StabilizationMode::Standard, VideoFps::Fps60, budgets);
        assert_eq!(
            recording.frames_held_before_first_output, expected_depth,
            "бюджет {standard_ms} мс: задержка выдачи в кадрах"
        );
        assert_eq!(
            recording.ready.len() as u64,
            SHOT_FRAMES - expected_depth as u64,
            "бюджет {standard_ms} мс: кадры не теряются"
        );

        // Шире бюджет — шире окно — стабилизатор сильнее двигает кроп навстречу качке.
        let travel_px = crop_window_travel_px(&recording.ready);
        assert!(
            travel_px > previous_travel_px * 1.25 + 0.5,
            "бюджет {standard_ms} мс: кроп ходит на {travel_px:.1} px — не больше, чем при меньшем бюджете \
             ({previous_travel_px:.1} px): окно сглаживания не следует бюджету"
        );
        previous_travel_px = travel_px;
    }
}

#[test]
fn default_spec_keeps_the_owner_defaults_and_budget_does_not_touch_other_modes() {
    // Спецификация без явных бюджетов — умолчания владельца: старый путь сборки работает как раньше.
    let default_config = StabilizerConfig::new(StabilizerConfigSpec::default()).expect("cfg");
    assert_eq!(default_config.latency_budgets(), StabilizationLatencyBudgets::DEFAULT);

    // Бюджет `Standard` не меняет очередь режима `Action`.
    let action = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Action,
            ..StabilizationSettings::default()
        },
        look_ahead_frames: 8,
        latency_budgets: budgets_with_standard(200),
        ..StabilizerConfigSpec::default()
    })
    .expect("cfg");
    let window = action.look_ahead_window();
    assert_eq!(window.max_frames, 8);
    assert_eq!(
        window.time_budget,
        StabilizationLatencyBudgets::DEFAULT.action_and_horizon()
    );
}
