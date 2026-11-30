//! Измеритель кадров: один раз готовит всё, что зависит только от эталона (зоны, мелкие детали,
//! маска ровных участков), и затем меряет любое число пар «до/после» без повторной работы.
//!
//! Размытия — через префиксные суммы (`integral`), поэтому кадр 12 Мп меряется за сотни
//! миллисекунд, а не за секунды.

use crate::error::MetricsError;
use crate::integral::{box_mean, high_pass};
use crate::measurement::Measurement;
use crate::measures::FrameMeasures;
use crate::plane::{MosaicPlane, QuadPlanes};
use crate::reference::CleanReference;
use crate::settings::MeasureSettings;
use crate::zone_sums::{BLUE_MINUS_GREEN, LUMA, RED_MINUS_GREEN, ZoneSums, ZoneTexture};
use crate::zones::{ZONE_COUNT, Zone, ZoneMap};

/// Три канала квадратов в порядке `LUMA`, `RED_MINUS_GREEN`, `BLUE_MINUS_GREEN`.
fn channels_of(planes: &QuadPlanes) -> [&[f32]; 3] {
    [planes.luma(), planes.red_minus_green(), planes.blue_minus_green()]
}

/// Измеритель, привязанный к эталону.
pub struct FrameMeter<'reference> {
    reference: &'reference CleanReference,
    settings: MeasureSettings,
    zone_map: ZoneMap,
    /// Мелкие детали эталона (яркость минус её размытие), по квадратам.
    reference_texture: Vec<f32>,
    /// Энергия мелких деталей эталона по зонам — знаменатель сохранения фактуры.
    zone_texture: [ZoneTexture; ZONE_COUNT],
    /// `true` для квадратов, где эталон ровный (малая энергия мелких деталей рядом).
    flat_quads: Vec<bool>,
}

impl<'reference> FrameMeter<'reference> {
    /// Готовит измеритель: проверяет настройки и считает всё, что зависит только от эталона.
    pub fn new(reference: &'reference CleanReference, settings: MeasureSettings) -> Result<Self, MetricsError> {
        settings.validate()?;
        let mean = reference.mean_quads();
        let (width, height) = (mean.width(), mean.height());
        let zone_map = ZoneMap::from_reference_luma(mean.luma(), &settings.zone_thresholds)?;
        let reference_texture = high_pass(mean.luma(), width, height, settings.texture_radius.0);
        let zone_texture = Self::zone_texture(
            &reference_texture,
            reference.variance_of_mean_quads().luma(),
            &zone_map,
            (width, height),
            settings.texture_radius.0,
        );

        // Ровность: локальная энергия мелких деталей эталона не выше порога.
        let detail_energy: Vec<f32> = reference_texture.iter().map(|d| d * d).collect();
        let local_energy = box_mean(&detail_energy, width, height, settings.flatness_radius.0);
        let energy_limit = settings.flat_high_pass_rms_limit * settings.flat_high_pass_rms_limit;
        let flat_quads = local_energy.iter().map(|&energy| energy <= energy_limit).collect();

        Ok(Self {
            reference,
            settings,
            zone_map,
            reference_texture,
            zone_texture,
            flat_quads,
        })
    }

    /// Энергия мелких деталей эталона по зонам за вычетом ожидаемой энергии шума эталона.
    ///
    /// Белый шум дисперсии v после вычитания среднего по окну из `n` квадратов имеет дисперсию
    /// `v·(1 − 1/n)`; окно у границ кадра усечено, поэтому `n` считается по факту.
    fn zone_texture(
        reference_texture: &[f32],
        reference_noise_variance: &[f32],
        zone_map: &ZoneMap,
        (width, height): (usize, usize),
        radius: usize,
    ) -> [ZoneTexture; ZONE_COUNT] {
        let window_cells =
            |position: usize, extent: usize| (position + radius + 1).min(extent) - position.saturating_sub(radius);
        let mut total_energy = [0.0_f64; ZONE_COUNT];
        let mut noise_energy = [0.0_f64; ZONE_COUNT];
        for (quad_index, &detail) in reference_texture.iter().enumerate() {
            let zone_index = zone_map.zone_of(quad_index).index();
            let (quad_x, quad_y) = (quad_index % width, quad_index / width);
            let window_size = (window_cells(quad_x, width) * window_cells(quad_y, height)) as f64;
            total_energy[zone_index] += f64::from(detail) * f64::from(detail);
            noise_energy[zone_index] += f64::from(reference_noise_variance[quad_index]) * (1.0 - 1.0 / window_size);
        }
        std::array::from_fn(|zone_index| ZoneTexture {
            signal_energy: (total_energy[zone_index] - noise_energy[zone_index]).max(0.0),
            noise_share: if total_energy[zone_index] > 0.0 {
                (noise_energy[zone_index] / total_energy[zone_index]).min(1.0)
            } else {
                0.0
            },
        })
    }

    /// Карта зон эталона (для показа масок на стенде и для проверок).
    pub fn zone_map(&self) -> &ZoneMap {
        &self.zone_map
    }

    /// Меряет пару «до» (кадр без обработки) и «после» (кадр после шумодава).
    /// Оба кадра должны совпадать с эталоном по размеру и раскладке.
    ///
    /// Допущение: кадры не входят в серию эталона (иначе их шум коррелирует с шумом эталона,
    /// и вычитание дисперсии эталона даёт небольшую погрешность порядка 1/N).
    pub fn measure(&self, before: &MosaicPlane, after: &MosaicPlane) -> Result<FrameMeasures, MetricsError> {
        self.reference.shape().ensure_matches(before.shape())?;
        self.reference.shape().ensure_matches(after.shape())?;
        let before_quads = before.to_quads();
        let after_quads = after.to_quads();

        let mut sums = [ZoneSums::default(); ZONE_COUNT];
        self.accumulate_residuals(&before_quads, &after_quads, &mut sums);
        self.accumulate_texture(&after_quads, &mut sums);
        self.accumulate_blotches(&before_quads, &after_quads, &mut sums);

        let zones = Zone::ALL.map(|zone| -> Measurement<_> {
            sums[zone.index()].finish(self.zone_texture[zone.index()], &self.settings)
        });
        Ok(FrameMeasures { zones })
    }

    /// Разности «кадр − эталон» по каналам и шум самого эталона — по зонам.
    fn accumulate_residuals(&self, before: &QuadPlanes, after: &QuadPlanes, sums: &mut [ZoneSums; ZONE_COUNT]) {
        let mean = self.reference.mean_quads();
        let noise = self.reference.variance_of_mean_quads();
        let (mean_channels, before_channels, after_channels) =
            (channels_of(mean), channels_of(before), channels_of(after));
        for quad_index in 0..self.zone_map_len() {
            let zone_sums = &mut sums[self.zone_map.zone_of(quad_index).index()];
            zone_sums.quad_count += 1;
            zone_sums.reference_luma_sum += f64::from(mean.luma()[quad_index]);
            zone_sums.reference_luma_variance_sum += f64::from(noise.luma()[quad_index]);
            zone_sums.reference_color_variance_sum +=
                0.5 * f64::from(noise.red_minus_green()[quad_index] + noise.blue_minus_green()[quad_index]);
            for channel in [LUMA, RED_MINUS_GREEN, BLUE_MINUS_GREEN] {
                let reference_value = mean_channels[channel][quad_index];
                zone_sums.before[channel].push(before_channels[channel][quad_index] - reference_value);
                zone_sums.after[channel].push(after_channels[channel][quad_index] - reference_value);
            }
        }
    }

    /// Числитель сохранения фактуры: Σ hp(после)·hp(эталон).
    fn accumulate_texture(&self, after: &QuadPlanes, sums: &mut [ZoneSums; ZONE_COUNT]) {
        let (width, height) = (after.width(), after.height());
        let after_texture = high_pass(after.luma(), width, height, self.settings.texture_radius.0);
        for (quad_index, (&after_detail, &reference_detail)) in
            after_texture.iter().zip(&self.reference_texture).enumerate()
        {
            sums[self.zone_map.zone_of(quad_index).index()].texture_cross_sum +=
                f64::from(after_detail) * f64::from(reference_detail);
        }
    }

    /// Низкочастотная часть цветоразностей (кадр − эталон) на ровных квадратах.
    fn accumulate_blotches(&self, before: &QuadPlanes, after: &QuadPlanes, sums: &mut [ZoneSums; ZONE_COUNT]) {
        let mean = self.reference.mean_quads();
        let (width, height) = (mean.width(), mean.height());
        let radius = self.settings.color_blotch_radius.0;
        let low_frequency_residual = |frame: &[f32], reference: &[f32]| {
            let residual: Vec<f32> = frame.iter().zip(reference).map(|(value, base)| value - base).collect();
            box_mean(&residual, width, height, radius)
        };
        let before_blotches = [
            low_frequency_residual(before.red_minus_green(), mean.red_minus_green()),
            low_frequency_residual(before.blue_minus_green(), mean.blue_minus_green()),
        ];
        let after_blotches = [
            low_frequency_residual(after.red_minus_green(), mean.red_minus_green()),
            low_frequency_residual(after.blue_minus_green(), mean.blue_minus_green()),
        ];
        for quad_index in (0..self.zone_map_len()).filter(|&index| self.flat_quads[index]) {
            let zone_sums = &mut sums[self.zone_map.zone_of(quad_index).index()];
            for color in 0..2 {
                zone_sums.blotch_before[color].push(before_blotches[color][quad_index]);
                zone_sums.blotch_after[color].push(after_blotches[color][quad_index]);
            }
        }
    }

    fn zone_map_len(&self) -> usize {
        self.flat_quads.len()
    }
}

#[cfg(test)]
#[path = "meter_tests.rs"]
mod tests;
