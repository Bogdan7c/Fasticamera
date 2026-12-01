//! Однобайтовая кодировка счёта накопления и метки насыщения на ячейку 2×2 (бэклог 22, сессия 05c).
//!
//! # Раскладка байта `u8` (`R8_UINT` на GPU)
//! * `0` — памяти в ячейке нет (`frames = 0.0`, не насыщена).
//! * Бит 7 (`0x80`) — метка насыщения (`1` = ячейка записана из насыщенного или обрезанного отсчёта).
//! * Биты `0..6` (`q ∈ 1..=127`) — число сложившихся кадров в фиксированной точке с шагом 0,5:
//!   `frames = 0.5 + 0.5 * q`.
//!   - `q = 1` → `1.0` кадра (точно),
//!   - `q = 2` → `1.5` кадра,
//!   - `q = 3` → `2.0` кадра (точно),
//!   - `q = 31` → `16.0` кадров (точно),
//!   - `q = 127` → `64.0` кадров (точно).
//!
//! Все целые `1..=64` и полуцелые `1.5..=63.5` представляются без ошибки округления, кодировка не
//! зависит от текущего положения ручки «Предел накопления» (смена предела между кадрами не портит
//! накопленную карту).

use crate::clip::SensorSaturation;

/// Наибольшее число кадров, представимое в одном байте с шагом 0,5 (`0.5 + 0.5 * 127`).
pub const MAX_ENCODABLE_COUNT: f32 = 64.0;

/// Маска бита насыщения (бит 7).
pub const SATURATION_BIT: u8 = 0x80;

/// Маска кода счёта (биты 0..6, `0..=127`).
pub const COUNT_MASK: u8 = 0x7f;

/// Раскодированный счёт одной ячейки 2×2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ByteCount {
    /// Число сложившихся кадров (`0.0` — памяти нет; иначе `1.0..=64.0`).
    pub frames: f32,
    /// Насыщена ли ячейка.
    pub saturation: SensorSaturation,
}

impl ByteCount {
    /// Памяти нет (ячейка ещё не писалась или открылась за краем якоря).
    pub const ABSENT: Self = Self {
        frames: 0.0,
        saturation: SensorSaturation::Unsaturated,
    };

    /// Есть ли память в ячейке.
    pub const fn is_present(self) -> bool {
        self.frames > 0.0
    }

    /// Закодировать в один байт (`u8`, двойник `temporal_encode_count_byte` в GLSL).
    ///
    /// Неположительный или нечисловой счёт кодируется как `0` («памяти нет», без метки насыщения).
    /// Значения `> 64.0` зажимаются в `64.0` (`q = 127`); значения `(0, 1)` поднимаются до `1.0` (`q = 1`).
    pub fn encode(frames: f32, saturation: SensorSaturation) -> u8 {
        if !(frames.is_finite() && frames > 0.0) {
            return 0;
        }
        let clamped = frames.clamp(1.0, MAX_ENCODABLE_COUNT);
        // `2 * clamped - 1` для `1.0..=64.0` лежит в `1.0..=127.0`; округление к ближайшему целому
        // (`floor(x + 0.5)`) даёт точное совпадение с `uint(floor(2.0 * clamped - 0.5))` в GLSL.
        let code = (2.0 * clamped - 0.5).floor().clamp(1.0, 127.0) as u8;
        match saturation {
            SensorSaturation::Unsaturated => code,
            SensorSaturation::Saturated => code | SATURATION_BIT,
        }
    }

    /// Раскодировать из байта (`u8`, двойник `temporal_decode_count_byte` в GLSL).
    pub fn decode(byte: u8) -> Self {
        let code = byte & COUNT_MASK;
        if code == 0 {
            return Self::ABSENT;
        }
        let saturation = if (byte & SATURATION_BIT) != 0 {
            SensorSaturation::Saturated
        } else {
            SensorSaturation::Unsaturated
        };
        Self {
            frames: 0.5 + 0.5 * f32::from(code),
            saturation,
        }
    }
}
