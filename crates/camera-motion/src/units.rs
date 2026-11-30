//! Единицы модуля движения: точка буфера, сдвиг часов, расстояние в пикселях.
//!
//! Все координаты — в пикселях RAW-буфера кадра (тот же буфер, что пишет серия и читает ISP):
//! `x` вправо по строке, `y` вниз по строкам, начало — левый верхний угол буфера. Центр пикселя
//! `(i, j)` — точка `(i + 0.5, j + 0.5)`.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Точка в пикселях RAW-буфера кадра.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BufferPoint {
    pub x: f64,
    pub y: f64,
}

impl BufferPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Расстояние до другой точки в пикселях буфера.
    pub fn distance_to(self, other: Self) -> PixelDistance {
        PixelDistance((self.x - other.x).hypot(self.y - other.y))
    }
}

/// Расстояние или ожидаемая ошибка в пикселях RAW-буфера (не уменьшенной яркости).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PixelDistance(pub f64);

impl PixelDistance {
    pub const fn pixels(self) -> f64 {
        self.0
    }
}

/// Поправка к часам гироскопа: сколько наносекунд ПРИБАВИТЬ к времени строки кадра, чтобы получить
/// время в шкале меток гироскопа. Шкала у обоих одна (`CLOCK_BOOTTIME`, V2), но датчик ставит метку
/// с задержкой фильтра, поэтому малый постоянный сдвиг меряется по сериям (сессия denoise 04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClockOffset {
    nanos: i64,
}

impl ClockOffset {
    /// Без поправки.
    pub const ZERO: Self = Self { nanos: 0 };

    pub const fn from_nanos(nanos: i64) -> Self {
        Self { nanos }
    }

    /// Поправка «гироскоп отстаёт на `delay`»: время кадра сдвигается вперёд.
    pub fn gyro_lags_by(delay: Duration) -> Self {
        Self {
            nanos: i64::try_from(delay.as_nanos()).unwrap_or(i64::MAX),
        }
    }

    pub const fn as_nanos(self) -> i64 {
        self.nanos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gyro_lag_moves_frame_time_forward_and_saturates_instead_of_wrapping() {
        assert_eq!(
            ClockOffset::gyro_lags_by(Duration::from_micros(2_500)).as_nanos(),
            2_500_000
        );
        // Задержка больше i64::MAX нс (≈ 292 года) — насыщение, а не переход в отрицательные.
        assert_eq!(ClockOffset::gyro_lags_by(Duration::MAX).as_nanos(), i64::MAX);
    }
}
