//! Оценка шума опорного кадра по остатку совмещённой плитки: несмещённость при любой доле чтения.
//!
//! Плитка — чистый белый шум одинаковой σ в обоих кадрах, яркость без поправки, подсказка — сдвиг на
//! долю пикселя уровня. Прежняя формула (одно деление на `√(6(1+g²))`) при доле 0,5 давала 0,736·σ.

use super::*;
use crate::image_align::test_scene::Rng;
use crate::units::BufferPoint;

const SIDE: u32 = 160;
const SIGMA: f64 = 3.0;

fn noise_level(seed: u64) -> LumaLevel {
    let mut rng = Rng::new(seed);
    LumaLevel {
        width: SIDE,
        height: SIDE,
        pixels: (0..SIDE * SIDE)
            .map(|_| (1000.0 + SIGMA * rng.gaussian()) as f32)
            .collect(),
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: BufferPoint::new(0.0, 0.0),
    }
}

/// Оценка σ по остатку для подсказки «сдвиг на `fraction` пикселя уровня по обеим осям».
fn estimated_sigma(fraction: f64) -> f64 {
    let (reference, target) = (noise_level(5), noise_level(6));
    let shift_buffer = fraction * reference.buffer_px_per_pixel;
    let seed = TargetToReference::translation(shift_buffer, shift_buffer);
    // Внутренняя плитка с запасом от краёв: опорные точки всех пикселей внутри кадра.
    let tile = TileBounds {
        x_start: 8,
        x_end: SIDE as usize - 8,
        y_start: 8,
        y_end: SIDE as usize - 8,
    };
    let patch = TilePatch::build(&target, &reference, &tile, &seed);
    residual_noise_sigma(&reference, &patch, &TileFlow::START).expect("пикселей достаточно")
}

#[test]
fn residual_noise_estimate_is_unbiased_for_every_read_fraction() {
    for fraction in [0.0, 0.25, 0.5] {
        let ratio = estimated_sigma(fraction) / SIGMA;
        assert!(
            (ratio - 1.0).abs() < 0.05,
            "доля {fraction}: оценка {ratio:.3}·σ (ждали 1,00 ± 0,05)"
        );
    }
}

#[test]
fn degenerate_system_is_reported_instead_of_a_silent_zero_step() {
    // Опорный кадр ровный: градиентов нет, сдвиг не определён. Ступень обязана сказать «вырождена»,
    // а не вернуть пришедший сдвиг как будто сошлась.
    let flat = LumaLevel {
        pixels: vec![500.0; (SIDE * SIDE) as usize],
        ..noise_level(1)
    };
    let target = noise_level(2);
    let tile = TileBounds {
        x_start: 20,
        x_end: 60,
        y_start: 20,
        y_end: 60,
    };
    let patch = TilePatch::build(&target, &flat, &tile, &TargetToReference::IDENTITY);
    let limits = FlowIterationLimits {
        max_iterations: 12,
        convergence_level_px: 0.01,
    };
    let refinement = refine_on_level(&flat, &patch, TileFlow::START, limits, 1.0).expect("плитка в кадре");
    assert_eq!(refinement.ending, LevelEnding::SystemDegenerate);
}

#[test]
fn monotonic_drift_does_not_falsely_converge_even_with_small_steps() {
    // Пологий нелинейный профиль: на 2 итерациях шаг ~0,15 px идёт строго в одном направлении
    // (сдвиг 2,2 px слишком велик для одного линейного шага на волне частоты 0,7 рад/пикс):
    // без проверки разворота и сужения порога (0,25 → 0,10) плитка ложно считалась сошедшейся.
    let make_wave = |shift_x: f64| LumaLevel {
        pixels: (0..SIDE * SIDE)
            .map(|i| {
                let (x, y) = ((i % SIDE) as f64 + shift_x, (i / SIDE) as f64);
                (500.0 + 40.0 * (x * 0.7).sin() + 15.0 * (y * 0.15).cos()) as f32
            })
            .collect(),
        ..noise_level(1)
    };
    let reference = make_wave(0.0);
    let target = make_wave(2.2);
    let tile = TileBounds {
        x_start: 20,
        x_end: 60,
        y_start: 20,
        y_end: 60,
    };
    let patch = TilePatch::build(&target, &reference, &tile, &TargetToReference::IDENTITY);
    let limits = FlowIterationLimits {
        max_iterations: 2,
        convergence_level_px: 0.01,
    };
    let refinement = refine_on_level(&reference, &patch, TileFlow::START, limits, 0.0).expect("плитка в кадре");
    assert_eq!(
        refinement.ending,
        LevelEnding::IterationLimitReached,
        "монотонный дрейф без разворота не должен ложно сходиться"
    );
}

#[test]
fn kink_oscillation_damps_and_converges_cleanly() {
    // На зашумлённой границе целого пикселя поправка шума создаёт излом стоимости;
    // половинное демпфирование при развороте сходится быстро и точно на границу.
    let make_step_edge = |seed, shift_x: f64| {
        let mut rng = Rng::new(seed);
        LumaLevel {
            width: SIDE,
            height: SIDE,
            pixels: (0..SIDE * SIDE)
                .map(|i| {
                    let x = (i % SIDE) as f64 + shift_x;
                    let y = (i / SIDE) as f64;
                    let signal = 500.0 + 18.0 * (x * 0.25).sin() + 12.0 * (y * 0.2).cos();
                    (signal + 4.0 * rng.gaussian()) as f32
                })
                .collect(),
            buffer_px_per_pixel: 2.0,
            origin_in_buffer: BufferPoint::new(0.0, 0.0),
        }
    };
    let reference = make_step_edge(101, 0.0);
    let target = make_step_edge(102, 1.0);
    let tile = TileBounds {
        x_start: 20,
        x_end: 80,
        y_start: 20,
        y_end: 80,
    };
    let patch = TilePatch::build(&target, &reference, &tile, &TargetToReference::IDENTITY);
    let limits = FlowIterationLimits {
        max_iterations: 12,
        convergence_level_px: 0.01,
    };
    let refinement = refine_on_level(&reference, &patch, TileFlow::START, limits, 4.0).expect("плитка в кадре");
    assert_eq!(refinement.ending, LevelEnding::Converged);
    let dx = refinement.flow.offset_buffer_px.0 / 2.0;
    assert!((dx - 1.0).abs() < 0.15, "dx={dx}");
}
