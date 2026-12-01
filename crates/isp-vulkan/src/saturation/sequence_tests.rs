//! Тесты серии кадров (без GPU): кадры разные, кадр со сдвигом (2R, 0) — это кадр 0, сдвинутый на 2 пикселя (без
//! шума), шум несмещённый и с заданной дисперсией, факты шума в нормированных единицах, память серии.

use super::*;

const SIZE: PixelSize = PixelSize::new(128, 64);

fn noiseless(scene: SequenceScene) -> SequenceConfig {
    SequenceConfig {
        scene,
        noise: SequenceNoise::Off,
        ..SequenceConfig::default()
    }
}

fn sample(frame: &Raw10Frame, x: u32, y: u32) -> u16 {
    frame.samples[(y * frame.width + x) as usize]
}

#[test]
fn path_is_a_closed_circle_from_zero_with_an_exact_two_pixel_shift_halfway() {
    let config = SequenceConfig::default();
    assert_eq!(config.offset_of(0), PlaneShift::ZERO);
    assert_eq!(config.offset_of(config.frames / 2), PlaneShift { dx: 2.0, dy: 0.0 });
    assert_eq!(config.offset_of(config.frames), config.offset_of(0), "круг замкнут");
    // Шаги между соседями (и шаг «последний → первый») одинаковы по длине: скачка на круге нет.
    let step = |from: usize, to: usize| {
        let shift = PlaneShift::target_to_reference(config.offset_of(to), config.offset_of(from));
        f64::from(shift.dx).hypot(f64::from(shift.dy))
    };
    let first = step(0, 1);
    for frame in 1..=config.frames {
        assert!(
            (step(frame - 1, frame) - first).abs() < 0.01,
            "шаг {frame}: {}",
            step(frame - 1, frame)
        );
    }
    // Есть дробные сдвиги (не только целые).
    assert!((0..config.frames).any(|frame| config.offset_of(frame).dx.fract() != 0.0));
}

#[test]
fn frames_differ_and_the_halfway_frame_is_frame_zero_moved_by_two_pixels_without_noise() {
    for scene in [SequenceScene::Natural { seed: 3 }, SequenceScene::Probe] {
        let config = noiseless(scene);
        let frames = synthesize_sequence(&config, SIZE, 0).unwrap();
        assert_eq!(frames.len(), config.frames);
        // «Натура» гладкая: каждый дробный сдвиг даёт другой кадр. Пробник задан по ячейкам: без шума дробный сдвиг
        // внутри ячейки кадр не меняет (поэтому у серии пробника шум обязателен), меняет сдвиг на целую ячейку.
        let must_differ: Vec<usize> = match scene {
            SequenceScene::Natural { .. } => (1..config.frames).collect(),
            SequenceScene::Probe => vec![config.frames / 2],
        };
        for index in must_differ {
            assert_ne!(
                frames[index].samples, frames[0].samples,
                "{scene:?}: кадр {index} совпал с кадром 0"
            );
        }
        // Чётный целый сдвиг сохраняет цвет CFA: отсчёт (x, y) кадра N/2 = отсчёт (x + 2, y) кадра 0.
        let moved = &frames[config.frames / 2];
        for y in 0..SIZE.height {
            for x in 0..SIZE.width - 2 {
                assert_eq!(
                    sample(moved, x, y),
                    sample(&frames[0], x + 2, y),
                    "{scene:?} ({x}, {y})"
                );
            }
        }
    }
}

#[test]
fn sensor_noise_is_independent_per_frame_unbiased_and_has_the_configured_variance() {
    let clean = synthesize_sequence(&noiseless(SequenceScene::Natural { seed: 3 }), SIZE, 0).unwrap();
    let noisy_config = SequenceConfig {
        scene: SequenceScene::Natural { seed: 3 },
        ..SequenceConfig::default()
    };
    let noisy = synthesize_sequence(&noisy_config, SIZE, 0).unwrap();
    let SequenceNoise::Sensor(levels) = noisy_config.noise else {
        panic!("умолчание — шум сенсора");
    };
    let (mut sum, mut normalized_square_sum, mut count) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (clean_frame, noisy_frame) in clean.iter().zip(&noisy) {
        for (clean_code, noisy_code) in clean_frame.samples.iter().zip(&noisy_frame.samples) {
            let signal = f64::from(clean_code - SENSOR_BLACK_CODE);
            let variance = levels.shot_variance_per_code * signal + levels.read_sigma_codes.powi(2);
            let difference = f64::from(*noisy_code) - f64::from(*clean_code);
            sum += difference;
            normalized_square_sum += difference * difference / variance;
            count += 1.0;
        }
    }
    let mean = sum / count;
    let normalized_variance = normalized_square_sum / count;
    // 65 536 отсчётов: среднее около 0, дисперсия по модели около 1 (+ шаг округления 1/12 кода², он мал).
    assert!(mean.abs() < 0.1, "смещение шума {mean}");
    assert!(
        (normalized_variance - 1.0).abs() < 0.05,
        "дисперсия против модели {normalized_variance}"
    );
    // Шум независим между кадрами: у двух кадров с одним сдвигом (нет — с разными) остатки не совпадают.
    let residual = |frame: usize| -> Vec<i32> {
        noisy[frame]
            .samples
            .iter()
            .zip(&clean[frame].samples)
            .map(|(noisy_code, clean_code)| i32::from(*noisy_code) - i32::from(*clean_code))
            .collect()
    };
    assert_ne!(residual(0), residual(1));
}

#[test]
fn noise_facts_are_the_same_levels_in_normalized_sensor_units() {
    let facts = SensorNoiseLevels::DEFAULT.in_normalized_units();
    let span = f64::from(SENSOR_WHITE_CODE - SENSOR_BLACK_CODE);
    // В средних тонах (s = 0,5): дисперсия в кодах = дисперсия в нормированных единицах × размах².
    let signal_codes = 0.5 * span;
    let in_codes = SensorNoiseLevels::DEFAULT.shot_variance_per_code * signal_codes + 4.0;
    let from_facts = (f64::from(facts.shot_variance_per_unit) * 0.5 + f64::from(facts.read_variance)) * span * span;
    assert!(
        (in_codes - from_facts).abs() / in_codes < 1e-5,
        "{in_codes} против {from_facts}"
    );
    assert_eq!(SequenceNoise::Off.facts().read_variance, 0.0);
}

#[test]
fn exposure_step_scales_light_from_its_frame_and_frame_zero_returns_to_the_start() {
    let config = SequenceConfig {
        path_radius_px: 0.0,
        exposure: SequenceExposure::StepAt(ExposureStep {
            first_frame: 4,
            ratio: 0.5,
        }),
        ..noiseless(SequenceScene::Natural { seed: 3 })
    };
    let frames = synthesize_sequence(&config, SIZE, 0).unwrap();
    assert_eq!(
        frames[1].samples, frames[0].samples,
        "сцена стоит, шума нет, экспозиция та же"
    );
    let above_black = |frame: &Raw10Frame| -> f64 {
        frame
            .samples
            .iter()
            .map(|code| f64::from(code - SENSOR_BLACK_CODE))
            .sum()
    };
    let ratio = above_black(&frames[4]) / above_black(&frames[0]);
    assert!((ratio - 0.5).abs() < 0.01, "свет кадра ступени: {ratio}");
    assert_eq!(config.exposure.relative_to_start(3), 1.0);
    assert_eq!(config.exposure.relative_to_start(7), 0.5);
}

#[test]
fn memory_is_frames_times_raw10_frame_bytes_and_bad_configs_are_refused() {
    let config = SequenceConfig::default();
    assert_eq!(
        config.gpu_bytes(PixelSize::new(4096, 3072), 0),
        8 * 5120 * 3072,
        "8 кадров RAW10 4096×3072"
    );
    let frames = synthesize_sequence(&config, SIZE, 0).unwrap();
    assert_eq!(
        frames.iter().map(|frame| frame.bytes.len() as u64).sum::<u64>(),
        config.gpu_bytes(SIZE, 0)
    );
    for bad in [
        SequenceConfig { frames: 1, ..config },
        SequenceConfig {
            path_radius_px: f32::NAN,
            ..config
        },
        SequenceConfig {
            exposure: SequenceExposure::StepAt(ExposureStep {
                first_frame: 0,
                ratio: 2.0,
            }),
            ..config
        },
    ] {
        assert!(
            matches!(bad.validate(), Err(SaturationWorkError::InvalidConfig { .. })),
            "{bad:?}"
        );
    }
}
