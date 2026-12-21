//! Ошибки записи и чтения сцены. Каждая несёт место ([`ScenePlace`]) или кадр.

use std::io;
use std::path::PathBuf;

use camera_contract::frame_passport::FrameSequence;
use shell_contract::clock::BoottimeNanos;

use super::camera_description::{CameraName, InvalidCameraName};
use super::config_part::ConfigPart;
use super::files::ScenePlace;
use super::memory::{MemoryOwner, SceneFrameRef};
use super::segment::{InvalidFramesNotRecorded, SceneStream};
use super::sensor::{InvalidSensorDescriptor, SensorKind, SensorStreamId};
use crate::error::SeriesReadError;
use crate::events::FrameIndex;
use crate::layout::LayoutError;
use crate::manifest::ManifestReadError;
use crate::sealed_json::{Checksum, UnsealError};

/// Ошибка записи сцены.
///
/// После [`Self::OutOfSpace`], [`Self::Io`] и [`Self::SegmentAlignmentChanged`] писать дальше нельзя, сцену
/// можно только закрыть (следующая попытка вернёт [`Self::Poisoned`]). Остальные ошибки — отказ принять
/// неверный вызов: в файлы ничего не попало, запись продолжается.
#[derive(Debug, thiserror::Error)]
pub enum SceneWriteError {
    /// Накопитель заполнен: сцену закрывают исходом `OutOfSpace`.
    #[error("нет места на накопителе при записи {place}")]
    OutOfSpace { place: ScenePlace },
    #[error("ошибка записи {place}: {source}")]
    Io {
        place: ScenePlace,
        #[source]
        source: io::Error,
    },
    #[error("каталог {directory} уже содержит сцену или серию")]
    AlreadyExists { directory: PathBuf },
    #[error("раскладка или области кадра неверны: {0}")]
    Layout(#[from] LayoutError),
    #[error("поток {stream} в сцене уже открыт: продолжить его можно только сменой потока")]
    StreamAlreadyOpened { stream: SceneStream },
    #[error("поток {stream} в сцене не открыт")]
    StreamNotOpened { stream: SceneStream },
    #[error("запись сцены на паузе: кадры не принимаются")]
    Paused,
    #[error("запись сцены не на паузе: продолжать нечего")]
    NotPaused,
    #[error("время {got:?} раньше паузы {paused_at:?}")]
    ResumedBeforePause {
        paused_at: BoottimeNanos,
        got: BoottimeNanos,
    },
    #[error("буфер кадра {actual_bytes} Б, а раскладка ждёт {expected_bytes} Б")]
    BufferLengthMismatch { expected_bytes: u64, actual_bytes: usize },
    #[error("ячейка кадра не подходит потоку: {reason}")]
    StagedFrameRejected { reason: String },
    #[error("кадр {got:?} потока {stream} не позже предыдущего {previous:?}: номер и метка времени обязаны расти")]
    FrameOutOfOrder {
        stream: SceneStream,
        previous: FrameSequence,
        got: FrameSequence,
    },
    /// Новый файл кадров требует выравнивания, под которое не готовились ячейки этого потока.
    #[error("{place}: приёмник требует кратности {required} Б, а поток пишется с {used} Б")]
    SegmentAlignmentChanged {
        place: ScenePlace,
        required: u64,
        used: u64,
    },
    #[error("датчик {sensor}: показание {got:?} не позже предыдущего {previous:?}: метки обязаны расти")]
    SensorOutOfOrder {
        sensor: String,
        previous: BoottimeNanos,
        got: BoottimeNanos,
    },
    #[error("датчик {sensor}: в показании {time:?} есть значение, которое не число")]
    SensorValueNotFinite { sensor: String, time: BoottimeNanos },
    #[error("датчик {sensor}: в показании {time:?} {got} чисел, а по описанию {expected}")]
    SensorValueCountMismatch {
        sensor: String,
        expected: u8,
        got: usize,
        time: BoottimeNanos,
    },
    #[error("датчик {sensor}: потеря названа после {got:?}, а последнее записанное показание {recorded_last:?}")]
    SensorLossAfterMismatch {
        sensor: String,
        recorded_last: Option<BoottimeNanos>,
        got: Option<BoottimeNanos>,
    },
    #[error("датчик вида {kind:?} в сцене уже открыт")]
    SensorAlreadyOpened { kind: SensorKind },
    #[error("датчик с номером {id:?} в сцене не открывали")]
    SensorNotOpened { id: SensorStreamId },
    #[error("в сцене больше датчиков, чем можно пронумеровать")]
    TooManySensors,
    #[error("описание датчика не годится: {0}")]
    InvalidSensor(#[from] InvalidSensorDescriptor),
    #[error("выброшенные при смене потока кадры названы неверно: {0}")]
    InvalidUnrecordedFrames(#[from] InvalidFramesNotRecorded),
    #[error("владелец памяти «{owner}» уже есть в описи: у памяти одна строка")]
    MemoryOwnerAlreadyRecorded { owner: MemoryOwner },
    #[error("конец разгона уже отмечен")]
    WarmUpEndAlreadyMarked,
    #[error("кадр {frame:?} не записан: конец разгона можно отметить только на записанном кадре")]
    WarmUpFrameNotWritten { frame: SceneFrameRef },
    #[error("полный ответ камеры пуст: пустую каплю не записывают, кадр пишут без неё")]
    RawResultEmpty,
    #[error("описание камеры «{camera}» уже сохранено")]
    CameraDescriptionAlreadyStored { camera: CameraName },
    #[error("описание камеры «{camera}» пусто")]
    CameraDescriptionEmpty { camera: CameraName },
    #[error("{0}")]
    InvalidCameraName(#[from] InvalidCameraName),
    #[error("блок звука до объявления формата")]
    AudioNotOpened,
    #[error("блок звука {actual_bytes} Б, а по формату {expected_bytes} Б")]
    AudioLengthMismatch { expected_bytes: u64, actual_bytes: usize },
    #[error("часть конфигурации «{part}» уже сохранена")]
    ConfigAlreadyStored { part: ConfigPart },
    #[error("часть конфигурации «{part}» — не JSON: {source}")]
    ConfigNotJson {
        part: ConfigPart,
        #[source]
        source: serde_json::Error,
    },
    #[error("не удалось сериализовать {place}: {source}")]
    Serialize {
        place: ScenePlace,
        #[source]
        source: serde_json::Error,
    },
    #[error("писатель остановлен после ошибки записи; сцену можно только закрыть")]
    Poisoned,
}

impl SceneWriteError {
    /// Превращает ошибку ввода-вывода в `OutOfSpace` (диск полон) или общий `Io`.
    pub(crate) fn from_io(place: ScenePlace, source: io::Error) -> Self {
        match source.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::OutOfSpace { place },
            _ => Self::Io { place, source },
        }
    }

    /// Это нехватка места?
    pub fn is_out_of_space(&self) -> bool {
        matches!(self, Self::OutOfSpace { .. })
    }
}

/// Ошибка чтения сцены.
#[derive(Debug, thiserror::Error)]
pub enum SceneReadError {
    #[error("не удалось прочитать {place}: {source}")]
    Io {
        place: ScenePlace,
        #[source]
        source: io::Error,
    },
    /// Байты файла не те, что записаны: испорчен или обрезан.
    #[error("{place}: повреждён: {message}")]
    Damaged { place: ScenePlace, message: String },
    /// Файл цел, но его содержание противоречит остальной сцене.
    #[error("{place}: {message}")]
    Inconsistent { place: ScenePlace, message: String },
    #[error(
        "формат версии {found} не поддерживается: эта сборка читает серии версии 1 и сцены версии 2; нужна более новая сборка"
    )]
    UnsupportedVersion { found: u32 },
    /// Манифест не разобрался или это не наш формат.
    #[error("{0}")]
    Manifest(#[from] ManifestReadError),
    /// Серия версии 1 не прочиталась.
    #[error("{0}")]
    Series(#[from] SeriesReadError),
    #[error("потока {stream} в сцене нет")]
    StreamAbsent { stream: SceneStream },
    #[error("кадра {requested:?} потока {stream} нет: записано {written} кадров")]
    FrameOutOfRange {
        stream: SceneStream,
        requested: FrameIndex,
        written: u64,
    },
    #[error("кадр {frame:?} потока {stream}: {place}: файл кончился раньше кадра")]
    FrameTruncated {
        stream: SceneStream,
        frame: FrameIndex,
        place: ScenePlace,
    },
    #[error("кадр {frame:?} потока {stream}: {place}: контрольная сумма {actual}, в индексе {expected}")]
    FrameDamaged {
        stream: SceneStream,
        frame: FrameIndex,
        place: ScenePlace,
        expected: Checksum,
        actual: Checksum,
    },
    #[error("в буфер {buffer_bytes} Б не помещается кадр {frame_bytes} Б")]
    FrameBufferSize { frame_bytes: u64, buffer_bytes: usize },
    /// Файл есть, но сцену оборвал сбой: итогового манифеста с печатью нет, сверять сумму не с чем.
    #[error("{place}: сцена не закрыта, печати файла нет: байты не сверены")]
    NotSealed { place: ScenePlace },
    /// В каталоге оборванной сцены несколько файлов, подходящих под имя журнала: какой из них её, сказать нельзя.
    #[error("журнал оборванной сцены неоднозначен: подходят файлы {files:?}")]
    JournalAmbiguous { files: Vec<String> },
    #[error("в сцене нет файла «{name}»")]
    FileAbsent { name: String },
    #[error("датчика с номером {id:?} в сцене нет")]
    SensorAbsent { id: SensorStreamId },
    #[error("описания камеры «{camera}» в сцене нет")]
    CameraDescriptionAbsent { camera: String },
    #[error("{place}: полный ответ камеры длиной {length} Б не лежит в файле ({file_bytes} Б)")]
    RawResultOutsideFile {
        place: ScenePlace,
        length: u64,
        file_bytes: u64,
    },
    #[error("{place}: полный ответ камеры повреждён: сумма {actual}, в индексе {expected}")]
    RawResultDamaged {
        place: ScenePlace,
        expected: Checksum,
        actual: Checksum,
    },
}

impl SceneReadError {
    pub(crate) fn io(place: ScenePlace, source: io::Error) -> Self {
        Self::Io { place, source }
    }

    /// Файла нет на месте (а не отказал накопитель).
    pub(crate) fn is_file_not_found(&self) -> bool {
        matches!(self, Self::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
    }

    /// Нечитаемая печать или содержание — с местом.
    pub(crate) fn unseal(place: ScenePlace, error: &UnsealError) -> Self {
        Self::Damaged {
            place,
            message: error.to_string(),
        }
    }
}
