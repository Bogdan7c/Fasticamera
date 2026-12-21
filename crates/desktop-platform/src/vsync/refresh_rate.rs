//! Частота обновления монитора в миллигерцах (так её сообщает winit: 60 Гц = 60 000 мГц).

use std::num::NonZeroU32;
use std::time::Duration;

/// Монитор сообщил частоту ноль: период не определён.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("частота обновления монитора должна быть больше нуля мГц")]
pub struct InvalidRefreshRate;

/// Частота обновления экрана, мГц (не ноль).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshRate(NonZeroU32);

impl RefreshRate {
    /// Из числа миллигерц; ноль — ошибка.
    pub fn from_millihertz(millihertz: u32) -> Result<Self, InvalidRefreshRate> {
        NonZeroU32::new(millihertz).map(Self).ok_or(InvalidRefreshRate)
    }

    /// Из ненулевого значения winit (`MonitorHandle::refresh_rate_millihertz`).
    pub const fn from_non_zero(millihertz: NonZeroU32) -> Self {
        Self(millihertz)
    }

    pub const fn millihertz(self) -> u32 {
        self.0.get()
    }

    /// Период кадра. 60 000 мГц → 16 666 666 нс (деление нацело, как у Choreographer).
    pub fn period(self) -> Duration {
        const NANOS_PER_SECOND_TIMES_1000: u64 = 1_000_000_000_000;
        Duration::from_nanos(NANOS_PER_SECOND_TIMES_1000 / u64::from(self.0.get()))
    }
}
