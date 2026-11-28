//! Замкнутая симуляция AE: компенсация EV, когда всегда-белое окно занимает 35–80 % веса кадра (полоса
//! «частичный пересвет», 14q, решения 344–345).
//!
//! Дефект 08a (найден в 13c): правило полосы «вверх нельзя» сравнивало цель для EV 0 с кадром, снятым уже с
//! компенсацией, и при EV −1 каждый замер резал цель ещё на ступень — кадр уходил в чёрное (×0). Теперь замер
//! приводит кадр к EV 0 по метке запроса ИМЕННО этого кадра. Стенд [`Rig`] держит метку в истории команд с тем
//! же отставанием сенсора (8 кадров), что и произведение: кадры старой компенсации приходят после смены EV.

#![allow(clippy::unwrap_used, reason = "в тестах падение — сигнал провала")]

use super::clipping_support::matrix_share_of_columns;
use super::*;

/// Окна (полуширина в столбцах плиток), чья доля веса матрицы лежит в полосе частичного пересвета, с долями.
fn partial_band_windows() -> Vec<(std::ops::Range<u32>, f32)> {
    let config = MeteringConfig::default();
    (1..=15_u32)
        .map(|half_width| 16 - half_width..16 + half_width)
        .map(|window| {
            let share = matrix_share_of_columns(&window);
            (window, share)
        })
        .filter(|(_, share)| (config.clipped_fraction_limit..config.severe_clipped_fraction).contains(share))
        .collect()
}

/// Стенд с окном, который сначала устоялся на EV `first_ev`, а потом ещё `frames` кадров шёл на EV `then_ev`.
/// Возвращает произведение последнего кадра.
fn settle_after_switch(window: &std::ops::Range<u32>, first_ev: f64, then_ev: f64) -> f64 {
    let mut rig = Rig::start(ExposureDirective::DEFAULT, 0.01, 0.01);
    rig.window_columns = Some(window.clone());
    rig.set_bias_ev(first_ev);
    rig.run(400);
    rig.set_bias_ev(then_ev);
    rig.run(400);
    rig.log[rig.log.len() - 1].applied
}

/// Стенд с окном, который с первого кадра стоит на EV `ev`. Возвращает произведение последнего кадра.
fn settle_held(window: &std::ops::Range<u32>, ev: f64) -> f64 {
    let mut rig = Rig::start(ExposureDirective::DEFAULT, 0.01, 0.01);
    rig.window_columns = Some(window.clone());
    rig.set_bias_ev(ev);
    rig.run(800);
    rig.log[rig.log.len() - 1].applied
}

#[test]
fn the_sweep_really_covers_the_partial_clipping_band() {
    // Без этого остальные тесты файла могли бы молча проверять полосу «норма».
    let shares: Vec<f32> = partial_band_windows().iter().map(|(_, share)| *share).collect();
    assert!(shares.len() >= 3, "{shares:?}");
    assert!(shares.iter().any(|share| *share < 0.45), "{shares:?}");
    assert!(shares.iter().any(|share| *share > 0.65), "{shares:?}");
}

#[test]
fn ev_compensation_doubles_and_halves_the_exposure_with_a_window_in_the_partial_clipping_band() {
    // Тот же опыт, что у `ev_compensation_doubles_and_halves_the_exposure_with_an_always_white_window_in_frame`,
    // но окно 35–80 % веса. До исправления EV −1 давал ×0 (экспозиция уходила в ноль ступеньками).
    for (window, share) in partial_band_windows() {
        let mut rig = Rig::start(ExposureDirective::DEFAULT, 0.01, 0.01);
        rig.window_columns = Some(window);
        let settled_at = |rig: &mut Rig, bias_ev: f64| {
            rig.set_bias_ev(bias_ev);
            rig.run(300);
            rig.log[rig.log.len() - 1].applied
        };
        let baseline = settled_at(&mut rig, 0.0);
        let brighter = settled_at(&mut rig, 1.0) / baseline;
        let darker = settled_at(&mut rig, -1.0) / baseline;
        let darker_twice = settled_at(&mut rig, -2.0) / baseline;
        assert!(
            (brighter - 2.0).abs() < 0.1 && (darker - 0.5).abs() < 0.03 && (darker_twice - 0.25).abs() < 0.02,
            "окно {share:.2} веса: EV +1 → ×{brighter:.3}, EV −1 → ×{darker:.3}, EV −2 → ×{darker_twice:.3}"
        );
    }
}

#[test]
fn a_compensation_change_mid_stream_ends_where_a_stream_held_at_that_compensation_from_the_start_ends() {
    // Кадры отстают от запроса на 8 кадров: после смены EV ещё приходят кадры, снятые с прежней компенсацией.
    // Замер обязан привести каждый к EV 0 по ЕГО метке. Если бы он брал последнюю компенсацию, кадры −1 → 0
    // читались бы как «снято при EV 0» и правило «вверх нельзя» заперло бы экспозицию на ступень темнее навсегда
    // (а 0 → +1 так и не стало бы ×2). Итог перехода сравниваем со стендом, который стоял на этом EV с начала.
    let tolerance = f64::from(ExposureControllerConfig::default().settled_tolerance_ev);
    for (window, share) in partial_band_windows() {
        for (first_ev, then_ev) in [(0.0, -1.0), (-1.0, 0.0), (0.0, 1.0), (1.0, -1.0)] {
            let switched = settle_after_switch(&window, first_ev, then_ev);
            let held = settle_held(&window, then_ev);
            let gap_ev = (switched / held).log2();
            assert!(
                gap_ev.abs() <= tolerance,
                "окно {share:.2} веса, EV {first_ev:+} → {then_ev:+}: {gap_ev:+.3} EV от стенда, стоявшего на \
                 {then_ev:+} с начала"
            );
        }
    }
}
