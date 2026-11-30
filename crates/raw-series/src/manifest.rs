//! Манифест серии `series.json`: что просили, что за устройство и поток, чем закончилось.
//!
//! Манифест пишется в начале с исходом `InProgress` и переписывается в конце атомарно
//! (временный файл + `rename`): после сбоя на диске всегда лежит либо старый, либо новый
//! целый манифест, а не половина. Серия, в которой так и остался `InProgress`, читается как
//! «оборвана без итога» (приложение убито, питание, нет места даже на манифест).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use shell_contract::clock::BoottimeNanos;

use crate::durable::sync_directory;
use crate::frames_io::{FramesIoFacts, round_up_to_block};
use crate::gyro::GyroSummary;
use crate::layout::{BufferLayout, FrameRegion, RegionRequest};
use crate::place::{FilePlace, MANIFEST_FILE_NAME, MANIFEST_TEMP_FILE_NAME, SeriesFile};
use crate::stream_record::StreamPassportRecord;

/// Маркер формата: по нему читатель отличает серию от чужого `series.json`.
pub const FORMAT_MARKER: &str = "fasticamera-raw-series";
/// Версия формата. Увеличивается при несовместимом изменении любого файла серии.
pub const FORMAT_VERSION: u32 = 1;

/// Идентификатор серии (имя каталога).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SeriesId(pub String);

/// Что запустило серию.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SeriesOrigin {
    /// Нажали затвор.
    Shutter,
    /// Сценарий (adb или автотест) с именем.
    Scenario { name: String },
}

/// Длина серии, как её просили.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SeriesLength {
    Duration { millis: u64 },
    Frames { count: u32 },
}

/// Что просили записать.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedSeries {
    pub length: SeriesLength,
    pub regions: Vec<RegionRequest>,
}

/// Кто и на чём записал: строки даёт вызывающий (сборка, устройство).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingEnvironment {
    /// Например, `dev.fasticamera.rec 0.1.0 (rec)`.
    pub app_build: String,
    /// Например, `OnePlus CPH2449, Android 16`.
    pub device: String,
}

/// Метка начала серии: монотонное время и стенные часы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesStamp {
    /// Шкала датчиков и камеры (`CLOCK_BOOTTIME`).
    pub boottime: BoottimeNanos,
    /// Время по стенным часам, мс от эпохи Unix: для человека, не для расчётов.
    pub wall_clock_millis: i64,
}

/// Тепловое состояние телефона (факты, которые даёт вызывающий).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThermalFacts {
    /// Название статуса платформы, например `none`, `light`, `moderate`.
    pub status: String,
    /// Прогноз запаса по нагреву, если платформа его дала.
    pub headroom: Option<f32>,
}

/// Факты об окружении записи в один момент (начало или конец серии).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentFacts {
    pub thermal: Option<ThermalFacts>,
    /// Свободное место на накопителе, байт.
    pub free_space_bytes: Option<u64>,
}

/// Причина пропуска кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Очередь записи переполнена (накопитель не успевает).
    QueueOverflow,
    /// Не удалось прочитать буфер кадра процессором.
    BufferReadFailed,
    /// Запись кадра на накопитель не удалась.
    WriteFailed,
    /// Не хватило места на накопителе.
    OutOfSpace,
}

/// Почему серия прервана камерой.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum InterruptionCause {
    /// Пользователь сменил камеру.
    CameraSwitched,
    /// Поток перезапущен (смена режима, возврат из фона).
    StreamRestarted,
    /// Камеру забрало другое приложение или она отключилась.
    CameraDisconnected,
    /// Иная причина со словами вызывающего.
    Other { message: String },
}

/// Чем закончилась серия.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SeriesOutcome {
    /// Пишется или оборвана: итог не записан.
    InProgress,
    /// Дошли до нужной длины, ни одного пропуска.
    Completed,
    /// Дошли до нужной длины, но часть кадров пропущена (потеря названа в журнале).
    CompletedWithSkips,
    /// Накопитель заполнился.
    OutOfSpace,
    /// Камера прервала серию (смена камеры, перезапуск потока).
    CameraInterrupted { cause: InterruptionCause },
    /// Запись не удалась по другой причине.
    WriteFailed { message: String },
    /// Серию отменил пользователь или сценарий.
    Cancelled,
}

/// Счётчики серии.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesCounters {
    /// Записано кадров.
    pub written: u64,
    /// Пропущено по причинам (причины без пропусков не перечисляются).
    pub skipped: BTreeMap<SkipReason, u64>,
    /// Сколько раз поток прерывали.
    pub interruptions: u64,
    /// Сколько раз за серию reader камеры упёрся в предел пула (`maxImages`): проход слива reader-а
    /// остановился, а кадр подождал в очереди reader-а и пришёл позже со своим номером потока. Это НЕ
    /// потеря кадра, а признак, что пул рассчитан впритык (в норме 0).
    ///
    /// Совместимость (формат остаётся версии 1): ранние серии писали это же число под ключом
    /// `camera_dropped_frames` (тогда его ошибочно называли «потерями камеры») — читается сюда через
    /// `alias`; в самых первых сериях ключа нет совсем — читается как 0, как и раньше. Манифест с ОБОИМИ
    /// ключами (`camera_dropped_frames` и `reader_pool_exhaustions`) не читается вовсе: serde отвечает
    /// «duplicate field» — это отказ чтения, а не выбор одного из чисел (писатели оба ключа не пишут,
    /// такой файл — порча; закреплено тестом `compat_v1`).
    #[serde(default, alias = "camera_dropped_frames")]
    pub reader_pool_exhaustions: u64,
    /// Сколько кадров камера потеряла за серию до потока: дыры в метках `SENSOR_TIMESTAMP` против темпа
    /// потока. Таких кадров нет нигде (ни номера потока, ни строки в журнале), поэтому поле — единственное
    /// место, где их видно. Считаются только дыры МЕЖДУ кадрами серии (рекордер складывает «потеряно перед
    /// кадром» по кадрам серии, кроме первого) — то же, что офлайн `TimestampGaps` видит по меткам серии.
    /// В сериях, записанных до появления счётчика, ключа нет — это «не считалось», а не ноль.
    ///
    /// Ограничение: поле ловит разовые дыры, а не устойчивое падение темпа. Если камера стабильно отдаёт
    /// каждый второй кадр (60 → фактически 30 к/с), опора темпа потока за 4 кадра переходит на новый шаг,
    /// и дальше потери не считаются; падение темпа видно по самим меткам серии (шаг против заказанной
    /// частоты), а не по этому полю. Ещё одно: первые кадры эпохи камеры и кадры сразу после возобновления
    /// повторяющегося запроса только набирают опору и не судятся (входят в сумму нулём). Серия, начатая в
    /// эти несколько кадров, может показать здесь 0 там, где офлайн `TimestampGaps` дыру увидит.
    #[serde(default)]
    pub camera_lost_frames: CameraLostFrames,
}

/// Потери камеры за серию: «не считалось» отдельно от «посчитано, N кадров» (ноль — тоже результат).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraLostFrames {
    /// Счётчика не было, когда серию писали (старая серия), или серия не закрыта итогом.
    /// В JSON — строка `"not_counted"`.
    #[default]
    NotCounted,
    /// Посчитано за всю серию. В JSON — `{"counted": N}`.
    Counted(u64),
}

impl CameraLostFrames {
    /// Число потерь, если их считали; `None` — не считали (не путать с нулём).
    pub fn counted(self) -> Option<u64> {
        match self {
            Self::NotCounted => None,
            Self::Counted(frames) => Some(frames),
        }
    }
}

impl SeriesCounters {
    /// Сколько кадров пропущено всего.
    pub fn skipped_total(&self) -> u64 {
        self.skipped.values().sum()
    }
}

/// Кратность записи по умолчанию — без выравнивания.
fn default_record_alignment() -> u64 {
    1
}

/// Манифест серии (`series.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesManifest {
    /// Всегда [`FORMAT_MARKER`].
    pub format: String,
    /// Версия формата, сейчас [`FORMAT_VERSION`].
    pub version: u32,
    pub series_id: SeriesId,
    pub origin: SeriesOrigin,
    pub requested: RequestedSeries,
    pub environment: RecordingEnvironment,
    /// Паспорт потока: общий для всех кадров серии.
    pub stream: StreamPassportRecord,
    /// Раскладка буфера камеры.
    pub buffer: BufferLayout,
    /// Решённые области; кадр в `frames.bin` — их конкатенация в этом порядке.
    pub regions: Vec<FrameRegion>,
    /// Байт одного кадра в `frames.bin` (сумма областей) — полезные байты, по ним считается CRC.
    pub frame_bytes: u64,
    /// Кратность записи кадра в `frames.bin` (`O_DIRECT`: размер блока, обычный файл: 1).
    /// Поле добавлено позже первых серий v1: в старых файлах его нет, читается как 1 (без выравнивания).
    #[serde(default = "default_record_alignment")]
    pub record_alignment: u64,
    /// Шаг записи кадра в `frames.bin`: `frame_bytes`, округлённые вверх до `record_alignment`;
    /// хвост шага добит нулями. Смещение кадра `i` = `i × frame_record_bytes`. В старых файлах поля нет
    /// (в памяти после чтения — `frame_bytes`, см. [`SeriesManifest::read_from`]).
    #[serde(default)]
    pub frame_record_bytes: u64,
    /// Режим записи `frames.bin` и сколько кадров ушло без копии. В старых файлах поля нет.
    #[serde(default)]
    pub frames_io: FramesIoFacts,
    pub started: SeriesStamp,
    pub start_facts: EnvironmentFacts,
    /// Факты в конце серии; `None`, пока серия не закрыта.
    pub end_facts: Option<EnvironmentFacts>,
    pub outcome: SeriesOutcome,
    pub counters: SeriesCounters,
    pub gyro: GyroSummary,
}

/// Манифест не удалось записать или прочитать.
#[derive(Debug, thiserror::Error)]
pub enum ManifestIoError {
    #[error("{place}: {source}")]
    Io {
        place: FilePlace,
        #[source]
        source: std::io::Error,
    },
    #[error("{place}: {source}")]
    Json {
        place: FilePlace,
        #[source]
        source: serde_json::Error,
    },
}

impl SeriesManifest {
    /// Атомарно записывает манифест в `directory/series.json`: временный файл, `fsync`, `rename`.
    pub fn write_atomically(&self, directory: &Path) -> Result<(), ManifestIoError> {
        let place = FilePlace::whole(SeriesFile::Manifest);
        let io_error = |source| ManifestIoError::Io { place, source };
        let text = serde_json::to_string_pretty(self).map_err(|source| ManifestIoError::Json { place, source })?;
        let temp_path = directory.join(MANIFEST_TEMP_FILE_NAME);
        let final_path = directory.join(MANIFEST_FILE_NAME);
        let mut temp_file = File::create(&temp_path).map_err(io_error)?;
        temp_file.write_all(text.as_bytes()).map_err(io_error)?;
        temp_file.write_all(b"\n").map_err(io_error)?;
        // Данные на диск до переименования: иначе после сбоя питания rename мог бы пережить
        // содержимое и оставить пустой файл вместо манифеста.
        temp_file.sync_all().map_err(io_error)?;
        fs::rename(&temp_path, &final_path).map_err(io_error)?;
        // Само переименование живёт в каталоге: без `fsync` каталога оно может не пережить сбой питания.
        sync_directory(directory).map_err(io_error)
    }

    /// Читает и разбирает манифест; формат и версия проверяются здесь же.
    pub fn read_from(directory: &Path) -> Result<Self, ManifestReadError> {
        let place = FilePlace::whole(SeriesFile::Manifest);
        let text = fs::read_to_string(directory.join(MANIFEST_FILE_NAME))
            .map_err(|source| ManifestReadError::Io(ManifestIoError::Io { place, source }))?;
        let mut manifest: Self = serde_json::from_str(&text)
            .map_err(|source| ManifestReadError::Io(ManifestIoError::Json { place, source }))?;
        if manifest.format != FORMAT_MARKER || manifest.version != FORMAT_VERSION {
            return Err(ManifestReadError::UnsupportedFormat {
                found_format: manifest.format,
                found_version: manifest.version,
            });
        }
        manifest.normalize_record_layout()?;
        Ok(manifest)
    }

    /// Достраивает и проверяет шаг записи кадра. Старый манифест (поля `frame_record_bytes` нет,
    /// в файле 0) значит «без выравнивания»: шаг равен длине кадра. Новый обязан быть согласован:
    /// `frame_record_bytes == frame_bytes`, округлённое вверх до `record_alignment`.
    fn normalize_record_layout(&mut self) -> Result<(), ManifestReadError> {
        if self.frame_record_bytes == 0 {
            self.frame_record_bytes = self.frame_bytes;
        }
        let expected = round_up_to_block(self.frame_bytes, self.record_alignment);
        if self.record_alignment == 0 || self.frame_record_bytes != expected {
            return Err(ManifestReadError::InconsistentRecordLayout {
                frame_bytes: self.frame_bytes,
                record_alignment: self.record_alignment,
                frame_record_bytes: self.frame_record_bytes,
            });
        }
        Ok(())
    }
}

/// Манифест не прочитан.
#[derive(Debug, thiserror::Error)]
pub enum ManifestReadError {
    #[error(transparent)]
    Io(#[from] ManifestIoError),
    #[error(
        "формат серии «{found_format}» версии {found_version} не поддерживается (ждём «{FORMAT_MARKER}» версии {FORMAT_VERSION})"
    )]
    UnsupportedFormat { found_format: String, found_version: u32 },
    #[error(
        "шаг записи кадра {frame_record_bytes} Б не согласован: кадр {frame_bytes} Б, кратность {record_alignment}"
    )]
    InconsistentRecordLayout {
        frame_bytes: u64,
        record_alignment: u64,
        frame_record_bytes: u64,
    },
}
