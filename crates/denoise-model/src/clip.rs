//! Можно ли верить значению: обрезка плоскости и насыщение сенсора.
//!
//! Это два разных предела:
//! * **обрезка плоскости** — `min(…, обрезка)` в формуле шва, в единицах плоскости (после
//!   виньетирования и баланса);
//! * **насыщение сенсора** — линейный сигнал `плоскость / g` дошёл до белого. Отсчёт с большим
//!   усилением `g` насыщен уже при значении плоскости `g`, которое может быть НИЖЕ обрезки
//!   плоскости, поэтому одной обрезки мало.
//!
//! На пределе и выше настоящий сигнал не известен (он мог быть сколь угодно больше), модель шума
//! к нему не применима, и складывать его с честными значениями нельзя.

/// Уровень обрезки плоскости, в единицах плоскости. Инвариант: конечный и больше нуля.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct ClipLevel(f32);

/// Уровень обрезки не конечен или не положителен.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("уровень обрезки плоскости должен быть конечным и больше нуля, получено {level}")]
pub struct InvalidClipLevel {
    pub level: f32,
}

impl ClipLevel {
    pub fn new(level: f32) -> Result<Self, InvalidClipLevel> {
        if level.is_finite() && level > 0.0 {
            Ok(Self(level))
        } else {
            Err(InvalidClipLevel { level })
        }
    }

    pub const fn level(self) -> f32 {
        self.0
    }

    /// Значение плоскости относительно обрезки.
    pub fn classify(self, plane_value: f32) -> SampleClip {
        if plane_value >= self.0 {
            SampleClip::AtOrAboveClip
        } else {
            SampleClip::BelowClip
        }
    }
}

/// Значение плоскости относительно обрезки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleClip {
    /// Ниже обрезки.
    BelowClip,
    /// На обрезке или выше: настоящий сигнал не известен.
    AtOrAboveClip,
}

/// С какого линейного сигнала (доля «белый − чёрный») отсчёт считается насыщенным: `1 − ε`.
///
/// Запас `ε` нужен потому, что насыщенный пиксель после вычитания чёрного (с его шумом и
/// округлением уровней) приходит чуть ниже точной единицы. Инвариант: в `(0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct SaturationLevel(f64);

/// Порог насыщения вне `(0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("порог насыщения должен быть в (0, 1] доли белого, получено {level}")]
pub struct InvalidSaturationLevel {
    pub level: f64,
}

impl SaturationLevel {
    /// Умолчание `1 − 0,01`: на 1 % ниже белого. Шум у насыщенного пикселя пропадает (АЦП упёрся),
    /// остаётся только сдвиг уровней чёрного/белого — доли процента; 1 % ловит его с запасом и
    /// почти не задевает честный сигнал. Значение — настройка стенда, а не закон.
    pub const DEFAULT: Self = Self(0.99);

    pub fn new(level: f64) -> Result<Self, InvalidSaturationLevel> {
        if level.is_finite() && level > 0.0 && level <= 1.0 {
            Ok(Self(level))
        } else {
            Err(InvalidSaturationLevel { level })
        }
    }

    pub const fn level(self) -> f64 {
        self.0
    }

    /// Линейный сигнал относительно порога.
    pub fn classify(self, linear_signal: f64) -> SensorSaturation {
        if linear_signal >= self.0 {
            SensorSaturation::Saturated
        } else {
            SensorSaturation::Unsaturated
        }
    }
}

impl Default for SaturationLevel {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Насыщение сенсора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorSaturation {
    /// Линейный сигнал ниже порога.
    Unsaturated,
    /// Сигнал на пороге или выше (или память помечена насыщенной при записи).
    Saturated,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_and_saturation_classify_at_their_thresholds() {
        let clip = ClipLevel::new(1.5).unwrap();
        assert_eq!(clip.classify(1.5), SampleClip::AtOrAboveClip);
        assert_eq!(clip.classify(1.49), SampleClip::BelowClip);
        let saturation = SaturationLevel::new(0.98).unwrap();
        assert_eq!(saturation.classify(0.98), SensorSaturation::Saturated);
        assert_eq!(saturation.classify(0.979), SensorSaturation::Unsaturated);
        assert_eq!(SaturationLevel::default().level(), 0.99);
    }

    #[test]
    fn invalid_levels_are_refused() {
        assert!(ClipLevel::new(0.0).is_err() && ClipLevel::new(f32::NAN).is_err());
        for level in [0.0, 1.01, f64::NAN, -0.5] {
            assert!(SaturationLevel::new(level).is_err(), "{level}");
        }
    }
}
