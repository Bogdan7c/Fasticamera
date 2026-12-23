//! Кадры-эталоны RAW-сцены (FR124): готовая картинка видео, снятая раз в период без сжатия.
//!
//! По ним сверка сравнивает картинку порта на ПК с картинкой телефона точка в точку. Копия берётся из
//! собственной картинки видеоцепочки тем же сабмитом, что и шаг видео, — одним и тем же кодом на телефоне
//! (кадры пишутся в сцену) и на ПК (кадры пишутся в папку прогона): место копии одно на обе стороны.
//!
//! # Кто за что отвечает
//! * [`ReferenceExchange`] — «включено ли и что брать»: приложение открывает его на сцену (или инструмент
//!   на ПК — на прогон) и закрывает; поток рендера читает на каждом шаге.
//! * Поток рендера выбирает кадр ([`schedule`]), копирует в один из заранее выделенных буферов и после
//!   fence отдаёт приёмнику [`ReferenceSink`]. Он никогда не ждёт: нет свободного буфера — эталон
//!   пропущен и назван приёмнику.
//! * Приёмник пишет на диск и считает суммы НЕ на потоке рендера.
//!
//! Пока обмен закрыт (тумблер выключен), нет ни буферов, ни копий: путь кадра прежний.

mod exchange;
mod pixels;
pub(crate) mod schedule;

use std::sync::Arc;

pub use exchange::{ReferenceExchange, ReferenceRequest, SharedReferenceExchange};
pub use pixels::{ReferencePixels, ReferencePixelsUnreadable};

/// Ключ кадра камеры: тот же, что у записей кадра в сцене и в журнале.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceKey {
    pub sequence: u64,
    /// Метка сенсора, нс (`BOOTTIME`).
    pub sensor_ns: i64,
}

/// Раскладка пикселя картинки цепочки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferencePixelFormat {
    /// `VK_FORMAT_A2B10G10R10_UNORM_PACK32`: слово little-endian, R в младших 10 битах, затем G, B, A.
    A2b10g10r10Unorm,
    /// `VK_FORMAT_R16G16B16A16_SFLOAT`: запасной формат устройства без 10-битной storage-картинки.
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

/// Основные цвета, в которых закодирована картинка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceGamut {
    /// sRGB / BT.709.
    Srgb,
    DisplayP3,
    Bt2020,
    AcesAp1,
}

/// Кривая кодирования картинки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceTransfer {
    Sdr,
    Hlg,
    Pq,
    LogAcescct,
}

/// Цвет картинки. Едет с каждым эталоном: SDR телефона зависит от гаммута его экрана, и сверка обязана видеть,
/// если порт кодировал в другой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceColor {
    pub gamut: ReferenceGamut,
    pub transfer: ReferenceTransfer,
}

/// Снятый эталон без самих пикселей.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceImage {
    pub key: ReferenceKey,
    pub width: u32,
    pub height: u32,
    pub format: ReferencePixelFormat,
    pub color: ReferenceColor,
}

impl ReferenceImage {
    /// Шаг строки, байт: строки лежат подряд без выравнивания.
    pub const fn row_stride_bytes(&self) -> u32 {
        self.width * self.format.bytes_per_pixel()
    }
}

/// Почему очередной эталон не снят.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceSkip {
    /// Все приёмные буферы заняты (видеокарта или приёмник ещё держат прошлые): шаг не ждёт.
    BuffersBusy,
    /// Буфер не выделен или копия не записана.
    CopyFailed { message: String },
    /// Срок настал на показанном кадре, а картинки видеоцепочки с ним нет (путь без единой цепочки, прямая запись).
    NoPicture,
}

/// Куда поток рендера отдаёт эталоны. Методы зовутся НА ПОТОКЕ РЕНДЕРА и не должны ни ждать, ни писать на диск.
pub trait ReferenceSink: Send + Sync {
    /// Копия кадра `key` записана в сабмит шага. Дальше приёмник получит либо [`Self::deliver`], либо
    /// [`Self::skipped`] — если успеет: закрывший заявку раньше обязан сам назвать летящие копии пропущенными.
    fn copy_started(&self, key: ReferenceKey);

    /// Срок настал на кадре `key`, который экран прячет: эталон ждёт ближайшего показанного кадра (о нём скажет
    /// [`Self::copy_started`] или [`Self::skipped`]). Не дождавшегося называет закрывший заявку.
    fn deadline_waiting(&self, _key: ReferenceKey) {}

    /// Копия готова (fence сабмита пройден). Буфер занят, пока `pixels` жив.
    fn deliver(&self, image: ReferenceImage, pixels: ReferencePixels);

    /// Очередной эталон (срок настал на кадре `key`) не снят.
    fn skipped(&self, key: ReferenceKey, reason: ReferenceSkip);
}

/// Какие кадры брать.
#[derive(Clone)]
pub enum ReferenceSelection {
    /// Телефон: первый подготовленный кадр не раньше каждого срока `начало сцены + k × период`, k ≥ 0.
    /// Начало — метка сенсора кадра границы сцены; до границы эталонов нет.
    EveryPeriodFromSceneStart { period: std::time::Duration },
    /// ПК: ровно те кадры, которые назвал владелец прогона (метки эталонов сцены).
    Chosen(Arc<dyn ReferenceChooser>),
}

impl std::fmt::Debug for ReferenceSelection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EveryPeriodFromSceneStart { period } => formatter
                .debug_tuple("EveryPeriodFromSceneStart")
                .field(period)
                .finish(),
            Self::Chosen(_) => formatter.write_str("Chosen"),
        }
    }
}

/// Выбор кадров по метке сенсора кадра, идущего по пути видео.
pub trait ReferenceChooser: Send + Sync {
    fn wants(&self, sensor_ns: i64) -> bool;
}
