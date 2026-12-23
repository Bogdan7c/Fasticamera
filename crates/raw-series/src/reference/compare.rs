//! Сравнение двух кадров-эталонов (FR124): телефонного из сцены и кадра порта из папки прогона. Чистая функция,
//! без ввода-вывода.
//!
//! Разницы — в единицах кода 10-битной картинки (0…1023); `rgba16_float` переводится в ту же шкалу. Альфа не
//! сравнивается. Кроме поточечных чисел считается энергия мелкой детали (отклонение пикселя от среднего четырёх
//! соседей): при равных средних и малой разнице по ней видно, что у одной стороны шум или текстура другие.

use thiserror::Error;

use super::{ReferenceFrameInfo, ReferenceGamut, ReferencePixelFormat, ReferenceTransfer};

/// Наибольший код 10-битного канала.
pub const PEAK_CODE: u16 = 1023;

/// Доля пикселей, не превышающих 99,9-й процентиль, в тысячных.
const PERCENTILE_PER_MILLE: u64 = 999;

/// Кадр на сравнение.
#[derive(Debug, Clone, Copy)]
pub struct ReferencePicture<'a> {
    pub info: ReferenceFrameInfo,
    pub pixels: &'a [u8],
}

/// Различие одного канала.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelDifference {
    /// Наибольшая разница пикселя.
    pub max_code: u16,
    /// Средняя по модулю разница.
    pub mean_code: f64,
    /// 99,9-й процентиль разницы: 999 пикселей из 1000 отличаются не больше.
    pub p999_code: u16,
    /// PSNR при пике 1023; `None` — кадры по каналу совпали точно (отношение бесконечно).
    pub psnr_db: Option<f64>,
    /// Энергия мелкой детали проверяемого кадра к энергии эталонного; `None` — у эталонного её нет вовсе
    /// (ровная картинка) или кадр меньше 3×3.
    pub detail_energy_ratio: Option<f64>,
}

/// Различие двух кадров по каналам.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureDifference {
    pub red: ChannelDifference,
    pub green: ChannelDifference,
    pub blue: ChannelDifference,
}

/// Почему кадры не сравнить: числа по ним были бы выдумкой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ReferenceMismatch {
    #[error("размер кадров разный: {reference:?} и {candidate:?}")]
    Size {
        reference: (u32, u32),
        candidate: (u32, u32),
    },
    #[error("формат пикселя разный: {reference:?} и {candidate:?}")]
    Format {
        reference: ReferencePixelFormat,
        candidate: ReferencePixelFormat,
    },
    #[error("кадры закодированы по-разному: {reference:?} и {candidate:?}")]
    Color {
        reference: (ReferenceGamut, ReferenceTransfer),
        candidate: (ReferenceGamut, ReferenceTransfer),
    },
    #[error("длина пикселей {actual} не та, что у размера и формата кадра ({expected})")]
    Length { expected: u64, actual: usize },
}

/// Сравнивает кадр порта `candidate` с эталоном `reference`. Ключи кадров не сверяются: пару подбирает вызывающий.
pub fn compare_references(
    reference: ReferencePicture<'_>,
    candidate: ReferencePicture<'_>,
) -> Result<PictureDifference, ReferenceMismatch> {
    check_comparable(&reference, &candidate)?;
    let width = reference.info.width as usize;
    let format = reference.info.format;
    let [red, green, blue] = [0, 1, 2].map(|channel| {
        let expected = channel_codes(reference.pixels, format, channel);
        let actual = channel_codes(candidate.pixels, format, channel);
        channel_difference(&expected, &actual, width)
    });
    Ok(PictureDifference { red, green, blue })
}

fn check_comparable(
    reference: &ReferencePicture<'_>,
    candidate: &ReferencePicture<'_>,
) -> Result<(), ReferenceMismatch> {
    let (expected, actual) = (reference.info, candidate.info);
    if (expected.width, expected.height) != (actual.width, actual.height) {
        return Err(ReferenceMismatch::Size {
            reference: (expected.width, expected.height),
            candidate: (actual.width, actual.height),
        });
    }
    if expected.format != actual.format {
        return Err(ReferenceMismatch::Format {
            reference: expected.format,
            candidate: actual.format,
        });
    }
    if (expected.gamut, expected.transfer) != (actual.gamut, actual.transfer) {
        return Err(ReferenceMismatch::Color {
            reference: (expected.gamut, expected.transfer),
            candidate: (actual.gamut, actual.transfer),
        });
    }
    for picture in [reference, candidate] {
        if picture.pixels.len() as u64 != picture.info.byte_length() {
            return Err(ReferenceMismatch::Length {
                expected: picture.info.byte_length(),
                actual: picture.pixels.len(),
            });
        }
    }
    Ok(())
}

/// Коды одного канала (0 — красный, 1 — зелёный, 2 — синий) в 10-битной шкале.
fn channel_codes(pixels: &[u8], format: ReferencePixelFormat, channel: usize) -> Vec<u16> {
    match format {
        ReferencePixelFormat::A2b10g10r10Unorm => pixels
            .chunks_exact(4)
            .map(|bytes| {
                let word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                ((word >> (10 * channel)) & u32::from(PEAK_CODE)) as u16
            })
            .collect(),
        ReferencePixelFormat::Rgba16Float => pixels
            .chunks_exact(8)
            .map(|bytes| {
                let half = u16::from_le_bytes([bytes[2 * channel], bytes[2 * channel + 1]]);
                // `as` от NaN даёт 0, значения вне [0, 1] обрезаются: так их показал бы и 10-битный вывод.
                (half_to_f32(half).clamp(0.0, 1.0) * f32::from(PEAK_CODE)).round() as u16
            })
            .collect(),
    }
}

/// Число IEEE 754 половинной точности.
fn half_to_f32(half: u16) -> f32 {
    let sign = if half & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from((half >> 10) & 0x1f);
    let fraction = f32::from(half & 0x3ff);
    match exponent {
        0 => sign * fraction * 2.0_f32.powi(-24),
        0x1f if fraction == 0.0 => sign * f32::INFINITY,
        0x1f => f32::NAN,
        _ => sign * (1.0 + fraction / 1024.0) * 2.0_f32.powi(exponent - 15),
    }
}

fn channel_difference(expected: &[u16], actual: &[u16], width: usize) -> ChannelDifference {
    let mut histogram = [0_u64; PEAK_CODE as usize + 1];
    let mut sum = 0_u64;
    let mut squares = 0_u64;
    for (expected_code, actual_code) in expected.iter().zip(actual) {
        let difference = expected_code.abs_diff(*actual_code);
        histogram[usize::from(difference)] += 1;
        sum += u64::from(difference);
        squares += u64::from(difference) * u64::from(difference);
    }
    let count = expected.len().max(1) as f64;
    let mean_square = squares as f64 / count;
    let reference_detail = detail_energy(expected, width);
    ChannelDifference {
        max_code: highest_code(&histogram),
        mean_code: sum as f64 / count,
        p999_code: percentile_code(&histogram, expected.len() as u64),
        psnr_db: (squares != 0).then(|| 10.0 * (f64::from(PEAK_CODE).powi(2) / mean_square).log10()),
        detail_energy_ratio: reference_detail
            .filter(|energy| *energy > 0.0)
            .and_then(|energy| detail_energy(actual, width).map(|other| other / energy)),
    }
}

fn highest_code(histogram: &[u64]) -> u16 {
    histogram
        .iter()
        .rposition(|count| *count > 0)
        .map_or(0, |code| code as u16)
}

/// Наименьшая разница, не превышенная у 99,9% пикселей (ранг округляется вверх).
fn percentile_code(histogram: &[u64], count: u64) -> u16 {
    let rank = (count * PERCENTILE_PER_MILLE).div_ceil(1000);
    let mut seen = 0;
    for (code, amount) in histogram.iter().enumerate() {
        seen += amount;
        if seen >= rank {
            return code as u16;
        }
    }
    PEAK_CODE
}

/// Средний квадрат отклонения внутреннего пикселя от среднего четырёх соседей; `None` — внутренних нет.
fn detail_energy(codes: &[u16], width: usize) -> Option<f64> {
    let height = codes.len().checked_div(width)?;
    if width < 3 || height < 3 {
        return None;
    }
    let mut energy = 0.0;
    for row in 1..height - 1 {
        for column in 1..width - 1 {
            let index = row * width + column;
            let neighbours = [index - 1, index + 1, index - width, index + width];
            let mean: f64 = neighbours.iter().map(|at| f64::from(codes[*at])).sum::<f64>() / 4.0;
            energy += (f64::from(codes[index]) - mean).powi(2);
        }
    }
    Some(energy / ((width - 2) * (height - 2)) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reference::ReferenceKey;

    const SIDE: u32 = 64;

    fn info(format: ReferencePixelFormat) -> ReferenceFrameInfo {
        ReferenceFrameInfo {
            key: ReferenceKey {
                sequence: 1,
                sensor_ns: 1,
            },
            width: SIDE,
            height: SIDE,
            format,
            gamut: ReferenceGamut::Srgb,
            transfer: ReferenceTransfer::Sdr,
        }
    }

    /// Серый фон с шахматным «шумом» ±`amplitude`: среднее всегда 500.
    fn noisy(amplitude: u32) -> Vec<u8> {
        (0..SIDE * SIDE)
            .flat_map(|index| {
                let up = (index % SIDE + index / SIDE).is_multiple_of(2);
                let code = if up { 500 + amplitude } else { 500 - amplitude };
                (code | code << 10 | code << 20 | 3 << 30).to_le_bytes()
            })
            .collect()
    }

    fn compare(reference: &[u8], candidate: &[u8]) -> PictureDifference {
        let picture = |pixels| ReferencePicture {
            info: info(ReferencePixelFormat::A2b10g10r10Unorm),
            pixels,
        };
        compare_references(picture(reference), picture(candidate)).expect("сравнимы")
    }

    #[test]
    fn different_noise_with_equal_means_is_seen_by_differences_and_detail_energy() {
        let difference = compare(&noisy(4), &noisy(8));
        for channel in [difference.red, difference.green, difference.blue] {
            assert_eq!(channel.max_code, 4);
            assert_eq!(channel.p999_code, 4);
            assert_eq!(channel.mean_code, 4.0);
            let psnr = channel.psnr_db.expect("кадры разные");
            assert!((psnr - 10.0 * (1023.0_f64 * 1023.0 / 16.0).log10()).abs() < 1e-9);
            let ratio = channel.detail_energy_ratio.expect("деталь есть");
            assert!(
                (ratio - 4.0).abs() < 1e-9,
                "вдвое больший шум — вчетверо энергия: {ratio}"
            );
        }
    }

    #[test]
    fn identical_pictures_have_no_difference_and_no_finite_psnr() {
        let difference = compare(&noisy(4), &noisy(4));
        assert_eq!(difference.green.max_code, 0);
        assert_eq!(difference.green.mean_code, 0.0);
        assert_eq!(difference.green.psnr_db, None);
        assert_eq!(difference.green.detail_energy_ratio, Some(1.0));
    }

    #[test]
    fn channels_are_separate_and_one_bad_pixel_shows_in_the_maximum_but_not_in_the_percentile() {
        let reference = noisy(0);
        let mut candidate = reference.clone();
        // Один пиксель из 4096 отличается только в красном.
        let word = 700_u32 | 500 << 10 | 500 << 20;
        candidate[400..404].copy_from_slice(&word.to_le_bytes());
        let difference = compare(&reference, &candidate);
        assert_eq!(difference.red.max_code, 200);
        assert_eq!(difference.red.p999_code, 0);
        assert_eq!(difference.red.detail_energy_ratio, None, "у ровного эталона детали нет");
        assert_eq!(difference.green.max_code, 0);
        assert_eq!(difference.blue.max_code, 0);
    }

    #[test]
    fn half_float_pictures_are_compared_in_ten_bit_codes() {
        // 0x3800 = 0,5; 0x3C00 = 1,0.
        let flat = |half: u16| -> Vec<u8> {
            (0..SIDE * SIDE)
                .flat_map(|_| [half, half, half, 0x3C00].into_iter().flat_map(u16::to_le_bytes))
                .collect()
        };
        let (half, one) = (flat(0x3800), flat(0x3C00));
        let picture = |pixels| ReferencePicture {
            info: info(ReferencePixelFormat::Rgba16Float),
            pixels,
        };
        let difference = compare_references(picture(&half), picture(&one)).expect("сравнимы");
        assert_eq!(difference.red.max_code, 1023 - 512);
    }

    #[test]
    fn pictures_of_different_colour_coding_or_length_are_refused() {
        let pixels = noisy(1);
        let srgb = ReferencePicture {
            info: info(ReferencePixelFormat::A2b10g10r10Unorm),
            pixels: &pixels,
        };
        let mut p3 = srgb;
        p3.info.gamut = ReferenceGamut::DisplayP3;
        assert!(matches!(
            compare_references(srgb, p3),
            Err(ReferenceMismatch::Color { .. })
        ));
        let short = ReferencePicture {
            pixels: &pixels[4..],
            ..srgb
        };
        assert!(matches!(
            compare_references(srgb, short),
            Err(ReferenceMismatch::Length { .. })
        ));
    }
}
