//! CPU-зонд точности 3D-LUT с логарифмическим шейпером (OCIO `ALLOCATION_LG2`) для цветового хвоста.
//!
//! Проверяет до GPU-реализации (сессия `denoise 07` / `16b`), как нелинейный шейпер ведёт себя
//! против линейной 3D-LUT из сессии `16a` (до 27 кодов 10 бит) и как работает схема учёта
//! белого точки виньетирования (`SingleWhiteLevel` против `DualWhiteLevel`).

use crate::image::LinearCameraRgb;
use crate::params::IspParams;
use crate::tone::base::ResolvedToneBase;
use crate::transfer_hdr::{acescct_encode, hdr_highlight_boost};

/// Вычисляет верхнюю границу логарифмического шейпера по максимальному белому кадра `max_white_level`.
/// Минимум `4.0` покрывает перекосы матриц `camera → XYZ → W` на `filmic`/`AgX`/`ACES` при `L = 1.0`,
/// а множитель `2.5 * L` расширяет верх при виньетировании углов, оставаясь заметно уже прежнего потолка `16.0`.
pub fn shaper_max_for_white_level(max_white_level: f32) -> f32 {
    if max_white_level.is_finite() && max_white_level > 0.0 {
        (max_white_level * 2.5).max(4.0)
    } else {
        4.0
    }
}

fn apply_working_input(tone_base: &ResolvedToneBase, working_scene: [f32; 3]) -> Option<[f32; 3]> {
    match tone_base {
        ResolvedToneBase::Legacy => None,
        ResolvedToneBase::Agx(b) => Some(b.apply_input(working_scene)),
        ResolvedToneBase::Aces(b) => Some(b.apply_input(working_scene)),
        ResolvedToneBase::Filmic(b) => Some(b.apply_input(working_scene)),
    }
}

fn map_working_entering(tone_base: &ResolvedToneBase, entering: [f32; 3], white: f32) -> Option<[f32; 3]> {
    match tone_base {
        ResolvedToneBase::Legacy => None,
        ResolvedToneBase::Agx(b) => Some(b.map_entering_pixel(entering, white)),
        ResolvedToneBase::Aces(b) => Some(b.map_entering_pixel(entering, white)),
        ResolvedToneBase::Filmic(b) => Some(b.map_entering_pixel(entering, white)),
    }
}

/// Ошибка конфигурации логарифмического шейпера или 3D-LUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ColorLutProbeError {
    #[error("недопустимые параметры лог-шейпера (нужно offset > 0, max_value > 0)")]
    InvalidShaper,
    #[error("размер решётки 3D-LUT {size} вне допустимого 2..=65")]
    InvalidGridSize { size: usize },
    #[error("основа тона Legacy не поддерживается в 3D-LUT-зонде (нужна модель в W: AgX, ACES, filmic)")]
    UnsupportedLegacyBase,
    #[error("для DualWhiteLevel нужно high > low >= 1.0")]
    InvalidDualWhiteRange,
}

/// Логарифмический шейпер в духе OpenColorIO `ALLOCATION_LG2`:
/// переводит линейный сигнал рабочего пространства `x ≥ 0` в координату решётки `t ∈ [0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogShaper {
    /// Линейное смещение `offset > 0` (например, `2^-10 ≈ 0.0009765625`), задающее шаг в тенях.
    pub offset: f32,
    /// Верхняя граница кодируемого света `max_value` (например, `8.0`).
    pub max_value: f32,
    log_min: f32,
    inv_log_span: f32,
}

impl LogShaper {
    /// Создаёт шейпер с проверкой параметров.
    pub fn new(offset: f32, max_value: f32) -> Result<Self, ColorLutProbeError> {
        if !(offset.is_finite() && offset > 0.0 && max_value.is_finite() && max_value > 0.0) {
            return Err(ColorLutProbeError::InvalidShaper);
        }
        let log_min = offset.log2();
        let log_max = (max_value + offset).log2();
        let span = log_max - log_min;
        if !(span.is_finite() && span > 0.0) {
            return Err(ColorLutProbeError::InvalidShaper);
        }
        Ok(Self {
            offset,
            max_value,
            log_min,
            inv_log_span: 1.0 / span,
        })
    }

    /// Стандартный шейпер для 10-битного сенсора с картой виньетирования (`offset = 2^-10`, `max = 8.0`).
    pub fn default_10bit() -> Self {
        let offset: f32 = 1.0 / 1024.0;
        let max_value: f32 = 8.0;
        let log_min = offset.log2();
        let inv_log_span = 1.0 / ((max_value + offset).log2() - log_min);
        Self {
            offset,
            max_value,
            log_min,
            inv_log_span,
        }
    }

    /// Шейпер под максимальный локальный белый кадра (`offset = 2^-10`, `max = max(2.5 * white, 16.0)`).
    pub fn for_white_level(max_white_level: f32) -> Self {
        let offset: f32 = 1.0 / 1024.0;
        let max_value = shaper_max_for_white_level(max_white_level);
        let log_min = offset.log2();
        let inv_log_span = 1.0 / ((max_value + offset).log2() - log_min);
        Self {
            offset,
            max_value,
            log_min,
            inv_log_span,
        }
    }

    /// Кодирует линейное значение `x ≥ 0` в координату `[0, 1]`.
    #[inline]
    pub fn encode(self, x: f32) -> f32 {
        let shifted = x.max(0.0) + self.offset;
        ((shifted.log2() - self.log_min) * self.inv_log_span).clamp(0.0, 1.0)
    }

    /// Декодирует координату `t ∈ [0, 1]` обратно в линейное значение рабочего пространства `W`.
    #[inline]
    pub fn decode(self, t: f32) -> f32 {
        let log_val = self.log_min + t.clamp(0.0, 1.0) / self.inv_log_span;
        (log_val.exp2() - self.offset).max(0.0)
    }
}

/// Запечённая 3D-LUT цветовой цепочки: переводит `entering ∈ W` (после `apply_input`) в сигнал экрана `display_encoded ∈ [0, 1]³`.
#[derive(Debug, Clone, PartialEq)]
pub struct BakedColorLut {
    size: usize,
    shaper: LogShaper,
    nodes: Vec<[f32; 3]>,
}

impl BakedColorLut {
    /// Запекает точный цветовой хвост `params` (основа + вид + выходное сжатие + OETF)
    /// для фиксированного белого точки `white_level` (для `Legacy` белый всегда 1.0).
    pub fn bake(
        params: &IspParams,
        size: usize,
        shaper: LogShaper,
        white_level: f32,
    ) -> Result<Self, ColorLutProbeError> {
        if !(2..=65).contains(&size) {
            return Err(ColorLutProbeError::InvalidGridSize { size });
        }
        let transfer = params.output_profile.transfer();

        let mut nodes = Vec::with_capacity(size * size * size);
        let max_idx = (size - 1) as f32;
        for bz in 0..size {
            let b_in = shaper.decode(bz as f32 / max_idx);
            for gy in 0..size {
                let g_in = shaper.decode(gy as f32 / max_idx);
                for rx in 0..size {
                    let r_in = shaper.decode(rx as f32 / max_idx);
                    let entering = [r_in, g_in, b_in];
                    let boost = params.hdr_mapping.map_or(1.0, |hdr| {
                        hdr_highlight_boost(entering, hdr.scene_diffuse_white, hdr.peak_ratio)
                    });
                    let encoded = if let Some(base) = params.tone_base.working_stage() {
                        let shaped = map_working_entering(&params.tone_base, entering, white_level)
                            .ok_or(ColorLutProbeError::UnsupportedLegacyBase)?;
                        let looked = if params.look.has_no_display_stages() {
                            shaped
                        } else {
                            params.look.apply_to_pixel(shaped)
                        };
                        base.to_output(looked).map(|c| transfer.encode(c * boost))
                    } else {
                        let toned = params.tone.map_pixel(entering);
                        let looked = if params.look.has_no_display_stages() {
                            toned
                        } else {
                            params.look.apply_to_pixel(toned)
                        };
                        looked.map(|c| transfer.encode(c.clamp(0.0, 1.0) * boost))
                    };
                    nodes.push(encoded);
                }
            }
        }
        Ok(Self { size, shaper, nodes })
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Выборка трилинейной интерполяцией (повторяет аппаратный TMU `VK_FILTER_LINEAR`).
    pub fn sample_trilinear(&self, entering: [f32; 3]) -> [f32; 3] {
        let max_idx = (self.size - 1) as f32;
        let fx = self.shaper.encode(entering[0]) * max_idx;
        let fy = self.shaper.encode(entering[1]) * max_idx;
        let fz = self.shaper.encode(entering[2]) * max_idx;

        let x0 = (fx.floor() as usize).min(self.size - 1);
        let y0 = (fy.floor() as usize).min(self.size - 1);
        let z0 = (fz.floor() as usize).min(self.size - 1);
        let x1 = (x0 + 1).min(self.size - 1);
        let y1 = (y0 + 1).min(self.size - 1);
        let z1 = (z0 + 1).min(self.size - 1);

        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let tz = fz - z0 as f32;

        let idx = |x: usize, y: usize, z: usize| -> [f32; 3] { self.nodes[x + self.size * (y + self.size * z)] };

        let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ]
        };

        let c00 = lerp3(idx(x0, y0, z0), idx(x1, y0, z0), tx);
        let c10 = lerp3(idx(x0, y1, z0), idx(x1, y1, z0), tx);
        let c01 = lerp3(idx(x0, y0, z1), idx(x1, y0, z1), tx);
        let c11 = lerp3(idx(x0, y1, z1), idx(x1, y1, z1), tx);

        let c0 = lerp3(c00, c10, ty);
        let c1 = lerp3(c01, c11, ty);
        lerp3(c0, c1, tz)
    }
}

/// Схема учёта собственного белого точки виньетирования `L(pos)` в 3D-LUT.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorLutScheme {
    /// Одна 3D-LUT для фиксированного белого (например, центрального `L = 1.0`).
    SingleWhiteLevel { white_level: f32 },
    /// Две 3D-LUT: центр (`low`) и угол (`high`), интерполяция по `log2(L)`.
    DualWhiteLevel { low: f32, high: f32 },
}

/// Запечённый набор 3D-LUT для выбранной схемы белого точки.
pub struct ColorLutEvaluator {
    scheme: ColorLutScheme,
    lut_low: BakedColorLut,
    lut_high: Option<BakedColorLut>,
}

impl ColorLutEvaluator {
    pub fn build(
        params: &IspParams,
        size: usize,
        shaper: LogShaper,
        scheme: ColorLutScheme,
    ) -> Result<Self, ColorLutProbeError> {
        match scheme {
            ColorLutScheme::SingleWhiteLevel { white_level } => Ok(Self {
                scheme,
                lut_low: BakedColorLut::bake(params, size, shaper, white_level)?,
                lut_high: None,
            }),
            ColorLutScheme::DualWhiteLevel { low, high } => {
                if !(low.is_finite() && high.is_finite() && low >= 1.0 && high >= low) {
                    return Err(ColorLutProbeError::InvalidDualWhiteRange);
                }
                let (lut_low, lut_high) = if params.tone_base.working_stage().is_some() && high > low + 1e-4 {
                    (
                        BakedColorLut::bake(params, size, shaper, low)?,
                        Some(BakedColorLut::bake(params, size, shaper, high)?),
                    )
                } else {
                    (BakedColorLut::bake(params, size, shaper, low)?, None)
                };
                Ok(Self {
                    scheme,
                    lut_low,
                    lut_high,
                })
            }
        }
    }

    /// Оценка сигнала экрана `[0, 1]³` через 3D-LUT для `camera_rgb` и локального белого `white_level`.
    pub fn evaluate_camera_rgb(&self, params: &IspParams, camera_rgb: [f32; 3], white_level: f32) -> [f32; 3] {
        let xyz_d50 = params.color.camera_to_xyz_d50().apply(camera_rgb);
        let Some(base) = params.tone_base.working_stage() else {
            let scene_linear = params.color.xyz_d50_to_scene().apply(xyz_d50);
            let entering = params.gamut_compression.compress_pixel(scene_linear);
            return self.lut_low.sample_trilinear(entering);
        };
        let working_scene = base.xyz_d50_to_working(xyz_d50);
        let entering = apply_working_input(&params.tone_base, working_scene).unwrap_or([0.0; 3]);

        match (self.scheme, &self.lut_high) {
            (ColorLutScheme::SingleWhiteLevel { .. }, _) | (_, None) => self.lut_low.sample_trilinear(entering),
            (ColorLutScheme::DualWhiteLevel { low, high }, Some(lut_high)) => {
                let l_clamped = white_level.clamp(low, high);
                let low_out = self.lut_low.sample_trilinear(entering);
                let high_out = lut_high.sample_trilinear(entering);
                let alpha = (l_clamped.log2() - low.log2()) / (high.log2() - low.log2());
                [
                    low_out[0] + (high_out[0] - low_out[0]) * alpha,
                    low_out[1] + (high_out[1] - low_out[1]) * alpha,
                    low_out[2] + (high_out[2] - low_out[2]) * alpha,
                ]
            }
        }
    }
}

/// Точный расчёт `display_encoded` для одного пикселя `camera_rgb` и `white_level` (эталон сравнения).
pub fn exact_encoded_pixel(params: &IspParams, camera_rgb: [f32; 3], white_level: f32) -> [f32; 3] {
    if let Some(log) = &params.log_acescct {
        let xyz_d50 = params.color.camera_to_xyz_d50().apply(camera_rgb);
        let working = log.xyz_d50_to_working.apply(xyz_d50);
        let ap1 = log.working_to_ap1.apply(working).map(|c| c * log.exposure_scale);
        return ap1.map(acescct_encode);
    }
    let transfer = params.output_profile.transfer();
    if let Some(base) = params.tone_base.working_stage() {
        let xyz_d50 = params.color.camera_to_xyz_d50().apply(camera_rgb);
        let working_scene = base.xyz_d50_to_working(xyz_d50);
        let entering = apply_working_input(&params.tone_base, working_scene).unwrap_or([0.0; 3]);
        let boost = params.hdr_mapping.map_or(1.0, |hdr| {
            hdr_highlight_boost(entering, hdr.scene_diffuse_white, hdr.peak_ratio)
        });
        let shaped = base.map_entering_pixel(entering, white_level);
        let looked = if params.look.has_no_display_stages() {
            shaped
        } else {
            params.look.apply_to_pixel(shaped)
        };
        base.to_output(looked).map(|c| transfer.encode(c * boost))
    } else {
        let xyz_d50 = params.color.camera_to_xyz_d50().apply(camera_rgb);
        let scene_linear = params.color.xyz_d50_to_scene().apply(xyz_d50);
        let in_gamut = params.gamut_compression.compress_pixel(scene_linear);
        let boost = params.hdr_mapping.map_or(1.0, |hdr| {
            hdr_highlight_boost(in_gamut, hdr.scene_diffuse_white, hdr.peak_ratio)
        });
        let toned = params.tone.map_pixel(in_gamut);
        let looked = if params.look.has_no_display_stages() {
            toned
        } else {
            params.look.apply_to_pixel(toned)
        };
        looked.map(|c| transfer.encode(c.clamp(0.0, 1.0) * boost))
    }
}

/// Сводка отклонения 3D-LUT от точного цветового хвоста в кодах 10 бит (`0..=1023`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LutAccuracyReport {
    pub max_code_diff: u32,
    pub mean_code_diff: f64,
    pub diff_ge_2_count: usize,
    pub total_pixels: usize,
}

/// Измеряет ошибку 3D-LUT на изображении `camera_rgb` с попиксельными уровнями белого `white_levels`.
pub fn measure_lut_accuracy(
    params: &IspParams,
    evaluator: &ColorLutEvaluator,
    image: &LinearCameraRgb,
    white_levels: &[f32],
) -> LutAccuracyReport {
    let mut max_code_diff = 0_u32;
    let mut sum_diff = 0_u64;
    let mut diff_ge_2_count = 0_usize;
    for (&rgb, &white) in image.pixels().iter().zip(white_levels.iter()) {
        let exact = exact_encoded_pixel(params, rgb, white);
        let approx = evaluator.evaluate_camera_rgb(params, rgb, white);
        let mut pixel_max = 0_u32;
        for c in 0..3 {
            let q_exact = (exact[c].clamp(0.0, 1.0) * 1023.0).round() as i32;
            let q_approx = (approx[c].clamp(0.0, 1.0) * 1023.0).round() as i32;
            let diff = (q_exact - q_approx).unsigned_abs();
            pixel_max = pixel_max.max(diff);
            sum_diff += u64::from(diff);
        }
        max_code_diff = max_code_diff.max(pixel_max);
        if pixel_max >= 2 {
            diff_ge_2_count += 1;
        }
    }
    let total_pixels = image.pixels().len();
    LutAccuracyReport {
        max_code_diff,
        mean_code_diff: sum_diff as f64 / (total_pixels.max(1) * 3) as f64,
        diff_ge_2_count,
        total_pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demosaic::DemosaicMethod;
    use crate::image::{DisplayGamut, space};
    use crate::params::{FrameInputs, ProcessingControls};
    use crate::sensor::SensorDescription;
    use crate::test_patterns::{color_bars, zone_plate};
    use crate::test_support::{lamp_neutral, main_camera_calibration, main_camera_passport};
    use camera_contract::geometry::PixelSize;

    fn test_params() -> IspParams {
        let passport = main_camera_passport();
        let sensor = SensorDescription::from_stream_passport(&passport, &main_camera_calibration()).unwrap();
        let frame = FrameInputs {
            levels: sensor.static_levels(),
        };
        let controls = ProcessingControls::with_defaults(lamp_neutral(), DemosaicMethod::Quality, DisplayGamut::Srgb);
        IspParams::resolve(&sensor, &frame, &controls).unwrap()
    }

    /// Физически допустимые отсчёты сенсора в центре (каждый канал <= 1.0) + мишени `ColorBars` и `ZonePlate`.
    fn center_sensor_probe_image() -> LinearCameraRgb {
        let mut pixels = Vec::new();
        let levels = [0.001_f32, 0.005, 0.02, 0.08, 0.18, 0.45, 0.75, 1.0];
        for &r in &levels {
            for &g in &levels {
                for &b in &levels {
                    pixels.push([r, g, b]);
                }
            }
        }
        let bars = color_bars(PixelSize::new(28, 28), 0.9).unwrap();
        pixels.extend_from_slice(bars.pixels());
        let plate = zone_plate(PixelSize::new(28, 28), 0.3).unwrap();
        pixels.extend_from_slice(plate.pixels());
        let count = pixels.len() as u32;
        LinearCameraRgb::from_pixels(PixelSize::new(count, 1), pixels, space::CameraRgb).unwrap()
    }

    /// Физически допустимые пары `(rgb, white_level)` для угла/центра: `rgb[c] <= white_level`.
    fn varied_white_probe() -> (LinearCameraRgb, Vec<f32>) {
        let mut pixels = Vec::new();
        let mut whites = Vec::new();
        let fractions = [0.001_f32, 0.01, 0.05, 0.18, 0.45, 0.85, 1.0];
        for step in 0..11 {
            let white = 1.0 + 0.5 * step as f32; // L ∈ [1.0, 6.0]
            for &fr in &fractions {
                for &fg in &fractions {
                    for &fb in &fractions {
                        pixels.push([fr * white, fg * white, fb * white]);
                        whites.push(white);
                    }
                }
            }
        }
        let count = pixels.len() as u32;
        let image = LinearCameraRgb::from_pixels(PixelSize::new(count, 1), pixels, space::CameraRgb).unwrap();
        (image, whites)
    }

    #[test]
    fn shaper_round_trips_inside_domain() {
        let shaper = LogShaper::default_10bit();
        for &x in &[0.0_f32, 0.0005, 0.005, 0.05, 0.18, 1.0, 4.0, 8.0] {
            let err = (shaper.decode(shaper.encode(x)) - x).abs();
            assert!(err < 1e-5, "x={x}, err={err}");
        }
    }

    #[test]
    fn log_shaper_lut_accuracy_improves_with_grid_size_and_tighter_max_value() {
        let params = test_params();
        let probe = center_sensor_probe_image();
        let whites_center = vec![1.0_f32; probe.pixels().len()];

        let shaper_8 = LogShaper::new(1.0 / 1024.0, 8.0).unwrap();
        let shaper_16 = LogShaper::new(1.0 / 1024.0, 16.0).unwrap();

        let eval_33_8 = ColorLutEvaluator::build(
            &params,
            33,
            shaper_8,
            ColorLutScheme::SingleWhiteLevel { white_level: 1.0 },
        )
        .unwrap();
        let eval_65_8 = ColorLutEvaluator::build(
            &params,
            65,
            shaper_8,
            ColorLutScheme::SingleWhiteLevel { white_level: 1.0 },
        )
        .unwrap();
        let eval_33_16 = ColorLutEvaluator::build(
            &params,
            33,
            shaper_16,
            ColorLutScheme::SingleWhiteLevel { white_level: 1.0 },
        )
        .unwrap();

        let rep_33_8 = measure_lut_accuracy(&params, &eval_33_8, &probe, &whites_center);
        let rep_65_8 = measure_lut_accuracy(&params, &eval_65_8, &probe, &whites_center);
        let rep_33_16 = measure_lut_accuracy(&params, &eval_33_16, &probe, &whites_center);

        let natural_bars = color_bars(PixelSize::new(28, 28), 0.9).unwrap();
        let natural_plate = zone_plate(PixelSize::new(28, 28), 0.3).unwrap();
        let nat_whites = vec![1.0_f32; natural_bars.pixels().len()];
        let rep_bars_33 = measure_lut_accuracy(&params, &eval_33_8, &natural_bars, &nat_whites);
        let rep_bars_65 = measure_lut_accuracy(&params, &eval_65_8, &natural_bars, &nat_whites);
        let rep_plate_33 = measure_lut_accuracy(&params, &eval_33_8, &natural_plate, &nat_whites);
        let rep_plate_65 = measure_lut_accuracy(&params, &eval_65_8, &natural_plate, &nat_whites);

        eprintln!(
            "Center probe (max_val=8): 33^3 max={} mean={:.4} ge2={}/{} | 65^3 max={} mean={:.4} ge2={} | 33^3(max_val=16) max={} mean={:.4}",
            rep_33_8.max_code_diff,
            rep_33_8.mean_code_diff,
            rep_33_8.diff_ge_2_count,
            rep_33_8.total_pixels,
            rep_65_8.max_code_diff,
            rep_65_8.mean_code_diff,
            rep_65_8.diff_ge_2_count,
            rep_33_16.max_code_diff,
            rep_33_16.mean_code_diff,
        );
        eprintln!(
            "ColorBars(0.9, max_val=8): 33^3 max={} mean={:.4} | 65^3 max={} mean={:.4}",
            rep_bars_33.max_code_diff,
            rep_bars_33.mean_code_diff,
            rep_bars_65.max_code_diff,
            rep_bars_65.mean_code_diff,
        );
        eprintln!(
            "ZonePlate(max_val=8): 33^3 max={} mean={:.4} | 65^3 max={} mean={:.4}",
            rep_plate_33.max_code_diff,
            rep_plate_33.mean_code_diff,
            rep_plate_65.max_code_diff,
            rep_plate_65.mean_code_diff,
        );

        assert!(
            rep_65_8.max_code_diff <= rep_33_8.max_code_diff,
            "65^3 должно быть не хуже 33^3"
        );
        assert!(
            rep_65_8.mean_code_diff < rep_33_8.mean_code_diff,
            "65^3 должно уменьшать среднюю ошибку"
        );
        assert!(
            rep_33_8.mean_code_diff <= rep_33_16.mean_code_diff,
            "сужение max_value до 8.0 должно уменьшать среднюю ошибку против 16.0"
        );
    }

    #[test]
    fn dual_white_level_reduces_corner_error_compared_to_single_center_white() {
        let params = test_params();
        let (probe, whites_varied) = varied_white_probe();
        let shaper = LogShaper::default_10bit();

        let single_33 = ColorLutEvaluator::build(
            &params,
            33,
            shaper,
            ColorLutScheme::SingleWhiteLevel { white_level: 1.0 },
        )
        .unwrap();
        let dual_33 = ColorLutEvaluator::build(
            &params,
            33,
            shaper,
            ColorLutScheme::DualWhiteLevel { low: 1.0, high: 6.0 },
        )
        .unwrap();
        let dual_65 = ColorLutEvaluator::build(
            &params,
            65,
            shaper,
            ColorLutScheme::DualWhiteLevel { low: 1.0, high: 6.0 },
        )
        .unwrap();

        let rep_single_33 = measure_lut_accuracy(&params, &single_33, &probe, &whites_varied);
        let rep_dual_33 = measure_lut_accuracy(&params, &dual_33, &probe, &whites_varied);
        let rep_dual_65 = measure_lut_accuracy(&params, &dual_65, &probe, &whites_varied);
        eprintln!(
            "Valid sensor L∈[1,6] (max_val=8): single33 max={} mean={:.4} ge2={}/{} | dual33 max={} mean={:.4} ge2={} | dual65 max={} mean={:.4} ge2={}",
            rep_single_33.max_code_diff,
            rep_single_33.mean_code_diff,
            rep_single_33.diff_ge_2_count,
            rep_single_33.total_pixels,
            rep_dual_33.max_code_diff,
            rep_dual_33.mean_code_diff,
            rep_dual_33.diff_ge_2_count,
            rep_dual_65.max_code_diff,
            rep_dual_65.mean_code_diff,
            rep_dual_65.diff_ge_2_count,
        );
        assert!(
            rep_dual_33.max_code_diff < rep_single_33.max_code_diff,
            "DualWhiteLevel обязан уменьшать максимальную ошибку в углах"
        );
        assert!(
            rep_dual_33.mean_code_diff < rep_single_33.mean_code_diff,
            "DualWhiteLevel обязан уменьшать среднюю ошибку в углах"
        );
        assert!(
            rep_dual_65.mean_code_diff < rep_dual_33.mean_code_diff,
            "Dual 65^3 обязан быть точнее Dual 33^3"
        );
    }

    #[test]
    fn white_aligned_dual_65_supports_all_four_tone_bases_on_probe_highlights() {
        use crate::tone::aces::AcesSettings;
        use crate::tone::agx_settings::AgxSettings;
        use crate::tone::base::ToneBase;
        use crate::tone::filmic::FilmicSettings;

        let passport = main_camera_passport();
        let sensor = SensorDescription::from_stream_passport(&passport, &main_camera_calibration()).unwrap();
        let frame = FrameInputs {
            levels: sensor.static_levels(),
        };
        let (probe, whites_varied) = varied_white_probe();
        let shaper = LogShaper::for_white_level(6.0);

        for (name, tone_base) in [
            ("AgX", ToneBase::Agx(AgxSettings::default())),
            ("ACES", ToneBase::Aces(AcesSettings::default())),
            ("filmic", ToneBase::Filmic(FilmicSettings::default())),
            ("Legacy", ToneBase::Legacy),
        ] {
            let mut controls =
                ProcessingControls::with_defaults(lamp_neutral(), DemosaicMethod::Quality, DisplayGamut::Srgb);
            controls.tone_base = tone_base;
            let params = IspParams::resolve(&sensor, &frame, &controls).unwrap();
            let eval = ColorLutEvaluator::build(
                &params,
                65,
                shaper,
                ColorLutScheme::DualWhiteLevel { low: 1.0, high: 6.0 },
            )
            .unwrap();
            let rep = measure_lut_accuracy(&params, &eval, &probe, &whites_varied);
            // Найдём худший пиксель для диагностики корневой причины.
            let mut worst = (0_u32, [0.0_f32; 3], 0.0_f32, [0.0_f32; 3], [0.0_f32; 3]);
            for (&rgb, &w) in probe.pixels().iter().zip(whites_varied.iter()) {
                let ex = exact_encoded_pixel(&params, rgb, w);
                let ap = eval.evaluate_camera_rgb(&params, rgb, w);
                let d = (0..3)
                    .map(|c| {
                        ((ex[c].clamp(0.0, 1.0) * 1023.0).round() as i32
                            - (ap[c].clamp(0.0, 1.0) * 1023.0).round() as i32)
                            .unsigned_abs()
                    })
                    .max()
                    .unwrap_or(0);
                if d > worst.0 {
                    worst = (d, rgb, w, ex, ap);
                }
            }
            assert!(
                rep.max_code_diff <= 38,
                "{name}: слишком большой пик ошибки LUT = {} кодов",
                rep.max_code_diff
            );
            assert!(
                rep.mean_code_diff <= 3.5,
                "{name}: слишком большая средняя ошибка LUT = {}",
                rep.mean_code_diff
            );
        }
    }
}
