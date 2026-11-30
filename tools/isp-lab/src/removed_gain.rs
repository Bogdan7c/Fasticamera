//! Усиление вида «что убрано»: чистая логика без GPU и окна.
//!
//! Разность «до − после» у хорошего шумодава — доли процента белого, глазу её не видно. Поэтому вид умножает
//! разность на усиление: серый 0,5 — «ничего не убрано», отклонение от него — убранное, помноженное на усиление.
//! Если в убранном видны контуры и фактура — шумодав ест детали.

/// Наименьшее усиление: разность как есть.
pub const MIN_REMOVED_GAIN: f32 = 1.0;
/// Наибольшее усиление: при ×64 разность в 0,8 % белого уже даёт полный размах серого.
pub const MAX_REMOVED_GAIN: f32 = 64.0;
/// Усиление по умолчанию: ×8 — шум в несколько процентов белого виден, а сильный шумодав ещё не упирается в белое.
pub const DEFAULT_REMOVED_GAIN: f32 = 8.0;

/// Усиление не подходит.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("усиление {value} вне диапазона {MIN_REMOVED_GAIN}…{MAX_REMOVED_GAIN} или не число")]
pub struct RemovedGainError {
    /// Отвергнутое значение.
    pub value: f32,
}

/// Усиление вида «что убрано», проверенное: конечное, в `MIN_REMOVED_GAIN..=MAX_REMOVED_GAIN`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RemovedGain(f32);

impl RemovedGain {
    /// Проверенное усиление.
    pub fn try_new(value: f32) -> Result<Self, RemovedGainError> {
        if value.is_finite() && (MIN_REMOVED_GAIN..=MAX_REMOVED_GAIN).contains(&value) {
            Ok(Self(value))
        } else {
            Err(RemovedGainError { value })
        }
    }

    /// Множитель.
    pub fn factor(self) -> f32 {
        self.0
    }

    /// Ближайшее допустимое усиление к `value` (для ручки окна: ввод с клавиатуры не должен ломать вид). Не число —
    /// значение по умолчанию.
    pub fn clamped(value: f32) -> Self {
        if value.is_nan() {
            return Self::default();
        }
        Self(value.clamp(MIN_REMOVED_GAIN, MAX_REMOVED_GAIN))
    }

    /// Серый уровень картинки для убранного `removed` (в долях белого): `0,5 + removed · усиление`. Эталон формулы
    /// шейдера `removed_view.comp` для тестов.
    pub fn shown_level(self, removed: f32) -> f32 {
        0.5 + removed * self.0
    }
}

impl Default for RemovedGain {
    fn default() -> Self {
        Self(DEFAULT_REMOVED_GAIN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_outside_the_range_or_not_a_number_is_refused_with_its_value() {
        assert_eq!(RemovedGain::try_new(8.0).map(RemovedGain::factor), Ok(8.0));
        for bad in [0.5, 64.5, f32::NAN, f32::INFINITY, -3.0] {
            assert!(RemovedGain::try_new(bad).is_err(), "{bad}");
        }
        assert_eq!(RemovedGain::try_new(100.0), Err(RemovedGainError { value: 100.0 }));
    }

    #[test]
    fn clamped_gain_lands_on_the_nearest_allowed_value() {
        assert_eq!(RemovedGain::clamped(0.0).factor(), MIN_REMOVED_GAIN);
        assert_eq!(RemovedGain::clamped(1000.0).factor(), MAX_REMOVED_GAIN);
        assert_eq!(RemovedGain::clamped(f32::NAN).factor(), DEFAULT_REMOVED_GAIN);
        assert_eq!(RemovedGain::clamped(12.0).factor(), 12.0);
    }

    #[test]
    fn shown_level_is_grey_for_nothing_removed_and_moves_with_the_removed_amount() {
        let gain = RemovedGain::default();
        assert_eq!(gain.shown_level(0.0), 0.5);
        assert!((gain.shown_level(0.01) - 0.58).abs() < 1e-6);
        assert!((gain.shown_level(-0.01) - 0.42).abs() < 1e-6);
    }
}
