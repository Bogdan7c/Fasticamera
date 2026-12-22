//! Формат файлов сумм кадров. Пишет их приёмник сумм прогона, читает сравнитель: типы общие, чтобы формат не разъехался.

use serde::{Deserialize, Serialize};

/// Имя файла сумм кадров видео.
pub const VIDEO_SUMS_FILE_NAME: &str = "video-sums.jsonl";
/// Имя файла сумм кадров экрана.
pub const SCREEN_SUMS_FILE_NAME: &str = "screen-sums.jsonl";

/// Кадр, отданный кодеру видео.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoSumLine {
    /// Номер кадра камеры; `null` — кадр не из камеры (заполнитель перехода).
    pub seq: Option<u64>,
    /// Метка кадра в файле, нс.
    pub pts_ns: i64,
    /// Сумма сырых байтов картинки (без дополнения строк).
    pub sum: u64,
    /// Ширина картинки, пикселей.
    pub width: u32,
    /// Высота картинки, пикселей.
    pub height: u32,
    /// Название формата пикселей.
    pub format: String,
}

/// Кадр экрана.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenSumLine {
    /// Номер тика экрана.
    pub tick: u64,
    /// Номер кадра камеры на экране; `null` — на тике кадра камеры не было.
    pub shown_seq: Option<u64>,
    /// Сумма сырых байтов картинки.
    pub sum: u64,
    /// Ширина картинки, пикселей.
    pub width: u32,
    /// Высота картинки, пикселей.
    pub height: u32,
    /// Название формата пикселей.
    pub format: String,
}
