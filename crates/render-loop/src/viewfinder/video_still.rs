//! Типы запросов и результатов кадра «фото во время записи видео» (`VD19` / A1).
//!
//! Нейтральный словарь между приложением (`fasticamera-app`), mailbox-командами потока рендера и
//! `vulkan_backend::camera::video_still`. Захват идёт прямо из активного `VideoOutputImage`
//! (`VideoFastIsp`) в разрешении видеопотока, без смены режима сенсора и без пропуска видеокадров.

use std::sync::mpsc;

use shell_contract::surface::NativeSurface;

/// Итоговый формат фото, снятого из видеопотока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoStillKind {
    Heif,
    Jpeg,
}

/// Целевой формат фото во время записи видео.
pub enum VideoStillFormat {
    /// HEIF 8-bit прямо через `EncoderInputTarget` + `HeifSurfaceEncoder` без чтения пикселей на CPU.
    Heif {
        /// Входная поверхность аппаратного HEIF-кодера (`ANativeWindow`).
        surface: NativeSurface,
    },
    /// JPEG через асинхронный readback 8-bit RGBA в память хоста (`HostReadbackBuffer`).
    Jpeg,
}

impl std::fmt::Debug for VideoStillFormat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Heif { .. } => formatter.write_str("VideoStillFormat::Heif"),
            Self::Jpeg => formatter.write_str("VideoStillFormat::Jpeg"),
        }
    }
}

/// Запрос на захват одного фото из активного `VideoFastIsp` во время записи видео.
pub struct VideoStillRequest {
    /// Желаемый контейнер/кодек фото (`HEIF` или `JPEG`).
    pub format: VideoStillFormat,
    /// Канал одноразового ответа после завершения асинхронной GPU-работы и чтения/показа.
    pub responder: mpsc::SyncSender<Result<VideoStillCaptureResult, String>>,
}

impl std::fmt::Debug for VideoStillRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoStillRequest")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

/// Готовый результат фото во время видеозаписи, снятого из `VideoFastIsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStillCaptureResult {
    /// Итоговый формат фото.
    pub kind: VideoStillKind,
    /// Ширина фото (равна целевому разрешению видео).
    pub width: u32,
    /// Высота фото (равна целевому разрешению видео).
    pub height: u32,
    /// Байты `R8G8B8A8_UNORM` для JPEG-кодирования (пустой вектор для zero-copy HEIF).
    pub rgba_bytes: Vec<u8>,
    /// Таймштамп сенсора исходного кадра видео-ISP, нс.
    pub sensor_timestamp_nanos: i64,
    /// Номер кадра сенсора.
    pub sequence: u64,
}
