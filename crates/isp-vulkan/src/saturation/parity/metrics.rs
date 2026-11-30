//! Числа сверки картинки GPU с эталоном: max |Δ|, доля пикселей хуже 1 LSB, ошибка математики сверх шага хранения и
//! пиксели с не-числом в разнице (отдельный исход меры, см. [`Parity::nan_pixels`]).

use gpu_vulkan::storage_image::StorageImageFormat;

use super::allowance::{ErrorAllowance, ONE_LSB};
use super::ruler::ParityError;

/// Паритет GPU против эталона (числа, без вердикта; вердикт одного формата — [`Parity::math_violations`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Parity {
    /// max |Δ| по всем каналам (каналы с не-числом в разнице сюда не входят — они в [`Self::nan_pixels`]).
    pub max_abs: f32,
    /// Доля пикселей, где хоть один канал отличается больше 1 LSB 10-битного выхода.
    pub over_one_lsb: f64,
    /// max(|Δ| − шаг хранения) — то, что НЕ объясняется форматом картинки: ошибка математики GPU.
    /// Шаг хранения — см. [`storage_step`].
    pub math_excess: f32,
    /// Пиксели, где разница хоть одного канала RGB — не-число (NaN в картинке GPU, в эталоне или `∞ − ∞`).
    /// `None` — таких пикселей нет. Это отдельный исход меры, а не большая Δ: NaN не сравним ни с каким допуском,
    /// поэтому [`Self::math_violations`] считает его нарушением при ЛЮБОМ [`ErrorAllowance`].
    pub nan_pixels: Option<NanPixels>,
}

/// Где и сколько пикселей с не-числом в разнице (см. [`Parity::nan_pixels`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NanPixels {
    /// Сколько таких пикселей (всегда > 0).
    pub count: usize,
    /// Столбец первого такого пикселя (обход построчно), для сообщения.
    pub first_x: u32,
    /// Строка первого такого пикселя.
    pub first_y: u32,
}

impl Parity {
    /// Нарушения одного формата хранения `label` по ошибке математики (пусто — формат прошёл): не-число в разнице —
    /// нарушение всегда (допуск его не прощает), ошибка сверх шага хранения — если больше `allowance`.
    ///
    /// Это общая мера вердикта и для линейки ([`super::ParityMeasure::math_violations`]), и для тестов стадий на ПК:
    /// правило «NaN — провал» живёт в одном месте.
    pub fn math_violations(&self, label: &str, allowance: ErrorAllowance) -> Vec<String> {
        let tolerance = allowance.math_excess();
        let mut found = Vec::new();
        if let Some(nan) = self.nan_pixels {
            found.push(format!(
                "{label}: не-число в {} пикс., первый ({}, {})",
                nan.count, nan.first_x, nan.first_y
            ));
        }
        if self.math_excess > tolerance {
            found.push(format!(
                "{label}: ошибка математики {:.3e} > {tolerance:e}",
                self.math_excess
            ));
        }
        found
    }
}

/// Шаг хранения значения `value` в формате картинки: fp16 — один ULP fp16 у значения эталона (драйвер вправе
/// округлять к нулю при записи в картинку), 10 бит UNORM — полшага 1/2046 (округление к ближайшему).
pub fn storage_step(format: StorageImageFormat, value: f32) -> f32 {
    match format {
        StorageImageFormat::Rgba16Float => {
            let magnitude = value.abs().max(f32::from_bits(0x3880_0000)); // 2^-14: нормальные fp16
            // ULP fp16 = 2^(экспонента − 10).
            2.0_f32.powi(magnitude.log2().floor() as i32 - 10)
        }
        StorageImageFormat::A2B10G10R10Unorm => 0.5 / 1023.0,
    }
}

/// Сверяет пиксели GPU (`gpu_pixels`, RGBA, построчно) с эталоном `reference` (RGB, те же размеры).
///
/// Размеры обязаны совпасть: иначе числа были бы про разные картинки, и это явная ошибка, а не «паритет плохой».
/// Не-число в разнице — не ошибка измерения, а его исход: оно считается в [`Parity::nan_pixels`], остальные меры
/// считаются по числовым каналам (на обычных кадрах — те же числа бит в бит, что и до учёта не-чисел).
pub fn compare_with_reference(
    gpu_pixels: &[[f32; 4]],
    gpu_size: (u32, u32),
    format: StorageImageFormat,
    reference: &[[f32; 3]],
    reference_size: (u32, u32),
) -> Result<Parity, ParityError> {
    if gpu_size != reference_size || gpu_pixels.len() != reference.len() {
        return Err(ParityError::SizeMismatch {
            gpu: gpu_size,
            reference: reference_size,
        });
    }
    let mut max_abs = 0.0_f32;
    let mut math_excess = 0.0_f32;
    let mut over = 0_usize;
    let mut nan_pixels: Option<NanPixels> = None;
    for (index, (gpu_pixel, reference_pixel)) in gpu_pixels.iter().zip(reference).enumerate() {
        let mut worst = 0.0_f32;
        let mut has_nan = false;
        // Сравниваются только RGB: альфа у эталона нет, и в картинку для показа она не идёт.
        for channel in 0..3 {
            let difference = (gpu_pixel[channel] - reference_pixel[channel]).abs();
            // NaN в разнице (с любой стороны или ∞ − ∞) — отдельный исход. `f32::max` молча выбросил бы его, и
            // кадр с NaN выглядел бы идеальным; поэтому он считается здесь явно. Бесконечность против числа
            // остаётся в max |Δ| как огромная разница — так её и видно.
            if difference.is_nan() {
                has_nan = true;
                continue;
            }
            worst = worst.max(difference);
            let step = storage_step(format, reference_pixel[channel]);
            math_excess = math_excess.max(difference - step);
        }
        if has_nan {
            nan_pixels = Some(count_nan_pixel(nan_pixels, index, gpu_size.0));
        }
        max_abs = max_abs.max(worst);
        if worst > ONE_LSB {
            over += 1;
        }
    }
    Ok(Parity {
        max_abs,
        over_one_lsb: over as f64 / reference.len().max(1) as f64,
        math_excess: math_excess.max(0.0),
        nan_pixels,
    })
}

/// Добавляет пиксель с номером `index` (построчно, ширина `width`) к счёту не-чисел: первый запоминает место.
fn count_nan_pixel(found: Option<NanPixels>, index: usize, width: u32) -> NanPixels {
    match found {
        Some(nan) => NanPixels {
            count: nan.count + 1,
            ..nan
        },
        None => {
            // Ширина > 0: размеры совпали с эталоном, а пиксель существует. Номер пикселя влезает в u32: картинка
            // линейки — u32 × u32.
            let index = index as u64;
            let width = u64::from(width.max(1));
            NanPixels {
                count: 1,
                first_x: (index % width) as u32,
                first_y: (index / width) as u32,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_bit_step_is_half_a_code_and_fp16_step_is_one_ulp_of_the_reference_value() {
        assert_eq!(storage_step(StorageImageFormat::A2B10G10R10Unorm, 0.7), 0.5 / 1023.0);
        // 0,5 лежит в [0,5; 1): ULP fp16 = 2^(−1−10).
        assert_eq!(storage_step(StorageImageFormat::Rgba16Float, 0.5), 2.0_f32.powi(-11));
        // Ниже нормальных fp16 шаг не мельчает (нижняя граница 2^-14).
        assert_eq!(storage_step(StorageImageFormat::Rgba16Float, 0.0), 2.0_f32.powi(-24));
    }

    #[test]
    fn difference_within_the_storage_step_is_no_math_excess_and_a_larger_one_is_measured() {
        let reference = [[0.5_f32, 0.5, 0.5]];
        let step = storage_step(StorageImageFormat::A2B10G10R10Unorm, 0.5);
        let within = [[0.5 + step, 0.5, 0.5, 1.0]];
        let parity = compare_with_reference(
            &within,
            (1, 1),
            StorageImageFormat::A2B10G10R10Unorm,
            &reference,
            (1, 1),
        )
        .unwrap();
        assert_eq!(
            parity.math_excess, 0.0,
            "разница ровно в шаг хранения — не ошибка математики"
        );
        assert!((parity.max_abs - step).abs() < 1e-9);

        let beyond = [[0.5 + step + 3.0e-5, 0.5, 0.5, 1.0]];
        let parity = compare_with_reference(
            &beyond,
            (1, 1),
            StorageImageFormat::A2B10G10R10Unorm,
            &reference,
            (1, 1),
        )
        .unwrap();
        assert!((parity.math_excess - 3.0e-5).abs() < 1e-7, "{parity:?}");
    }

    #[test]
    fn share_over_one_lsb_counts_pixels_not_channels() {
        let reference = [[0.2_f32; 3]; 4];
        let mut gpu = [[0.2_f32, 0.2, 0.2, 1.0]; 4];
        gpu[0][0] += 3.0 * ONE_LSB;
        gpu[0][1] += 3.0 * ONE_LSB;
        let parity = compare_with_reference(&gpu, (2, 2), StorageImageFormat::Rgba16Float, &reference, (2, 2)).unwrap();
        assert_eq!(parity.over_one_lsb, 0.25);
    }

    #[test]
    fn different_sizes_are_an_error_not_a_bad_parity() {
        let result = compare_with_reference(
            &[[0.0; 4]],
            (1, 1),
            StorageImageFormat::Rgba16Float,
            &[[0.0; 3]; 2],
            (2, 1),
        );
        assert!(matches!(result, Err(ParityError::SizeMismatch { .. })), "{result:?}");
    }

    use super::super::allowance::ErrorAllowance;
    use super::super::ruler::ParityMeasure;

    /// Оба формата хранения линейки.
    const FORMATS: [StorageImageFormat; 2] = [StorageImageFormat::Rgba16Float, StorageImageFormat::A2B10G10R10Unorm];
    /// Самый щедрый именованный допуск (2e-4): не-число не прощает и он.
    const LOOSEST: ErrorAllowance = ErrorAllowance::SteepToneAtWhite;

    /// Вердикт линейки по одной `Parity` в обоих слотах (как `ParityRuler::measure` собрал бы его).
    fn measure_of(parity: Parity) -> ParityMeasure {
        ParityMeasure {
            half: parity,
            ten_bit: parity,
            ten_bit_format: StorageImageFormat::A2B10G10R10Unorm,
        }
    }

    /// Регрессия находки аудита S1-01/T3-01 (бывший доказательный тест `audit_nan_pixels_pass_the_parity_ruler`):
    /// NaN в картинке GPU или в эталоне раньше давал меры идеального кадра и вердикт «прошло».
    #[test]
    fn nan_in_gpu_or_reference_is_counted_and_violates_every_allowance_in_both_formats() {
        let reference = [[0.4_f32, 0.4, 0.4]; 16];
        let clean = [[0.4_f32, 0.4, 0.4, 1.0]; 16];
        let mut one_nan = clean;
        one_nan[5][1] = f32::NAN;
        let all_nan = [[f32::NAN, f32::NAN, f32::NAN, 1.0]; 16];
        let mut nan_reference = reference;
        nan_reference[3] = [f32::NAN; 3];
        // (случай, GPU, эталон, ожидаемые не-числа)
        type NanCase<'a> = (&'a str, &'a [[f32; 4]], &'a [[f32; 3]], NanPixels);
        let cases: [NanCase<'_>; 3] = [
            (
                "один NaN в GPU",
                &one_nan,
                &reference,
                NanPixels {
                    count: 1,
                    first_x: 1,
                    first_y: 1,
                },
            ),
            (
                "все NaN в GPU",
                &all_nan,
                &reference,
                NanPixels {
                    count: 16,
                    first_x: 0,
                    first_y: 0,
                },
            ),
            (
                "NaN в эталоне",
                &clean,
                &nan_reference,
                NanPixels {
                    count: 1,
                    first_x: 3,
                    first_y: 0,
                },
            ),
        ];
        for (label, gpu, reference, expected) in cases {
            for format in FORMATS {
                let parity = compare_with_reference(gpu, (4, 4), format, reference, (4, 4)).unwrap();
                assert_eq!(parity.nan_pixels, Some(expected), "{label} {format:?}");
                // Числа остальных мер остаются числами: NaN не попадает в компактную строку отчёта.
                assert!(
                    parity.max_abs.is_finite() && parity.math_excess.is_finite(),
                    "{label}: {parity:?}"
                );
                for allowance in [ErrorAllowance::Standard, LOOSEST] {
                    let violations = measure_of(parity).math_violations(allowance);
                    assert!(
                        violations.iter().any(|violation| violation.contains("не-число")),
                        "{label} {format:?} {allowance:?}: {violations:?}"
                    );
                    assert!(!measure_of(parity).violations(allowance).is_empty(), "{label}");
                    assert!(!parity.math_violations("fp16", allowance).is_empty(), "{label}");
                }
            }
        }
    }

    #[test]
    fn nan_message_names_the_count_and_the_first_pixel() {
        let reference = [[0.4_f32; 3]; 6];
        let mut gpu = [[0.4_f32, 0.4, 0.4, 1.0]; 6];
        gpu[4][2] = f32::NAN;
        gpu[5][0] = f32::NAN;
        let parity = compare_with_reference(&gpu, (3, 2), StorageImageFormat::Rgba16Float, &reference, (3, 2)).unwrap();
        assert_eq!(
            parity.math_violations("fp16", ErrorAllowance::Standard),
            ["fp16: не-число в 2 пикс., первый (1, 1)".to_owned()]
        );
    }

    #[test]
    fn infinity_minus_infinity_is_a_nan_outcome_and_infinity_against_a_number_stays_a_huge_difference() {
        let reference = [[f32::INFINITY, 0.4, 0.4], [0.4, 0.4, 0.4]];
        let gpu = [[f32::INFINITY, 0.4, 0.4, 1.0], [f32::INFINITY, 0.4, 0.4, 1.0]];
        let parity = compare_with_reference(&gpu, (2, 1), StorageImageFormat::Rgba16Float, &reference, (2, 1)).unwrap();
        // Пиксель 0: ∞ − ∞ = NaN — исход «не-число».
        assert_eq!(
            parity.nan_pixels,
            Some(NanPixels {
                count: 1,
                first_x: 0,
                first_y: 0
            })
        );
        // Пиксель 1: ∞ против 0,4 — бесконечная разница, ловится как прежде.
        assert_eq!(parity.max_abs, f32::INFINITY);
        assert_eq!(parity.math_excess, f32::INFINITY);
        assert!(!measure_of(parity).math_violations(LOOSEST).is_empty());
    }

    #[test]
    fn nan_only_in_alpha_is_not_counted_because_alpha_is_not_compared() {
        let reference = [[0.4_f32; 3]; 4];
        let gpu = [[0.4_f32, 0.4, 0.4, f32::NAN]; 4];
        for format in FORMATS {
            let parity = compare_with_reference(&gpu, (2, 2), format, &reference, (2, 2)).unwrap();
            assert_eq!(parity.nan_pixels, None, "{format:?}");
            assert!(measure_of(parity).math_violations(ErrorAllowance::Standard).is_empty());
        }
    }

    /// Мера до исправления NaN (копия прежнего кода): обычные кадры обязаны давать те же числа бит в бит.
    fn previous_measure(gpu: &[[f32; 4]], format: StorageImageFormat, reference: &[[f32; 3]]) -> (f32, f64, f32) {
        let (mut max_abs, mut math_excess, mut over) = (0.0_f32, 0.0_f32, 0_usize);
        for (gpu_pixel, reference_pixel) in gpu.iter().zip(reference) {
            let mut worst = 0.0_f32;
            for channel in 0..3 {
                let difference = (gpu_pixel[channel] - reference_pixel[channel]).abs();
                worst = worst.max(difference);
                math_excess = math_excess.max(difference - storage_step(format, reference_pixel[channel]));
            }
            max_abs = max_abs.max(worst);
            if worst > ONE_LSB {
                over += 1;
            }
        }
        (max_abs, over as f64 / reference.len() as f64, math_excess.max(0.0))
    }

    #[test]
    fn finite_frames_give_the_same_numbers_bit_for_bit_and_no_nan_outcome() {
        // Детерминированный «шумный» кадр 8×8: разницы от нуля до нескольких LSB, разные яркости.
        let reference: Vec<[f32; 3]> = (0..64)
            .map(|index| {
                let base = index as f32 / 63.0;
                [base, (base * 0.7 + 0.1).min(1.0), (1.0 - base) * 0.9]
            })
            .collect();
        let gpu: Vec<[f32; 4]> = reference
            .iter()
            .enumerate()
            .map(|(index, pixel)| {
                let wobble = ((index * 37) % 11) as f32 * 1.0e-4 - 5.0e-4;
                [pixel[0] + wobble, pixel[1] - wobble * 0.5, pixel[2] + wobble * 2.0, 1.0]
            })
            .collect();
        for format in FORMATS {
            let parity = compare_with_reference(&gpu, (8, 8), format, &reference, (8, 8)).unwrap();
            let (max_abs, over_one_lsb, math_excess) = previous_measure(&gpu, format, &reference);
            assert_eq!(parity.max_abs.to_bits(), max_abs.to_bits(), "{format:?}");
            assert_eq!(parity.over_one_lsb.to_bits(), over_one_lsb.to_bits(), "{format:?}");
            assert_eq!(parity.math_excess.to_bits(), math_excess.to_bits(), "{format:?}");
            assert_eq!(parity.nan_pixels, None);
            assert!(
                parity.max_abs > 0.0 && parity.over_one_lsb > 0.0,
                "пример обязан что-то мерить: {parity:?}"
            );
        }
        // Конкретный пример с ручным счётом: Δ = 2e-4 у 0,5 в 10 битах — max |Δ| 2e-4, сверх полшага ничего нет.
        let parity = compare_with_reference(
            &[[0.5002_f32, 0.5, 0.5, 1.0]],
            (1, 1),
            StorageImageFormat::A2B10G10R10Unorm,
            &[[0.5_f32; 3]],
            (1, 1),
        )
        .unwrap();
        assert_eq!(
            parity,
            Parity {
                max_abs: 0.5002_f32 - 0.5,
                over_one_lsb: 0.0,
                math_excess: 0.0,
                nan_pixels: None,
            }
        );
    }
}
