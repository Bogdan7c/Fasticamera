//! Качество кодирования основной картинки снимка (решение сессии 16: качество задаётся ЗА СНИМОК).
//!
//! Раньше качество жило в конфиге службы записи и читалось рабочим потоком уже после нажатия: смена в
//! настройках между нажатием и сохранением меняла бы снимок «задним числом». Теперь значения фиксируются в
//! плане на момент нажатия и едут с ним до кодера (тот же принцип, что у вида и основы тона).

use serde::Serialize;

/// Качество кодера 1–100 (шкала `HeifWriter` и `Bitmap.compress` Android). 0 запрещён: у платформенных
/// кодеров он значит «наихудшее» и не имеет смысла для снимка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct EncoderQuality(u8);

/// Качество вне диапазона 1–100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("качество кодера {requested} вне диапазона 1–100")]
pub struct InvalidEncoderQuality {
    /// Что запросили.
    pub requested: u32,
}

impl EncoderQuality {
    /// Самое высокое качество шкалы.
    pub const MAX: Self = Self(100);
    /// Качество по умолчанию: 95 — «почти без потерь» для снимка (прежнее значение конфига службы записи).
    pub const DEFAULT: Self = Self(95);

    /// Значение 1–100 для кодера.
    pub fn get(self) -> u8 {
        self.0
    }
}

impl Default for EncoderQuality {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for EncoderQuality {
    type Error = InvalidEncoderQuality;

    fn try_from(quality: u8) -> Result<Self, Self::Error> {
        if (1..=100).contains(&quality) {
            Ok(Self(quality))
        } else {
            Err(InvalidEncoderQuality {
                requested: u32::from(quality),
            })
        }
    }
}

/// Качество обоих основных форматов снимка. Лишний формат кодер просто не читает: план одинаков для HEIF и JPEG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub struct StillQuality {
    /// Качество HEIF (аппаратный кодер).
    pub heif: EncoderQuality,
    /// Качество JPEG (сжатие платформой).
    pub jpeg: EncoderQuality,
}

impl StillQuality {
    /// Оба формата с качеством по умолчанию (константа для `const`-контекста).
    pub const DEFAULT: Self = Self {
        heif: EncoderQuality::DEFAULT,
        jpeg: EncoderQuality::DEFAULT,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_accepts_exactly_one_to_hundred() {
        assert!(EncoderQuality::try_from(0).is_err());
        assert_eq!(EncoderQuality::try_from(1).map(EncoderQuality::get), Ok(1));
        assert_eq!(EncoderQuality::try_from(100).map(EncoderQuality::get), Ok(100));
        assert_eq!(
            EncoderQuality::try_from(101),
            Err(InvalidEncoderQuality { requested: 101 })
        );
    }

    #[test]
    fn default_quality_is_95_for_both_formats() {
        let quality = StillQuality::default();
        assert_eq!((quality.heif.get(), quality.jpeg.get()), (95, 95));
    }
}
