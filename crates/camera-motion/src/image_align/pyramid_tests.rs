//! Тесты пирамиды яркости: числа сверяются с ручным подсчётом на маленьком кадре.

use super::{LumaPyramid, MosaicOrigin, MosaicView};
use crate::answer::ImageFailure;
use crate::config::{ImageAlignConfig, MotionConfig};
use crate::config_validation::ImageAlignConfigError;
use crate::units::BufferPoint;

/// Настройки по умолчанию с `levels` уровнями (последний уровень уточнения — нулевой).
fn levels_config(levels: u32) -> ImageAlignConfig {
    ImageAlignConfig {
        levels,
        finest_level: 0,
        ..MotionConfig::default().image
    }
}

/// Кадр 4×4 с шагом строки 6: два отсчёта «мусора» (999) в конце каждой строки не должны попасть в сумму.
fn small_samples_with_padding() -> Vec<u16> {
    vec![
        10, 11, 12, 13, 999, 999, //
        14, 15, 16, 17, 999, 999, //
        18, 19, 20, 21, 999, 999, //
        22, 23, 24, 25, 999, 999,
    ]
}

fn view(samples: &[u16], width: u32, height: u32, row_stride: u32, black: f32) -> MosaicView<'_> {
    MosaicView {
        samples,
        width,
        height,
        row_stride,
        black_level: [black; 4],
        origin: MosaicOrigin::BUFFER_CORNER,
    }
}

#[test]
fn base_level_is_square_sum_minus_black_and_skips_stride_padding() {
    let samples = small_samples_with_padding();
    let mosaic = MosaicView {
        black_level: [1.0, 2.0, 3.0, 4.0],
        ..view(&samples, 4, 4, 6, 0.0)
    };

    let pyramid = LumaPyramid::from_mosaic(mosaic, &levels_config(1)).expect("пирамида строится");

    let base = pyramid.level(0).expect("уровень 0");
    // Сумма квадрата минус сумма его чёрных (1+2+3+4 = 10).
    assert_eq!((base.width, base.height), (2, 2));
    assert_eq!(base.pixels, vec![40.0, 48.0, 72.0, 80.0]);
    assert_eq!(base.buffer_px_per_pixel, 2.0);
}

#[test]
fn coarser_levels_average_two_by_two_and_double_the_scale() {
    let samples = small_samples_with_padding();
    let pyramid = LumaPyramid::from_mosaic(view(&samples, 4, 4, 6, 2.5), &levels_config(2)).expect("пирамида строится");

    assert_eq!(pyramid.level_count(), 2);
    let coarse = pyramid.level(1).expect("уровень 1");
    // Уровень 0: 50−10, 58−10, 82−10, 90−10 = 40, 48, 72, 80; среднее = 60.
    assert_eq!((coarse.width, coarse.height), (1, 1));
    assert_eq!(coarse.pixels, vec![60.0]);
    assert_eq!(coarse.buffer_px_per_pixel, 4.0);
    assert!(pyramid.level(2).is_none());
}

#[test]
fn negative_values_below_black_are_kept_not_clamped() {
    // Сумма 1+2+3+4 = 10, чёрный 4·5 = 20: тень ниже чёрного обязана остаться −10, а не 0.
    let samples = [1_u16, 2, 3, 4];
    let pyramid = LumaPyramid::from_mosaic(view(&samples, 2, 2, 2, 5.0), &levels_config(1)).expect("пирамида строится");

    assert_eq!(pyramid.level(0).expect("уровень 0").pixels, vec![-10.0]);
}

#[test]
fn odd_level_size_drops_the_last_row_and_column() {
    // 12×8 мозаика → 6×4 → 3×2 → 1×1 (из трёх столбцов среднее берёт два, третий отброшен).
    let samples: Vec<u16> = (0..96).map(|index| (index % 12) as u16).collect();
    let pyramid =
        LumaPyramid::from_mosaic(view(&samples, 12, 8, 12, 0.0), &levels_config(3)).expect("пирамида строится");

    let sizes: Vec<(u32, u32)> = (0..3)
        .map(|index| {
            pyramid
                .level(index)
                .map(|level| (level.width, level.height))
                .expect("уровень")
        })
        .collect();
    assert_eq!(sizes, vec![(6, 4), (3, 2), (1, 1)]);
    // Отсчёт равен номеру столбца x. Уровень 0: 2·(2i + 2i+1) = 8i+2 → 2, 10, 18, 26, 34, 42.
    // Уровень 1: средние пар → 6, 22, 38. Уровень 2: среднее первых двух (6 и 22) = 14, третий отброшен.
    assert_eq!(pyramid.level(1).expect("уровень 1").pixels[..3], [6.0, 22.0, 38.0]);
    assert_eq!(pyramid.level(2).expect("уровень 2").pixels, vec![14.0]);
}

#[test]
fn invalid_frame_descriptions_are_rejected_explicitly() {
    let samples = vec![0_u16; 64];
    let cases = [
        ("нечётная ширина", view(&samples, 5, 4, 8, 0.0), 1),
        ("нечётная высота", view(&samples, 4, 5, 8, 0.0), 1),
        ("нулевая ширина", view(&samples, 0, 4, 8, 0.0), 1),
        ("нулевая высота", view(&samples, 4, 0, 8, 0.0), 1),
        ("шаг меньше ширины", view(&samples, 8, 4, 6, 0.0), 1),
        ("срез короче кадра", view(&samples[..30], 8, 4, 8, 0.0), 1),
        ("уровней больше, чем помещается", view(&samples, 8, 4, 8, 0.0), 4),
    ];
    for (name, mosaic, levels) in cases {
        assert_eq!(
            LumaPyramid::from_mosaic(mosaic, &levels_config(levels)),
            Err(ImageFailure::FrameTooSmall),
            "{name}"
        );
    }
}

#[test]
fn last_row_needs_no_trailing_stride() {
    // Длина ровно (высота−1)·шаг + ширина: хвост шага последней строки не требуется.
    let samples = vec![1_u16; 3 * 6 + 4];
    assert!(LumaPyramid::from_mosaic(view(&samples, 4, 4, 6, 0.0), &levels_config(1)).is_ok());
}

#[test]
fn zero_levels_is_an_invalid_setting_not_a_small_frame() {
    let samples = vec![0_u16; 64];
    assert_eq!(
        LumaPyramid::from_mosaic(view(&samples, 8, 4, 8, 0.0), &levels_config(0)),
        Err(ImageFailure::InvalidSettings(
            ImageAlignConfigError::FinestLevelOutsidePyramid {
                finest_level: 0,
                levels: 0
            }
        ))
    );
}

#[test]
fn mosaic_origin_moves_every_level_in_buffer_coordinates() {
    let samples = vec![100_u16; 16 * 16];
    let mosaic = MosaicView {
        origin: MosaicOrigin { left: 64, top: 32 },
        ..view(&samples, 16, 16, 16, 0.0)
    };
    let pyramid = LumaPyramid::from_mosaic(mosaic, &levels_config(3)).expect("пирамида строится");
    for index in 0..3 {
        let level = pyramid.level(index).expect("уровень есть");
        assert_eq!(level.origin_in_buffer, BufferPoint::new(64.0, 32.0), "уровень {index}");
        // Центр первого пикселя уровня — начало плюс полпикселя уровня в буфере.
        let half = level.buffer_px_per_pixel / 2.0;
        assert_eq!(
            level.pixel_center_in_buffer(0, 0),
            BufferPoint::new(64.0 + half, 32.0 + half)
        );
        assert_eq!(
            level.buffer_to_index(BufferPoint::new(64.0 + half, 32.0 + half)),
            (0.0, 0.0)
        );
    }
}

#[test]
fn tile_noise_is_measured_once_at_build_for_the_configured_grid() {
    // Мозаика 96×64 с шахматным «шумом» ±3 отсчёта: у каждой плитки шум заметно выше пола 0,58.
    let samples: Vec<u16> = (0..96 * 64)
        .map(|index| if (index / 2 + index / 192) % 2 == 0 { 100 } else { 106 })
        .collect();
    let config = levels_config(2);
    let pyramid = LumaPyramid::from_mosaic(view(&samples, 96, 64, 96, 0.0), &config).expect("пирамида строится");
    assert!(pyramid.is_built_for(&config));
    let other_grid = ImageAlignConfig {
        tile_columns: 3,
        ..config
    };
    assert!(!pyramid.is_built_for(&other_grid), "сетка другая — шум плиток не тот");
    let sigmas: Vec<f64> = (0..24).map(|index| pyramid.tile_noise_sigma(index)).collect();
    assert!(sigmas.iter().all(|&sigma| sigma > 1.0), "{sigmas:?}");
}
