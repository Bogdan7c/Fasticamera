//! Настройки измерителя: радиусы окон и пороги ровности. Все числа — поля с документированным
//! умолчанием, ничего не зашито в глубине вычислений.

use crate::error::MetricsError;
use crate::zones::ZoneThresholds;

/// Радиус окна в квадратах 2×2 (не в отсчётах мозаики): окно имеет сторону `2·r+1` квадратов.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuadRadius(pub usize);

/// Умолчание для «мелких деталей»: окно 3×3 квадрата (6×6 отсчётов мозаики) — всё, что тоньше
/// примерно шести пикселей сенсора, считается фактурой (листва, ткань, волосы).
pub const DEFAULT_TEXTURE_RADIUS: QuadRadius = QuadRadius(1);

/// Умолчание для «цветных пятен»: окно 17×17 квадратов (34×34 отсчёта). Цветной шум шире этого
/// окна уже не шум, а пятно, которое глаз видит на ровном небе или стене.
pub const DEFAULT_COLOR_BLOTCH_RADIUS: QuadRadius = QuadRadius(8);

/// Умолчание для окна оценки ровности: 9×9 квадратов. Меньше окна пятна, но достаточно большое,
/// чтобы энергия мелких деталей не зависела от одного случайного квадрата.
pub const DEFAULT_FLATNESS_RADIUS: QuadRadius = QuadRadius(4);

/// Участок ровный, если СКО высокочастотной части эталона в окне ровности не выше этого числа
/// (в линейных долях белого). 0,004 ≈ 0,4 % белого: стартовое число — заметно выше остатка шума
/// у эталона из десятков кадров (десятые доли процента) и заметно ниже реальных деталей
/// (проценты). Владелец может поменять после просмотра масок на стенде.
pub const DEFAULT_FLAT_HIGH_PASS_RMS_LIMIT: f32 = 0.004;

/// Относительный сдвиг среднего не считаем, если среднее эталона в зоне по модулю меньше этого
/// (в линейных долях белого): деление на почти ноль даёт мусор, а не меру.
pub const DEFAULT_MIN_ZONE_MEAN_FOR_RELATIVE: f64 = 1.0e-4;

/// Все настройки измерителя кадров.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasureSettings {
    /// Границы зон яркости.
    pub zone_thresholds: ZoneThresholds,
    /// Радиус окна, чьё размытие вычитается для получения мелких деталей (фактуры).
    pub texture_radius: QuadRadius,
    /// Радиус окна для низкочастотной составляющей цвета (пятна).
    pub color_blotch_radius: QuadRadius,
    /// Радиус окна, в котором оценивается энергия мелких деталей эталона (ровность).
    pub flatness_radius: QuadRadius,
    /// Верхний порог СКО мелких деталей эталона, при котором участок считается ровным.
    pub flat_high_pass_rms_limit: f32,
    /// Минимальное по модулю среднее эталона в зоне для относительных величин сдвига.
    pub min_zone_mean_for_relative: f64,
}

impl Default for MeasureSettings {
    fn default() -> Self {
        Self {
            zone_thresholds: ZoneThresholds::default(),
            texture_radius: DEFAULT_TEXTURE_RADIUS,
            color_blotch_radius: DEFAULT_COLOR_BLOTCH_RADIUS,
            flatness_radius: DEFAULT_FLATNESS_RADIUS,
            flat_high_pass_rms_limit: DEFAULT_FLAT_HIGH_PASS_RMS_LIMIT,
            min_zone_mean_for_relative: DEFAULT_MIN_ZONE_MEAN_FOR_RELATIVE,
        }
    }
}

impl MeasureSettings {
    /// Проверяет настройки; вызывается при создании измерителя.
    pub fn validate(&self) -> Result<(), MetricsError> {
        self.zone_thresholds.validate()?;
        for (setting, radius) in [
            ("texture_radius", self.texture_radius),
            ("color_blotch_radius", self.color_blotch_radius),
            ("flatness_radius", self.flatness_radius),
        ] {
            if radius.0 == 0 {
                return Err(MetricsError::InvalidRadius { setting });
            }
        }
        if !self.flat_high_pass_rms_limit.is_finite() || self.flat_high_pass_rms_limit < 0.0 {
            return Err(MetricsError::InvalidThreshold {
                setting: "flat_high_pass_rms_limit",
            });
        }
        if !self.min_zone_mean_for_relative.is_finite() || self.min_zone_mean_for_relative < 0.0 {
            return Err(MetricsError::InvalidThreshold {
                setting: "min_zone_mean_for_relative",
            });
        }
        Ok(())
    }
}
