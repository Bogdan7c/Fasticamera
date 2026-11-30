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

/// Накопленные с начала жизни потока счётчики, которые рекордер переносит в итог серии. Только растут;
/// за серию рекордер берёт разность «при закрытии минус при начале» ([`StreamLossTotals::since`]).
///
/// Потерь камеры здесь нет: это свойство кадра (`RawFrameLease::camera_loss_before`), и рекордер
/// складывает его ровно по кадрам серии — разность счётчика захватила бы дыры до первого кадра серии
/// и после последнего. Исчерпание пула — событие прохода слива reader-а, а не кадра: к кадру его не
/// привязать, поэтому оно остаётся разностью (окно чуть шире серии: от снимка до включения приёма до
/// закрытия; для признака «пул впритык» это не важно).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamLossTotals {
    /// Сколько раз reader камеры упёрся в предел пула. Кадр при этом НЕ потерян: он ждёт в очереди
    /// reader-а, приходит позже и получает номер потока, как все (в журнале серии он есть).
    pub reader_pool_exhaustions: u64,
}

impl StreamLossTotals {
    /// Приращение с момента `start`. Счётчики монотонны; «стало меньше» (чужой сброс) даёт ноль, а не
    /// перенос через ноль.
    pub fn since(self, start: StreamLossTotals) -> StreamLossTotals {
        StreamLossTotals {
            reader_pool_exhaustions: self
                .reader_pool_exhaustions
                .saturating_sub(start.reader_pool_exhaustions),
        }
    }
}

/// Откуда рекордер берёт счётчики потока за серию. Считает их не рекордер: исчерпание пула видит
/// сторона reader-а (потери камеры приходят с каждым кадром, см. [`StreamLossTotals`]).
pub trait StreamLossPort: Send + Sync {
    /// Текущие накопленные значения.
    fn loss_totals(&self) -> StreamLossTotals;
}

impl StreamLossPort for RawFrameStream {
    fn loss_totals(&self) -> StreamLossTotals {
        StreamLossTotals {
            reader_pool_exhaustions: self.counters().dropped_pool_exhausted,
        }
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
