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
