//! Как байты кадров попадают в `frames.bin`: требование приёмника к выравниванию и режим записи.
//!
//! # Зачем выравнивание
//! Запись через `O_DIRECT` идёт мимо страничного кэша ядра (DMA из буфера прямо во флеш) и даёт ровное
//! время записи кадра там, где обычный `write()` на телефоне выдаёт пики до десятков миллисекунд. Цена:
//! ядро принимает запись, только если адрес буфера, длина и смещение в файле кратны размеру логического
//! блока. Поэтому:
//! * приёмник сообщает своё требование [`WriteAlignment`] (через [`crate::DurableWrite::alignment`]);
//! * запись кадра в `frames.bin` — это ЗАПИСЬ-ШАГ длиной `frame_record_bytes` = `frame_bytes`, округлённая
//!   вверх до блока; хвост шага добит нулями (полезные байты — первые `frame_bytes`, CRC считается по ним);
//! * смещение следующего кадра всегда кратно блоку.

use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};

/// Что приёмник байт кадров требует от записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAlignment {
    /// Любые адреса, длины и смещения (обычный файл через кэш ядра).
    Unaligned,
    /// Адрес буфера, длина каждой записи и смещение в файле кратны этому числу байт
    /// (размер логического блока накопителя при `O_DIRECT`).
    Block(NonZeroUsize),
}

impl WriteAlignment {
    /// Кратность в байтах; для [`WriteAlignment::Unaligned`] — 1 (кратно всё).
    pub fn block_bytes(self) -> u64 {
        match self {
            Self::Unaligned => 1,
            Self::Block(block) => block.get() as u64,
        }
    }

    /// Длина записи-шага для кадра из `frame_bytes` полезных байт: округление вверх до кратного.
    pub fn round_up(self, frame_bytes: u64) -> u64 {
        round_up_to_block(frame_bytes, self.block_bytes())
    }
}

/// Округляет `bytes` вверх до кратного `block_bytes` (`block_bytes` ≥ 1). При переполнении `u64`
/// возвращает `u64::MAX`: такой «кадр» заведомо не поместится на накопитель.
pub(crate) fn round_up_to_block(bytes: u64, block_bytes: u64) -> u64 {
    bytes.div_ceil(block_bytes.max(1)).saturating_mul(block_bytes.max(1))
}

/// Как фактически писался `frames.bin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum FramesWriteMode {
    /// Мимо страничного кэша (`O_DIRECT`).
    Direct,
    /// Через страничный кэш ядра; `reason` — почему не прямой путь (для людей, не для разбора).
    Buffered { reason: String },
}

impl FramesWriteMode {
    /// Обычная запись через кэш с объяснением, почему так.
    pub fn buffered(reason: impl Into<String>) -> Self {
        Self::Buffered { reason: reason.into() }
    }
}

impl Default for FramesWriteMode {
    /// Для серий, записанных до появления поля: тогда писали только через кэш.
    fn default() -> Self {
        Self::buffered("серия записана до появления режима записи (через кэш ядра)")
    }
}

/// Факты записи `frames.bin`: режим и сколько кадров ушло без копии, а сколько через копию.
///
/// Для приёмника с выравниванием (`O_DIRECT`) кадр ВСЕГДА идёт через собственный буфер писателя
/// (запись прямо из буфера камеры, dma-buf, ядро отвергает с `EFAULT`), поэтому `frames_written_directly`
/// там 0, а `frames_written_via_copy` равен числу кадров. Имена полей сохранены ради совместимости
/// манифестов старых серий.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramesIoFacts {
    /// Режим записи, который выбрал приёмник при открытии `frames.bin`.
    #[serde(default)]
    pub write_mode: FramesWriteMode,
    /// Кадры, записанные прямо из буфера источника без копии: бывает только у приёмника без
    /// требований к выравниванию ([`WriteAlignment::Unaligned`]); при `Block` всегда 0.
    #[serde(default)]
    pub frames_written_directly: u64,
    /// Кадры, прошедшие через собственный выровненный буфер писателя (все кадры при `Block`).
    #[serde(default)]
    pub frames_written_via_copy: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(bytes: usize) -> WriteAlignment {
        WriteAlignment::Block(NonZeroUsize::new(bytes).expect("ненулевой блок"))
    }

    #[test]
    fn round_up_makes_record_length_a_multiple_of_the_block() {
        assert_eq!(
            block(4096).round_up(15_728_640),
            15_728_640,
            "кратная длина не меняется"
        );
        assert_eq!(
            block(4096).round_up(15_120_000),
            15_122_432,
            "ширик 5040×3000 добивается до блока"
        );
        assert_eq!(block(4096).round_up(1), 4096);
        assert_eq!(WriteAlignment::Unaligned.round_up(15_120_000), 15_120_000);
    }

    #[test]
    fn round_up_saturates_instead_of_overflowing() {
        assert_eq!(block(4096).round_up(u64::MAX), u64::MAX);
    }
}
