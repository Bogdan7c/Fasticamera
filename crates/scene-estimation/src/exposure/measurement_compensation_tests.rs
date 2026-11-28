//! Замер кадра, снятого с компенсацией EV (14q, решения 344–345): правила «от кадра» отсчитывают от кадра,
//! приведённого к EV 0, а измерение сцены от метки не зависит.
//!
//! Наблюдаемый итог — следующий запрос сенсору: движок умножит ответ замера (цель для EV 0) на ту же
//! компенсацию, поэтому шаг сенсора от кадра = `required × 2^компенсация / кадр`. Он обязан быть одинаковым
//! при любой компенсации: −2 EV при сильном пересвете, +3 EV в темноте, 0 при удержании и «вверх нельзя».

#![allow(clippy::unwrap_used, reason = "в тестах падение — сигнал провала")]

use camera_contract::control::ExposureBias;

use super::*;
use crate::exposure::metering_weights::{MeteringArea, TilePlacement};
use crate::exposure::test_support::{GRID, plain_luminance, product, stats_from, target, uniform_gray};

/// Компенсации, которые даёт карточка Exposure (±2 EV), и ноль.
const COMPENSATIONS_EV: [f32; 5] = [-2.0, -1.0, 0.0, 1.0, 2.0];

fn matrix_weights() -> MeteringWeights {
    MeteringWeights::build(
        GRID,
        TilePlacement::full_frame(4.0 / 3.0).unwrap(),
        MeteringArea::Matrix,
        &MeteringConfig::default(),
    )
    .unwrap()
}

/// Кадр `frame`, снятый нашим AE с компенсацией `ev`.
fn shot_at(frame: ExposureProduct, ev: f32) -> FrameExposure {
    FrameExposure {
        product: frame,
        stamp: ExposureStamp::FromTarget {
            compensation: ExposureBias::from_ev(ev).unwrap(),
        },
    }
}

fn measure(stats: &AwbStatistics, frame: FrameExposure) -> ExposureMeasurement {
    measure_exposure(
        stats,
        &matrix_weights(),
        plain_luminance(),
        frame,
        target(),
        &MeteringConfig::default(),
    )
    .unwrap()
}

/// Шаг сенсора от кадра, EV: движок поставит `required × 2^компенсация`.
fn sensor_step_ev(stats: &AwbStatistics, frame: ExposureProduct, compensation_ev: f32) -> f64 {
    let measurement = measure(stats, shot_at(frame, compensation_ev));
    measurement.required_product.ev_above(frame) + f64::from(compensation_ev)
}

/// Почти весь кадр за белым: полоса «сильный пересвет».
fn severely_clipped() -> AwbStatistics {
    stats_from(|column, _| if column < 30 { [1.0; 3] } else { [0.05; 3] })
}

/// Окно ≈ 45 % веса за белым, остальное очень тёмное: измерение просит ВЫШЕ кадра — «вверх нельзя».
fn backlit_window() -> AwbStatistics {
    stats_from(|column, _| {
        if (10..22).contains(&column) {
            [1.0; 3]
        } else {
            [0.004; 3]
        }
    })
}

/// Окно за белым, остальное совсем чёрное: остались только белое и чёрное — экспозиция держится.
fn white_and_black_only() -> AwbStatistics {
    stats_from(|column, _| if (10..22).contains(&column) { [1.0; 3] } else { [0.0; 3] })
}

#[test]
fn severe_clipping_steps_the_sensor_down_by_the_same_step_at_any_compensation() {
    // До 14q при EV +2 шаг вниз 2 EV съедался компенсацией: белый кадр не темнел вовсе.
    let frame = product(0.02);
    let stats = severely_clipped();
    let step = f64::from(MeteringConfig::default().max_step_down_ev);
    assert_eq!(
        measure(&stats, shot_at(frame, 0.0)).quality,
        MeasurementQuality::ClippedHighlights
    );
    for ev in COMPENSATIONS_EV {
        let sensor_step = sensor_step_ev(&stats, frame, ev);
        assert!(
            (sensor_step + step).abs() < 1e-9,
            "EV {ev:+}: шаг сенсора {sensor_step:+.3} EV"
        );
    }
}

#[test]
fn a_too_dark_frame_steps_the_sensor_up_by_the_same_step_at_any_compensation() {
    // До 14q при EV −2 шаг вверх 3 EV превращался в 1 EV.
    let frame = product(0.002);
    let stats = uniform_gray(0.0005);
    let step = f64::from(MeteringConfig::default().max_step_up_ev);
    assert_eq!(
        measure(&stats, shot_at(frame, 0.0)).quality,
        MeasurementQuality::TooDark
    );
    for ev in COMPENSATIONS_EV {
        let sensor_step = sensor_step_ev(&stats, frame, ev);
        assert!(
            (sensor_step - step).abs() < 1e-9,
            "EV {ev:+}: шаг сенсора {sensor_step:+.3} EV"
        );
    }
}

#[test]
fn partial_clipping_holds_the_frame_instead_of_cutting_a_step_per_frame_at_any_compensation() {
    // Сам дефект 08a: «вверх нельзя» и «держать» сравнивали цель для EV 0 с кадром, снятым при EV −1, и
    // каждый замер резал ещё ступень. Теперь кадр держится при любой компенсации.
    let frame = product(0.02);
    for (scene, stats) in [
        ("контровое окно", backlit_window()),
        ("только белое и чёрное", white_and_black_only()),
    ] {
        let measurement = measure(&stats, shot_at(frame, 0.0));
        assert_eq!(measurement.quality, MeasurementQuality::ClippedHighlights, "{scene}");
        assert!(
            measurement.clipped_fraction < MeteringConfig::default().severe_clipped_fraction,
            "{scene}"
        );
        for ev in COMPENSATIONS_EV {
            let sensor_step = sensor_step_ev(&stats, frame, ev);
            assert!(
                sensor_step.abs() < 1e-9,
                "{scene}, EV {ev:+}: шаг сенсора {sensor_step:+.3} EV"
            );
        }
    }
}

#[test]
fn the_measured_scene_does_not_depend_on_the_stamp_of_the_frame() {
    // Обычная полоса и частичный пересвет «вниз по измерению» описывают СЦЕНУ: цель для EV 0 одна при любой
    // метке, а движок сам умножит её на компенсацию. Метка не должна трогать то, что ей не принадлежит.
    let frame = product(0.01);
    let bright_window = stats_from(|column, _| if (10..22).contains(&column) { [1.0; 3] } else { [0.5; 3] });
    for (scene, stats) in [
        ("серая карта", uniform_gray(0.0375)),
        ("яркое окно и светлая стена", bright_window),
    ] {
        let reference = measure(&stats, FrameExposure::explicit(frame));
        for ev in COMPENSATIONS_EV {
            let stamped = measure(&stats, shot_at(frame, ev));
            assert_eq!(stamped, reference, "{scene}, EV {ev:+}");
        }
    }
}

#[test]
fn zero_compensation_and_an_explicit_exposure_measure_bit_for_bit_as_before() {
    // При EV 0 исправление обязано быть невидимым: тот же ответ, что у явной экспозиции (прежний путь), в
    // каждой полосе.
    let frame = product(0.02);
    for stats in [
        uniform_gray(0.0375),
        backlit_window(),
        white_and_black_only(),
        severely_clipped(),
        uniform_gray(0.0005),
    ] {
        assert_eq!(
            measure(&stats, shot_at(frame, 0.0)),
            measure(&stats, FrameExposure::explicit(frame))
        );
    }
}
