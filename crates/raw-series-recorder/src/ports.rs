//! Порты рекордера: всё, что зависит от платформы или мира снаружи. Android-реализации живут в
//! приложении, на ПК и в тестах — подставные. Рекордер знает только эти контракты.

use std::io;
use std::path::Path;

use camera_contract::raw_format::RawFormat;
use raw_frame_stream::{RawFrameLease, RawFrameStream};
use raw_series::{BufferLayout, DurableWrite};

/// Байты буфера кадра, видимые только внутри замыкания порта (маппинг буфера нельзя унести).
#[derive(Debug, Clone, Copy)]
pub struct FrameBytes<'mapping> {
    /// ВЕСЬ буфер камеры: `row_stride_bytes × height` байт, как его отдал сенсор.
    pub bytes: &'mapping [u8],
    /// Шаг строки в байтах (RAW10 4096 px → 5120 Б).
    pub row_stride_bytes: u32,
    /// Ширина в пикселях.
    pub width: u32,
    /// Высота в пикселях.
    pub height: u32,
}

impl FrameBytes<'_> {
    /// Раскладка буфера, как её видит формат серии.
    pub fn buffer_layout(&self, format: RawFormat) -> BufferLayout {
        BufferLayout {
            format,
            width: self.width,
            height: self.height,
            row_stride_bytes: self.row_stride_bytes,
            buffer_bytes: self.bytes.len() as u64,
        }
    }
}

/// Не удалось прочитать байты кадра (fence не дождались, буфер не отобразился, замок не взялся).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FrameReadFailure {
    pub message: String,
}

/// Чтение буфера кадра процессором.
///
/// Работает замыканием: на Android маппинг `AHardwareBuffer_lock` не `Send` и живёт ровно на время
/// вызова, поэтому байты нельзя вернуть наружу — их потребляют внутри `visitor`. Порт вызывается
/// только из потока записи.
pub trait FrameBytesPort: Send {
    /// Даёт `visitor` байты буфера `lease`. `Ok` означает, что `visitor` вызван ровно один раз;
    /// `Err` — что он не вызывался (кадр читать нельзя).
    fn with_frame_bytes(
        &self,
        lease: &RawFrameLease,
        visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure>;

    /// Раскладка буфера кадра. По умолчанию — один пробный маппинг; реализация, которая умеет
    /// описать буфер без чтения (`AHardwareBuffer_describe`), может это переопределить.
    fn read_buffer_layout(&self, lease: &RawFrameLease) -> Result<BufferLayout, FrameReadFailure> {
        let format = lease.passport().stream.raw_format;
        let mut layout = None;
        self.with_frame_bytes(lease, &mut |frame| layout = Some(frame.buffer_layout(format)))?;
        layout.ok_or_else(|| FrameReadFailure {
            message: "порт чтения буфера не вызвал замыкание, раскладка неизвестна".to_owned(),
        })
    }
}

/// Не удалось узнать свободное место.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FreeSpaceError {
    pub message: String,
}

/// Свободное место на накопителе, куда пишутся серии.
pub trait FreeSpacePort: Send + Sync {
    /// Сколько байт свободно для записи в каталоге `directory` (он уже существует).
    fn free_bytes(&self, directory: &Path) -> Result<u64, FreeSpaceError>;
}

/// Местное время по календарю: нужно только для имени серии «ГГГГММДД-ЧЧММСС_cam<id>».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Показание часов: местный календарь для имени и стенные миллисекунды для манифеста.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallClockReading {
    pub local: LocalDateTime,
    /// Миллисекунды от эпохи Unix (UTC).
    pub unix_millis: i64,
}

/// Стенные часы. Перевод времени в местное — забота платформы (часовой пояс), не рекордера.
pub trait WallClockPort: Send + Sync {
    fn now(&self) -> WallClockReading;
}

/// Сколько кадров камера потеряла ДО раздачи потребителям (кончился пул буферов). Такие кадры
/// не получают номера потока, поэтому в журнал серии как пропуски попасть не могут; рекордер
/// считает дельту за серию и кладёт её в итог (`LastSeries::camera_dropped_frames`).
pub trait StreamLossPort: Send + Sync {
    /// Накопленный с начала жизни потока счётчик (только растёт).
    fn camera_dropped_frames_total(&self) -> u64;
}

impl StreamLossPort for RawFrameStream {
    fn camera_dropped_frames_total(&self) -> u64 {
        self.counters().dropped_pool_exhausted
    }
}

/// Куда писать байты кадров серии. Отдельный порт, чтобы тест подставил накопитель без места.
/// Приёмник обязан уметь «сбросить на носитель» ([`DurableWrite`]): итог серии пишется после него.
pub trait FramesStoragePort: Send + Sync {
    /// Открывает `frames.bin` по пути `path` на запись; файл обязан быть новым.
    fn open_frames_sink(&self, path: &Path) -> io::Result<Box<dyn DurableWrite + Send>>;
}

/// Файл на накопителе устройства — реализация по умолчанию. Пишет мимо кэша ядра (`O_DIRECT`), а там,
/// где файловая система этого не принимает, — обычной записью; выбранный режим попадает в манифест серии.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileFramesStorage;

impl FramesStoragePort for FileFramesStorage {
    fn open_frames_sink(&self, path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
        crate::frames_file::open_frames_file(path)
    }
}
