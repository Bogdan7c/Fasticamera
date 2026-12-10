//! Зажим числового ввода в допустимый диапазон (решение владельца 09.12.2026, пункт C).
//!
//! Число с клавиатуры вне диапазона не отвергается, а прижимается к ближайшей границе, и экран
//! коротко сообщает об этом («Максимум 220 Мбит/с»). Диапазоны живут рядом со своими newtype
//! ([`crate::ManualBitrateMbps`], [`crate::StabilizationSensitivity`], [`crate::AudioGainDb`]) —
//! это единственный источник правды и для проверки файла, и для экрана.

/// Что сделал зажим с введённым числом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeClamp {
    /// Число уже было в диапазоне — взято как есть.
    WithinRange,
    /// Число было меньше минимума — поднято до минимума.
    RaisedToMinimum,
    /// Число было больше максимума — опущено до максимума.
    LoweredToMaximum,
}

/// Значение после зажима вместе с тем, что с ним произошло.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Clamped<T> {
    /// Допустимое значение, которое надо применить.
    pub value: T,
    /// Было ли число прижато к границе (экран показывает уведомление, если да).
    pub clamp: RangeClamp,
}

impl<T> Clamped<T> {
    /// Прижато ли число к границе диапазона.
    pub const fn was_clamped(&self) -> bool {
        !matches!(self.clamp, RangeClamp::WithinRange)
    }
}

/// Прижимает `requested` к `min..=max` и сообщает, к какой границе (общий шаг для всех newtype).
pub(crate) const fn clamp_to_range(requested: i64, min: i64, max: i64) -> (i64, RangeClamp) {
    if requested < min {
        (min, RangeClamp::RaisedToMinimum)
    } else if requested > max {
        (max, RangeClamp::LoweredToMaximum)
    } else {
        (requested, RangeClamp::WithinRange)
    }
}
