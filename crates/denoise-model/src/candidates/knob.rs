//! Схема ручек кандидатов: диапазон и умолчание (данные для стенда и проверки значений). Общая у всех кандидатов,
//! а сами ручки — свои у каждого (README, «Ручки на стенде»).

/// Диапазон и умолчание ручки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnobRange {
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

impl KnobRange {
    /// Значение конечно и лежит в диапазоне (края включены).
    pub(crate) fn admits(self, value: f32) -> bool {
        value.is_finite() && (self.min..=self.max).contains(&value)
    }
}
