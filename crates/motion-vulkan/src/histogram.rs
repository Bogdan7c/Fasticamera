//! Декодирование 256-корзинной гистограммы модулей вторых разностей для оценки шума (MAD).
//!
//! Сетка корзин совпадает с `shaders/histogram_common.glsl`:
//! * `0..128` — линейная шкала `[0; 32)` с шагом `0,25`;
//! * `128..256` — логарифмическая `log2` от `32` (`2^5`) по 8 корзин на октаву.

use camera_motion::image_align::tile_fit::BASE_NOISE_FLOOR;

/// Число корзин одной гистограммы (на одну плитку).
pub const HISTOGRAM_BINS: usize = 256;
/// Для нормального распределения σ = 1,4826 · медиана|d| / √6 (см. `camera-motion::texture`).
const MEDIAN_ABS_TO_SIGMA: f64 = 1.4826;
const SECOND_DIFF_GAIN_SQRT: f64 = 2.449_489_742_783_178; // sqrt(6.0)
/// Наименьшее число разностей, при котором оценка шума по остатку надёжна (`tile_flow::MIN_NOISE_SAMPLES`).
const MIN_RESIDUAL_NOISE_SAMPLES: u64 = 64;

/// Границы корзины `bin` (`0..256`) в единицах значения гистограммы.
fn bin_bounds(bin: usize) -> (f64, f64) {
    if bin < 128 {
        let low = bin as f64 * 0.25;
        (low, low + 0.25)
    } else {
        let low = (5.0 + (bin - 128) as f64 / 8.0).exp2();
        let high = (5.0 + (bin - 127) as f64 / 8.0).exp2();
        (low, high)
    }
}

/// Медиана распределения по гистограмме из 256 корзин с линейной интерполяцией внутри медианной корзины.
/// `None`, если отсчётов меньше `min_samples`.
pub(crate) fn histogram_median(bins: &[u32], min_samples: u64) -> Option<f64> {
    if bins.len() < HISTOGRAM_BINS {
        return None;
    }
    let total: u64 = bins[..HISTOGRAM_BINS].iter().map(|&c| u64::from(c)).sum();
    if total == 0 || total < min_samples {
        return None;
    }
    let target = 0.5 * total as f64;
    let mut cumulative = 0_u64;
    for (index, &count) in bins[..HISTOGRAM_BINS].iter().enumerate() {
        if count == 0 {
            continue;
        }
        let next = cumulative + u64::from(count);
        if (next as f64) >= target {
            let fraction = ((target - cumulative as f64) / f64::from(count)).clamp(0.0, 1.0);
            let (low, high) = bin_bounds(index);
            return Some(low + fraction * (high - low));
        }
        cumulative = next;
    }
    None
}

/// Оценка шума плитки на уровне 0 по её гистограмме вторых разностей (не меньше `BASE_NOISE_FLOOR`).
pub(crate) fn base_noise_sigma_from_histogram(bins: &[u32]) -> f64 {
    let Some(median) = histogram_median(bins, 1) else {
        return BASE_NOISE_FLOOR;
    };
    let sigma = MEDIAN_ABS_TO_SIGMA * median / SECOND_DIFF_GAIN_SQRT;
    sigma.max(BASE_NOISE_FLOOR)
}

/// Оценка шума опорного кадра по гистограмме нормированных вторых разностей остатка (приведена к уровню 0).
pub(crate) fn residual_noise_base_from_histogram(bins: &[u32], finest_level: u32) -> Option<f64> {
    let median = histogram_median(bins, MIN_RESIDUAL_NOISE_SAMPLES)?;
    Some(MEDIAN_ABS_TO_SIGMA * median * 2.0_f64.powi(finest_level as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_bin_cpu(value: f64) -> usize {
        if value < 32.0 {
            (value.max(0.0) * 4.0).floor().clamp(0.0, 127.0) as usize
        } else {
            let b = 128.0 + ((value.log2() - 5.0) * 8.0).floor();
            b.clamp(128.0, 255.0) as usize
        }
    }

    #[test]
    fn empty_or_sparse_histogram_falls_back_to_floor_and_none() {
        let zeros = [0_u32; HISTOGRAM_BINS];
        assert_eq!(base_noise_sigma_from_histogram(&zeros), BASE_NOISE_FLOOR);
        assert_eq!(residual_noise_base_from_histogram(&zeros, 1), None);

        let mut sparse = [0_u32; HISTOGRAM_BINS];
        sparse[10] = 63;
        assert_eq!(residual_noise_base_from_histogram(&sparse, 1), None);
        sparse[10] = 64;
        assert!(residual_noise_base_from_histogram(&sparse, 1).is_some());
    }

    #[test]
    fn histogram_recovers_median_across_linear_and_log_ranges() {
        for expected_sigma in [2.5_f64, 12.0, 45.0, 180.0] {
            let median_diff = expected_sigma * SECOND_DIFF_GAIN_SQRT / MEDIAN_ABS_TO_SIGMA;
            let mut bins = [0_u32; HISTOGRAM_BINS];
            for offset in -10..=10 {
                let sample = (median_diff + f64::from(offset) * 0.05 * median_diff).max(0.0);
                bins[encode_bin_cpu(sample)] += 100;
            }
            let sigma = base_noise_sigma_from_histogram(&bins);
            let rel_err = (sigma - expected_sigma).abs() / expected_sigma;
            assert!(rel_err < 0.06, "expected={expected_sigma}, got={sigma}");
        }
    }
}
