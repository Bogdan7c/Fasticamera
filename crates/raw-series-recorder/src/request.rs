//! Запрос на серию и ответ на него: то, что видит вызывающий (кнопка затвора, сценарий adb).

use std::num::NonZeroU32;
use std::time::Duration;

use camera_contract::geometry::PixelSize;
use raw_frame_stream::StreamInterruptionCause;
use raw_series::{SeriesId, SeriesOrigin};

/// Запрос на серию.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRequest {
    pub origin: SeriesOrigin,
    pub target: SeriesTarget,
    pub regions: RegionPlan,
}

/// Длина серии. Обе меры считаются по кадрам потока и МЕТКАМ СЕНСОРА, не по стенным часам:
/// горячий телефон может писать медленнее, но серия всё равно покрывает заказанные секунды сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesTarget {
    /// Серия покрывает столько времени сенсора от метки первого кадра: кадры с
    /// `метка − метка_первого < длительности` входят, первый кадр за границей серию закрывает.
    ByDuration(Duration),
    /// Серия покрывает столько кадров потока подряд от первого (по сквозным номерам):
    /// записанные и пропущенные вместе дают заказанное число.
    ByFrames(NonZeroU32),
}

/// Что писать из каждого кадра.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegionPlan {
    /// Весь буфер камеры.
    FullFrame,
    /// Только вырезки (по одной записи на запрос, имена различны).
    Crops(Vec<CropRequest>),
}

/// Одна вырезка кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRequest {
    pub placement: CropPlacement,
    pub size: CropSize,
}

/// Где в полезной области кадра (`valid_area`) лежит вырезка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CropPlacement {
    /// По центру полезной области.
    Center,
    /// В левом верхнем углу полезной области.
    TopLeftCorner,
    /// В правом нижнем углу полезной области.
    BottomRightCorner,
}

impl CropPlacement {
    /// Имя области в серии (по нему читатель находит вырезку).
    pub const fn region_name(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::TopLeftCorner => "corner_top_left",
            Self::BottomRightCorner => "corner_bottom_right",
        }
    }
}

/// Размер вырезки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropSize {
    /// Из конфига рекордера (`default_crop_*`).
    ConfigDefault,
    /// Заказанный; выравнивается ВНИЗ под правила областей (RAW10: ширина кратна 4, высота чётна).
    Explicit(PixelSize),
}

/// Ответ на `RecorderHandle::begin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginOutcome {
    /// Серия идёт: первый кадр получен, каталог создан.
    Started(SeriesId),
    /// Предыдущая серия ещё не закончена. Состояние рекордера не тронуто.
    Busy,
    /// Места мало для заказанной серии. Каталога нет, кадр возвращён камере.
    NotEnoughSpace { free_bytes: u64, needed_bytes: u64 },
    /// Серию начать нельзя; причина названа.
    Unavailable(UnavailableReason),
}

/// Почему серию не удалось начать (каталога серии нет, кроме случая `StorageFailed` — см. там).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnavailableReason {
    /// Запрос противоречит сам себе (нулевая длительность, пустой список вырезок, повторы).
    InvalidRequest(String),
    /// Поток записи остановлен (рекордер выключают или он упал).
    RecorderStopped,
    /// Не удалось узнать свободное место или создать каталог серий.
    StorageUnknown(String),
    /// Первый кадр не пришёл за `first_frame_timeout_ms`.
    NoFrameArrived { waited: Duration },
    /// Поток прервали до первого кадра.
    StreamInterrupted(StreamInterruptionCause),
    /// Приём кадров выключили снаружи.
    ReceivingStopped,
    /// Буфер первого кадра не прочитать: раскладка неизвестна.
    BufferUnreadable(String),
    /// Вырезки не поместились в буфер или нарушают выравнивание.
    RegionsRejected(String),
    /// Каталог или файлы серии создать не удалось (кроме нехватки места).
    StorageFailed(String),
    /// Отмена пришла до первого кадра.
    Cancelled,
}

impl SeriesRequest {
    /// Проверяет запрос на самопротиворечия до того, как рекордер займётся камерой.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if let SeriesTarget::ByDuration(duration) = self.target
            && duration.is_zero()
        {
            return Err("длительность серии равна нулю".to_owned());
        }
        let RegionPlan::Crops(crops) = &self.regions else {
            return Ok(());
        };
        if crops.is_empty() {
            return Err("список вырезок пуст: для всего кадра выберите FullFrame".to_owned());
        }
        for (position, crop) in crops.iter().enumerate() {
            if let CropSize::Explicit(size) = crop.size
                && (size.width == 0 || size.height == 0)
            {
                return Err(format!("вырезка {} имеет нулевой размер", crop.placement.region_name()));
            }
            if crops[..position]
                .iter()
                .any(|earlier| earlier.placement == crop.placement)
            {
                return Err(format!("вырезка {} заказана дважды", crop.placement.region_name()));
            }
        }
        Ok(())
    }
}
