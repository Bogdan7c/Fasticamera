//! Кадры-эталоны (FR124): готовые кадры видео без сжатия, по которым сверка сравнивает картинку порта на ПК с
//! картинкой телефона точка в точку.
//!
//! Это РЕЗУЛЬТАТ телефона, а не вход порта: читатель сцены ([`crate::scene::SceneReader`]) и входы прогона про
//! эталоны не знают, для сверки есть отдельный вход [`ReferenceReader`]. Тем же форматом инструмент на ПК пишет
//! кадры прогона в папку прогона, и обе стороны читаются одинаково.
//!
//! | файл | содержимое |
//! |---|---|
//! | [`REFERENCE_BYTES_FILE_NAME`] | пиксели кадров подряд, строки без выравнивания |
//! | [`REFERENCE_INDEX_FILE_NAME`] | запечатанная строка на кадр (`frame`) или на пропуск (`skipped`) |
//!
//! У каждого кадра своя CRC32C в индексе, поэтому файл пикселей в манифесте сцены не запечатывается (как файлы
//! кадров); индекс — запечатывается. Ключ кадра — номер и метка сенсора кадра камеры.
//!
//! # Место
//! Эталоны сцену не укорачивают: предел объёма сцены считает только кадры сенсора. Эталоны пишутся сверх него —
//! в свой предел и только в место, оставшееся на накопителе после всей сцены ([`ReferenceRoom`]). Тесно на
//! накопителе — эталон жертвуется первым (FR76), его потеря сцену не кончает.

pub mod compare;
mod line;
mod reader;
mod writer;

pub use line::{ReferenceFrameEntry, ReferenceSkipEntry, ReferenceSkipReason};
pub use reader::ReferenceReader;
pub use writer::{ReferenceRoom, ReferenceWrite, ReferenceWriter};

/// Пиксели кадров-эталонов.
pub const REFERENCE_BYTES_FILE_NAME: &str = "reference-video.frames.bin";
/// Индекс кадров-эталонов и пропусков.
pub const REFERENCE_INDEX_FILE_NAME: &str = "reference-video.frames.jsonl";

/// Ключ кадра камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceKey {
    pub sequence: u64,
    /// Метка сенсора, нс (`BOOTTIME` того прогона, что снял кадр).
    pub sensor_ns: i64,
}

/// Раскладка пикселя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReferencePixelFormat {
    /// Слово `u32` little-endian: R в младших 10 битах, затем G, B и два бита альфы.
    #[serde(rename = "a2b10g10r10_unorm")]
    A2b10g10r10Unorm,
    /// Четыре `f16` little-endian на пиксель: R, G, B, A.
    #[serde(rename = "rgba16_float")]
    Rgba16Float,
}

impl ReferencePixelFormat {
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::A2b10g10r10Unorm => 4,
            Self::Rgba16Float => 8,
        }
    }
}

/// Основные цвета, в которых закодированы пиксели.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceGamut {
    /// sRGB / BT.709.
    Srgb,
    DisplayP3,
    Bt2020,
    AcesAp1,
}

/// Кривая кодирования пикселей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceTransfer {
    Sdr,
    Hlg,
    Pq,
    LogAcescct,
}

/// Что за пиксели лежат в кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceFrameInfo {
    pub key: ReferenceKey,
    pub width: u32,
    pub height: u32,
    pub format: ReferencePixelFormat,
    pub gamut: ReferenceGamut,
    pub transfer: ReferenceTransfer,
}

impl ReferenceFrameInfo {
    /// Шаг строки, байт.
    pub const fn row_stride_bytes(&self) -> u64 {
        self.width as u64 * self.format.bytes_per_pixel() as u64
    }

    /// Длина кадра, байт.
    pub const fn byte_length(&self) -> u64 {
        self.row_stride_bytes() * self.height as u64
    }
}
