//! Паритет GPU ↔ эталон CPU (`denoise-model`, источник истины) по короткой последовательности кадров: все четыре
//! раскладки, обе точности памяти, все способы выборки, дробный сдвиг между кадрами, смена экспозиции посреди
//! серии, обрезанные блики, тени с отрицательными значениями, движущийся предмет.
//!
//! Сверка пошаговая: эталон каждого кадра складывает с памятью, ПРОЧИТАННОЙ с GPU после прошлого кадра (в её
//! точности). Так допуск — ошибка одного кадра, а не накопленная за серию разница точности хранения.
//!
//! Допуски:
//! * выход: `|Δ| ≤ 2·10⁻⁶ + 4·10⁻⁶·|v|` — f32 шейдера против f64 эталона (выборка, `m·g·r`, сложение);
//!   у общей гомографии координата точки в f32 — `5·10⁻⁵`;
//! * значения памяти: F32 — тот же допуск, F16 — один шаг `f16` у значения эталона (округление RTE и
//!   «половина шага» по-разному у CPU и GPU);
//! * карта накопления: один шаг `f16`; метки насыщения — точно; не-числа — нарушение при любом допуске.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "падение — способ сообщить о провале теста"
)]

mod support;

use denoise_model::{
    BoxWidth, ClampParams, ClampShadowLevel, ClampStrength, CountDropThreshold, FrameAlignment, HistorySampler,
    NoiseCheckParams, ShadowBoxWidth, TemporalVariant,
};
use denoise_vulkan::ablation::TemporalAblation;
use denoise_vulkan::layout::round_to_f16;
use denoise_vulkan::{HistoryPrecision, TemporalOutcome};
use isp_model::cfa::BayerPattern;
use support::lens_map::steep_map;
use support::{
    Bench, LAYOUTS, Shading, exposure, homography, marks, noise_model_at_iso, shift, temporal_params, thresholds,
};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FRAMES: u64 = 8;
/// Кадр, с которого экспозиция вдвое больше (ISO 100 → 200).
const EXPOSURE_STEP_FRAME: u64 = 4;

/// Сдвиг камеры за кадр (двоичные доли пикселя: веса выборки точны и в f32).
const SHIFT: (f64, f64) = (0.25, -0.75);

/// Линейная сцена (доля белого при g = 1) кадра `frame`: гладкая фактура, обрезанный блик, тёмная полоса у
/// чёрного, движущийся предмет. Сцена едет на `SHIFT` за кадр — точка `p` кадра `k` была в `p + SHIFT` кадра k − 1.
fn scene(x: u32, y: u32, frame: u64, camera_shift: (f64, f64)) -> f64 {
    let scene_x = f64::from(x) + 0.5 + frame as f64 * camera_shift.0;
    let scene_y = f64::from(y) + 0.5 + frame as f64 * camera_shift.1;
    let exposure_gain = if frame >= EXPOSURE_STEP_FRAME { 2.0 } else { 1.0 };
    let object_left = 20.0 + 3.0 * frame as f64;
    let linear = if (40.0..52.0).contains(&scene_x) && (10.0..20.0).contains(&scene_y) {
        // Блик: обрезан при обеих экспозициях.
        1.2
    } else if scene_y < 6.0 && scene_x >= 12.0 {
        // Полутона у белого: после баланса и виньетирования одни цвета обрезаны, другие нет, и при своём белом точки
        // (карта) граница обрезки идёт по кадру, а не по одному уровню.
        0.8
    } else if scene_x < 10.0 {
        // Тени: шум делает часть значений отрицательными.
        0.002
    } else if (object_left..object_left + 6.0).contains(&f64::from(x)) && (30..40).contains(&y) {
        // Предмет едет сам по себе (не с камерой): память на нём и за ним отбрасывается.
        0.45
    } else {
        0.12 + 0.06 * (scene_x * 0.45).sin() * (scene_y * 0.3).cos()
    };
    linear * exposure_gain
}

/// Наибольшее нарушение допуска по плоскости: `(индекс, gpu, cpu)` или `None`.
fn worst(gpu: &[f32], cpu: &[f32], tolerance: impl Fn(f32) -> f32) -> Option<(usize, f32, f32)> {
    let mut worst = None;
    let mut worst_excess = 0.0f32;
    for (index, (gpu_value, cpu_value)) in gpu.iter().zip(cpu).enumerate() {
        if !gpu_value.is_finite() || !cpu_value.is_finite() {
            return Some((index, *gpu_value, *cpu_value));
        }
        let excess = (gpu_value - cpu_value).abs() - tolerance(*cpu_value);
        if excess > worst_excess {
            worst_excess = excess;
            worst = Some((index, *gpu_value, *cpu_value));
        }
    }
    worst
}

fn f32_tolerance(value: f32) -> f32 {
    2e-6 + 4e-6 * value.abs()
}

/// Шаг `f16` у значения (`2^(e − 10)`, у денормалей `2^−24`).
fn f16_step(value: f32) -> f32 {
    let exponent = value.abs().max(f32::MIN_POSITIVE).log2().floor().max(-14.0) as i32;
    2f32.powi(exponent - 10)
}

/// Что сверяем: раскладка, точность, выборка, вариант и смысл плоскости.
struct ParityCase {
    pattern: BayerPattern,
    precision: HistoryPrecision,
    sampler: HistorySampler,
    variant: TemporalVariant,
    shading: Shading,
    /// Сколько кадров должно накопиться хотя бы где-то к концу серии (сложение настоящее). Сила < 1 ограничивает
    /// счёт сверху: при силе `s` он сходится к `1 / (1 − s)`.
    peak_count: f32,
    /// Опыт стенда над шейдером (у продуктовых случаев — `TemporalAblation::NONE`).
    ablation: TemporalAblation,
}

impl ParityCase {
    /// Кандидат 1 без виньетирования (обрезка одна на кадр).
    fn noise_check(pattern: BayerPattern, precision: HistoryPrecision, sampler: HistorySampler) -> Self {
        Self {
            pattern,
            precision,
            sampler,
            variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
            shading: Shading::NotApplied,
            peak_count: 5.0,
            ablation: TemporalAblation::None,
        }
    }

    /// Кандидат 2 без виньетирования.
    fn clamp(pattern: BayerPattern, precision: HistoryPrecision, sampler: HistorySampler) -> Self {
        Self {
            variant: TemporalVariant::NeighbourhoodClamp(ClampParams::default()),
            ..Self::noise_check(pattern, precision, sampler)
        }
    }
}

/// Прогнать серию и сверить каждый кадр. `output_tolerance` — допуск выхода. Возвращает слой после серии (для
/// проверок сверх паритета) или `None`, если GPU нет.
fn run_parity(
    case: &ParityCase,
    alignment_of: impl Fn(u64) -> FrameAlignment,
    camera_shift: (f64, f64),
    output_tolerance: impl Fn(f32) -> f32 + Copy,
) -> Option<Bench> {
    let ParityCase {
        pattern,
        precision,
        sampler,
        variant,
        ablation,
        ..
    } = *case;
    let mut bench = Bench::with_ablation(
        WIDTH,
        HEIGHT,
        pattern,
        precision,
        variant,
        temporal_params(16.0, sampler),
        &case.shading,
        ablation,
    )?;
    let mut gpu_memory = None;
    let mut folds = 0;
    for frame in 0..FRAMES {
        let iso_scale = if frame >= EXPOSURE_STEP_FRAME { 2.0 } else { 1.0 };
        let model = noise_model_at_iso(iso_scale);
        let values = bench.noisy_frame(&model, 1000 + frame, |x, y| scene(x, y, frame, camera_shift));
        let facts = bench.facts(thresholds(model), alignment_of(frame), exposure(100 * iso_scale as u32));
        let gpu = bench.run_gpu(&values, &facts).unwrap();
        let cpu = bench.run_cpu(&values, &facts, gpu_memory.as_ref());
        let label = format!("{variant:?} {pattern:?} {precision:?} {sampler:?} кадр {frame}");
        if let TemporalOutcome::Folded { .. } = bench.denoiser.last_outcome() {
            folds += 1;
        }
        assert_eq!(
            worst(&gpu.output, cpu.output.values(), output_tolerance),
            None,
            "выход: {label}"
        );
        let cpu_values = cpu.memory.linear_values().values();
        let memory_violation = match precision {
            HistoryPrecision::F32 => worst(gpu.memory.linear_values().values(), cpu_values, output_tolerance),
            HistoryPrecision::F16 => {
                let rounded: Vec<f32> = cpu_values.iter().map(|value| round_to_f16(*value)).collect();
                worst(gpu.memory.linear_values().values(), &rounded, f16_step)
            }
        };
        assert_eq!(memory_violation, None, "память: {label}");
        assert_eq!(
            worst(gpu.memory.counts().counts(), cpu.memory.counts().counts(), f16_step),
            None,
            "карта накопления: {label}"
        );
        assert_eq!(marks(&gpu.memory), marks(&cpu.memory), "метки насыщения: {label}");
        gpu_memory = Some(gpu.memory);
        bench.advance();
    }
    // Серия не выродилась в «всё начинается заново»: после первого кадра каждый кадр сложен (смена экспозиции
    // памяти не сбрасывает).
    assert_eq!(folds, FRAMES - 1, "{variant:?} {pattern:?} {precision:?}");
    // И сложение настоящее: где-то память копилась все кадры, а где-то (предмет, блик) отброшена.
    let counts = gpu_memory.expect("кадры были").counts().counts().to_vec();
    let most = counts.iter().copied().fold(0.0f32, f32::max);
    let least = counts.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(
        most >= case.peak_count && least == 1.0,
        "{variant:?} {pattern:?} {precision:?}: карта {least}…{most}"
    );
    support::assert_no_validation_errors(&bench.context);
    Some(bench)
}

#[test]
fn every_layout_and_precision_matches_the_cpu_reference_under_shift_exposure_change_and_clipping() {
    for (pattern, _) in LAYOUTS {
        for precision in HistoryPrecision::ALL {
            run_parity(
                &ParityCase::noise_check(pattern, precision, HistorySampler::Bilinear),
                |_| shift(SHIFT.0, SHIFT.1),
                SHIFT,
                f32_tolerance,
            );
        }
    }
}

/// Опыты стенда, обещающие прежний ответ (`TemporalAblation::keeps_results`), сходятся с эталоном CPU так же, как
/// продукт: оба кандидата, все выборки, сдвиг, неподвижная камера и общая гомография; с настоящей картой
/// виньетирования и обрезкой «своя в каждой точке» — там, где опыт меняет путь усиления.
#[test]
fn result_preserving_ablations_match_the_cpu_reference() {
    // Опыты стенда с прежним ответом (остальные меняют ответ ради цены и с эталоном не сверяются).
    for ablation in [TemporalAblation::SquareCellWorkgroup] {
        assert!(ablation.keeps_results());
        for sampler in [
            HistorySampler::Nearest,
            HistorySampler::Bilinear,
            HistorySampler::CatmullRom,
        ] {
            for case in [
                ParityCase::noise_check(BayerPattern::GRBG, HistoryPrecision::F16, sampler),
                ParityCase::clamp(BayerPattern::RGGB, HistoryPrecision::F16, sampler),
            ] {
                let case = ParityCase { ablation, ..case };
                run_parity(&case, |_| shift(SHIFT.0, SHIFT.1), SHIFT, f32_tolerance);
                run_parity(&case, |_| FrameAlignment::AssumedStatic, (0.0, 0.0), f32_tolerance);
                // Общая гомография: у отсчётов разные дроби, в том числе у края подсетки.
                let matrix = [[1.002, -0.005, 0.31], [0.005, 1.002, -0.43], [1.0e-5, -2.0e-5, 1.0]];
                run_parity(
                    &case,
                    |_| homography(matrix),
                    (0.0, 0.0),
                    |value| 5e-5 + 5e-5 * value.abs(),
                );
                let shaded = ParityCase {
                    shading: Shading::Map(steep_map()),
                    ..case
                };
                if let Some(bench) = run_parity(&shaded, |_| shift(SHIFT.0, SHIFT.1), SHIFT, f32_tolerance) {
                    assert_clip_varies_and_matters(&bench);
                }
            }
        }
    }
}

#[test]
fn every_sampler_matches_the_cpu_reference() {
    for sampler in [HistorySampler::Nearest, HistorySampler::CatmullRom] {
        for precision in HistoryPrecision::ALL {
            run_parity(
                &ParityCase::noise_check(BayerPattern::GRBG, precision, sampler),
                |_| shift(SHIFT.0, SHIFT.1),
                SHIFT,
                f32_tolerance,
            );
        }
    }
}

#[test]
fn assumed_static_camera_reads_memory_exactly_and_matches() {
    run_parity(
        &ParityCase::noise_check(BayerPattern::BGGR, HistoryPrecision::F32, HistorySampler::CatmullRom),
        |_| FrameAlignment::AssumedStatic,
        (0.0, 0.0),
        f32_tolerance,
    );
}

#[test]
fn general_homography_matches_within_the_f32_coordinate_bound() {
    // Поворот ≈ 0,3°, масштаб 1,002 и лёгкая проективная часть вокруг центра кадра.
    let matrix = [[1.002, -0.005, 0.31], [0.005, 1.002, -0.43], [1.0e-5, -2.0e-5, 1.0]];
    run_parity(
        &ParityCase::noise_check(BayerPattern::RGGB, HistoryPrecision::F16, HistorySampler::CatmullRom),
        |_| homography(matrix),
        (0.0, 0.0),
        |value| 5e-5 + 5e-5 * value.abs(),
    );
}

/// Обрезка своя в каждой точке (основа тона с «своим белым точки», настоящая неоднородная карта виньетирования):
/// эталон спрашивает уровень у каждого отсчёта, как шейдер (`plane_clip_level`), — и сходится с ним там, где обрезка
/// меняется по кадру. Сцена проверена на различимость: при одном уровне на кадр часть отсчётов легла бы иначе.
#[test]
fn per_point_clip_and_real_lens_shading_match_the_cpu_reference() {
    for variant in [
        TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
        TemporalVariant::NeighbourhoodClamp(ClampParams::default()),
    ] {
        for precision in HistoryPrecision::ALL {
            let case = ParityCase {
                shading: Shading::Map(steep_map()),
                variant,
                ..ParityCase::noise_check(BayerPattern::GBRG, precision, HistorySampler::Bilinear)
            };
            let Some(bench) = run_parity(&case, |_| shift(SHIFT.0, SHIFT.1), SHIFT, f32_tolerance) else {
                return;
            };
            assert_clip_varies_and_matters(&bench);
        }
    }
}

/// Обрезка меняется по кадру, и по своему уровню часть отсчётов сцены классифицируется иначе, чем по уровню угла.
fn assert_clip_varies_and_matters(bench: &Bench) {
    let model = noise_model_at_iso(1.0);
    let values = bench.noisy_frame(&model, 1000, |x, y| scene(x, y, 0, SHIFT));
    let corner = bench.clip_level(0, 0);
    let (mut lowest, mut highest, mut differ, mut clipped) = (f32::INFINITY, 0.0f32, 0usize, 0usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let level = bench.clip_level(x, y);
            let value = values[(y * WIDTH + x) as usize];
            lowest = lowest.min(level);
            highest = highest.max(level);
            clipped += usize::from(value >= level);
            differ += usize::from((value >= level) != (value >= corner));
        }
    }
    assert!(highest > 1.3 * lowest, "обрезка почти одна: {lowest}…{highest}");
    assert!(
        clipped > 50 && differ > 50,
        "обрезано {clipped}, иначе по углу {differ}"
    );
}

/// Кандидат 2 «зажим к окрестности» (режим шва «чтение соседей»): тот же паритет — все раскладки и обе точности при
/// дробном сдвиге, смене экспозиции, обрезке, тенях с отрицательными значениями и движущемся предмете.
#[test]
fn clamp_every_layout_and_precision_matches_the_cpu_reference() {
    for (pattern, _) in LAYOUTS {
        for precision in HistoryPrecision::ALL {
            run_parity(
                &ParityCase::clamp(pattern, precision, HistorySampler::Bilinear),
                |_| shift(SHIFT.0, SHIFT.1),
                SHIFT,
                f32_tolerance,
            );
        }
    }
}

#[test]
fn clamp_every_sampler_static_camera_and_homography_match_the_cpu_reference() {
    for sampler in [HistorySampler::Nearest, HistorySampler::CatmullRom] {
        for precision in HistoryPrecision::ALL {
            run_parity(
                &ParityCase::clamp(BayerPattern::GRBG, precision, sampler),
                |_| shift(SHIFT.0, SHIFT.1),
                SHIFT,
                f32_tolerance,
            );
        }
    }
    run_parity(
        &ParityCase::clamp(BayerPattern::BGGR, HistoryPrecision::F32, HistorySampler::CatmullRom),
        |_| FrameAlignment::AssumedStatic,
        (0.0, 0.0),
        f32_tolerance,
    );
    let matrix = [[1.002, -0.005, 0.31], [0.005, 1.002, -0.43], [1.0e-5, -2.0e-5, 1.0]];
    run_parity(
        &ParityCase::clamp(BayerPattern::RGGB, HistoryPrecision::F16, HistorySampler::CatmullRom),
        |_| homography(matrix),
        (0.0, 0.0),
        |value| 5e-5 + 5e-5 * value.abs(),
    );
}

/// Ручки кандидата 2 доходят до шейдера каждая на своё место: пять разных значений не по умолчанию (множитель теней
/// ≠ 1, поэтому и уровень теней из второй строки ручек меняет коробку в тёмной полосе сцены).
#[test]
fn clamp_non_default_knobs_reach_the_shader_in_their_places() {
    let knobs = ClampParams {
        strength: ClampStrength::new(0.75).unwrap(),
        box_width: BoxWidth::new(1.5).unwrap(),
        count_drop: CountDropThreshold::new(0.5).unwrap(),
        shadow_box_width: ShadowBoxWidth::new(0.5).unwrap(),
        shadow_level: ClampShadowLevel::new(0.1).unwrap(),
    };
    for precision in HistoryPrecision::ALL {
        let case = ParityCase {
            variant: TemporalVariant::NeighbourhoodClamp(knobs),
            // Сила 0,75: предел счёта 4, за 7 сложений — ≈ 3,6.
            peak_count: 3.5,
            ..ParityCase::clamp(BayerPattern::RGGB, precision, HistorySampler::Bilinear)
        };
        run_parity(&case, |_| shift(SHIFT.0, SHIFT.1), SHIFT, f32_tolerance);
    }
}
