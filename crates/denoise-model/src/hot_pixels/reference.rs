//! CPU-эталон коррекции горячих, холодных и статически дефектных пикселей.
//!
//! Двойник шейдера `denoise-vulkan/shaders/hot_pixel_correct.comp`.

use noise_model::NoModelReason;

use crate::driver::FrameInput;
use crate::memory::{FramePart, GeometryMismatch};
use crate::noise_thresholds::{NoiseThresholds, SampleNoise, ShaderChannelNoise};
use crate::plane::{MosaicPlane, PlaneGeometry};

use super::defect_map::{DefectMapError, StaticDefectMap};
use super::params::HotPixelParams;

/// Ошибка коррекции горячих пикселей.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HotPixelError {
    #[error(transparent)]
    Geometry(#[from] GeometryMismatch),
    #[error(transparent)]
    DefectMap(#[from] DefectMapError),
}

/// Что сделала стадия коррекции горячих пикселей на кадре.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HotPixelOutcome {
    /// Коррекция выполнена.
    Applied {
        /// Сколько пикселей заменено (динамических + статических).
        replaced_pixels: u64,
        /// Применялась ли непустая статическая карта дефектов.
        static_map_used: bool,
    },
    /// Пропущена бит-в-бит: нет модели шума (горячие пиксели не убираются вслепую).
    Bypassed(NoModelReason),
}

/// Ограничение координаты со смещением `delta` (±1 или ±2) с сохранением чётности цвета CFA.
#[inline]
pub(crate) fn clamp_same_parity(coord: u32, delta: i32, limit: u32) -> u32 {
    let target = coord as i64 + i64::from(delta);
    let max_valid = (limit - 1) as i64;
    if target < 0 {
        // Отражение на шаг того же цвета внутрь кадра (для `coord ∈ {0, 1}` и `delta = -2` → `coord + 2`).
        let reflected = coord as i64 - i64::from(delta);
        reflected.min(max_valid) as u32
    } else if target > max_valid {
        let reflected = coord as i64 - i64::from(delta);
        reflected.max(0) as u32
    } else {
        target as u32
    }
}

/// Выполнить коррекцию горячих/холодных/статических пикселей на мозаике `input`.
pub fn run_hot_pixel_correction(
    input: &FrameInput<'_>,
    noise: &NoiseThresholds,
    static_map: Option<&StaticDefectMap>,
    params: &HotPixelParams,
) -> Result<(MosaicPlane, HotPixelOutcome), HotPixelError> {
    let geometry = *input.mosaic.geometry();
    if input.gains.geometry() != &geometry {
        return Err(HotPixelError::Geometry(GeometryMismatch { part: FramePart::Gains }));
    }
    if input.clip.geometry() != &geometry {
        return Err(HotPixelError::Geometry(GeometryMismatch { part: FramePart::Clip }));
    }
    if let Some(map) = static_map
        && (map.frame_size().width != geometry.width() || map.frame_size().height != geometry.height())
    {
        return Err(HotPixelError::DefectMap(DefectMapError::ExtentMismatch {
            expected_w: map.frame_size().width,
            expected_h: map.frame_size().height,
            actual_w: geometry.width(),
            actual_h: geometry.height(),
        }));
    }

    let sample_noise = match noise {
        NoiseThresholds::Ready(model) => model,
        NoiseThresholds::Unavailable(reason) => {
            return Ok((input.mosaic.clone(), HotPixelOutcome::Bypassed(*reason)));
        }
    };

    let width = geometry.width();
    let height = geometry.height();
    let coeffs = sample_noise.shader_coefficients();
    let hot_sigma = params.hot_sigma.sigmas();
    let cold_sigma = params.cold_sigma.sigmas();
    let protect_sigma = params.point_protect_sigma.sigmas();
    let static_map_used = static_map.is_some_and(|m| !m.is_empty());

    let mut out = input.mosaic.values().to_vec();
    let mut replaced_pixels = 0u64;

    for y in 0..height {
        for x in 0..width {
            let p = input.mosaic.value(x, y);
            let is_static = static_map.is_some_and(|m| m.contains(x, y));

            let xm2 = clamp_same_parity(x, -2, width);
            let xp2 = clamp_same_parity(x, 2, width);
            let ym2 = clamp_same_parity(y, -2, height);
            let yp2 = clamp_same_parity(y, 2, height);

            let n = [
                input.mosaic.value(xm2, ym2),
                input.mosaic.value(x, ym2),
                input.mosaic.value(xp2, ym2),
                input.mosaic.value(xm2, y),
                input.mosaic.value(xp2, y),
                input.mosaic.value(xm2, yp2),
                input.mosaic.value(x, yp2),
                input.mosaic.value(xp2, yp2),
            ];

            if is_static {
                out[geometry.index(x, y)] = median8_unbiased(n);
                replaced_pixels += 1;
                continue;
            }

            let mut n_min = n[0];
            let mut n_max = n[0];
            for &val in &n[1..] {
                n_min = n_min.min(val);
                n_max = n_max.max(val);
            }

            let gain = input.gains.gain(x, y).value() as f32;
            let ch = coeffs[geometry.quad_position(x, y).index()];
            let sigma_hot = sigma_at(ch, gain, n_max);
            let sigma_cold = sigma_at(ch, gain, n_min);

            let is_hot = p > n_max + hot_sigma * sigma_hot;
            let is_cold = p < n_min - cold_sigma * sigma_cold;
            if !is_hot && !is_cold {
                continue;
            }

            if is_hot && has_clipped_orth_neighbour(input, x, y, width, height, p) {
                continue;
            }

            if has_optical_support(input, &geometry, sample_noise, &coeffs, x, y, is_hot, protect_sigma) {
                continue;
            }

            out[geometry.index(x, y)] = median8_unbiased(n);
            replaced_pixels += 1;
        }
    }

    Ok((
        MosaicPlane::from_checked(geometry, out),
        HotPixelOutcome::Applied {
            replaced_pixels,
            static_map_used,
        },
    ))
}

#[inline]
fn sigma_at(coeff: ShaderChannelNoise, gain: f32, val: f32) -> f32 {
    let var = gain * coeff.shot * val.max(0.0) + gain * gain * coeff.read;
    var.max(0.0).sqrt()
}

/// Защита насыщенных ярких областей: если сам пиксель обрезан И хотя бы один ортогональный
/// сосед тоже обрезан, это реальный пересвет, а не одиночный горячий пиксель.
fn has_clipped_orth_neighbour(input: &FrameInput<'_>, x: u32, y: u32, width: u32, height: u32, p: f32) -> bool {
    let clip_self = input.clip.level(x, y).level();
    if p < clip_self {
        return false;
    }
    let xm1 = clamp_same_parity(x, -1, width);
    let xp1 = clamp_same_parity(x, 1, width);
    let ym1 = clamp_same_parity(y, -1, height);
    let yp1 = clamp_same_parity(y, 1, height);
    let orth = [(xm1, y), (xp1, y), (x, ym1), (x, yp1)];
    orth.into_iter()
        .any(|(nx, ny)| input.mosaic.value(nx, ny) >= input.clip.level(nx, ny).level())
}

/// Цветочистая 5×5-проверка протяжённости яркой (или тёмной) детали по каждому из трёх остальных
/// положений квадрата 2×2 отдельно.
#[expect(
    clippy::too_many_arguments,
    reason = "проверка поддержки в окне 5×5 требует вход кадра, геометрию, шум и координаты"
)]
fn has_optical_support(
    input: &FrameInput<'_>,
    geometry: &PlaneGeometry,
    _sample_noise: &SampleNoise,
    coeffs: &[ShaderChannelNoise; 4],
    x: u32,
    y: u32,
    is_hot: bool,
    protect_sigma: f32,
) -> bool {
    let width = geometry.width();
    let height = geometry.height();
    let xm1 = clamp_same_parity(x, -1, width);
    let xp1 = clamp_same_parity(x, 1, width);
    let xm2 = clamp_same_parity(x, -2, width);
    let xp2 = clamp_same_parity(x, 2, width);
    let ym1 = clamp_same_parity(y, -1, height);
    let yp1 = clamp_same_parity(y, 1, height);
    let ym2 = clamp_same_parity(y, -2, height);
    let yp2 = clamp_same_parity(y, 2, height);

    // 1. Горизонтальный канал `(x±1, y)`: все 6 пикселей в одной позиции CFA.
    let h_pos = geometry.quad_position(xm1, y).index();
    let h_gain = input.gains.gain(xm1, y).value() as f32;
    let h_in = [input.mosaic.value(xm1, y), input.mosaic.value(xp1, y)];
    let h_out = [
        input.mosaic.value(xm1, ym2),
        input.mosaic.value(xp1, ym2),
        input.mosaic.value(xm1, yp2),
        input.mosaic.value(xp1, yp2),
    ];
    if axis_supported(coeffs[h_pos], h_gain, h_in, h_out, is_hot, protect_sigma) {
        return true;
    }

    // 2. Вертикальный канал `(x, y±1)`: все 6 пикселей в одной позиции CFA.
    let v_pos = geometry.quad_position(x, ym1).index();
    let v_gain = input.gains.gain(x, ym1).value() as f32;
    let v_in = [input.mosaic.value(x, ym1), input.mosaic.value(x, yp1)];
    let v_out = [
        input.mosaic.value(xm2, ym1),
        input.mosaic.value(xp2, ym1),
        input.mosaic.value(xm2, yp1),
        input.mosaic.value(xp2, yp1),
    ];
    if axis_supported(coeffs[v_pos], v_gain, v_in, v_out, is_hot, protect_sigma) {
        return true;
    }

    // 3. Диагональный канал `(x±1, y±1)`: все 4 соседа одной позиции CFA.
    let d_pos = geometry.quad_position(xm1, ym1).index();
    let d_gain = input.gains.gain(xm1, ym1).value() as f32;
    let d = [
        input.mosaic.value(xm1, ym1),
        input.mosaic.value(xp1, ym1),
        input.mosaic.value(xm1, yp1),
        input.mosaic.value(xp1, yp1),
    ];
    diag_supported(coeffs[d_pos], d_gain, d, is_hot, protect_sigma)
}

#[inline]
fn axis_supported(
    coeff: ShaderChannelNoise,
    gain: f32,
    inner: [f32; 2],
    outer: [f32; 4],
    is_hot: bool,
    protect_sigma: f32,
) -> bool {
    if is_hot {
        let in_max = inner[0].max(inner[1]);
        let out_max = outer[0].max(outer[1]).max(outer[2].max(outer[3]));
        in_max > out_max + protect_sigma * sigma_at(coeff, gain, out_max)
    } else {
        let in_min = inner[0].min(inner[1]);
        let out_min = outer[0].min(outer[1]).min(outer[2].min(outer[3]));
        in_min < out_min - protect_sigma * sigma_at(coeff, gain, out_min)
    }
}

#[inline]
fn diag_supported(coeff: ShaderChannelNoise, gain: f32, mut d: [f32; 4], is_hot: bool, protect_sigma: f32) -> bool {
    if d[0] > d[1] {
        d.swap(0, 1);
    }
    if d[2] > d[3] {
        d.swap(2, 3);
    }
    if d[0] > d[2] {
        d.swap(0, 2);
    }
    if d[1] > d[3] {
        d.swap(1, 3);
    }
    if d[1] > d[2] {
        d.swap(1, 2);
    }
    if is_hot {
        // 3-пиксельная диагональ (2 ярких соседа: d2 и d3 выше фона d0) или 2-пиксельная (d3 выше d2).
        (d[2] > d[0] + protect_sigma * sigma_at(coeff, gain, d[0]))
            || (d[3] > d[2] + (protect_sigma + 0.5) * sigma_at(coeff, gain, d[2]))
    } else {
        (d[1] < d[3] - protect_sigma * sigma_at(coeff, gain, d[3]))
            || (d[0] < d[1] - (protect_sigma + 0.5) * sigma_at(coeff, gain, d[1]))
    }
}

/// Несмещённая медиана 8 соседей (среднее четырёх средних порядковых статистик).
#[inline]
pub(crate) fn median8_unbiased(mut s: [f32; 8]) -> f32 {
    s.sort_by(f32::total_cmp);
    0.25 * (s[2] + s[3] + s[4] + s[5])
}
