//! Разрешение места записи, проверка доступности USB OTG, расчёт квоты/оставшегося времени
//! и буферизованный `SeekableFdWriter` с классификацией ошибок обрыва носителя (`VD15`).

use std::io::{self, BufWriter, ErrorKind, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use thiserror::Error;
use video_contract::{
    AudioFormat, AudioRecordingConfig, LowSpaceWarningThreshold, RecordingSpaceEstimate, SpaceStatus,
    StorageDestination, effective_hard_stop_reserve_bytes,
};

const WRITER_BUFFER_CAPACITY_BYTES: usize = 256 * 1024;

/// Снимок префлайт-проверки целевого хранилища до старта кодера и камеры.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePreflightReport {
    /// Доступное свободное место, байт.
    pub free_bytes: u64,
    /// Общий объём носителя, байт (`0`, если ОС не сообщает).
    pub total_bytes: u64,
    /// Человекочитаемое имя папки или USB-тома.
    pub label: String,
    /// Является ли носитель съёмным внешним накопителем (USB OTG / SD).
    pub is_removable_usb: bool,
}

/// Разрешённая цель сохранения видеозаписи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedStorageTarget {
    /// Штатный каталог `DCIM/Camera` через MediaStore.
    MediaStoreDcimCamera,
    /// Папка SAF (`CustomSafFolder` или прямой `USB OTG`).
    SafDirectory {
        tree_uri: String,
        label: String,
        is_removable_usb: bool,
    },
}

/// Явная причина отклонения старта записи до запуска камеры и кодера (`VD15`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StartRejected {
    #[error("внешний накопитель USB OTG недоступен: {reason}")]
    ExternalStorageUnavailable { reason: String },
    #[error("выбранная папка сохранения недоступна: {reason}")]
    CustomFolderUnavailable { reason: String },
    #[error("недостаточно места на носителе: свободно {free_bytes} Б, резерв {reserve_bytes} Б")]
    InsufficientSpace { free_bytes: u64, reserve_bytes: u64 },
    #[error("не удалось проверить носитель перед стартом: {reason}")]
    StorageCheckFailed { reason: String },
}

/// Резолвер целевого места сохранения (`DCIM/Camera`, SAF-папка, USB OTG).
pub struct StorageTargetResolver;

impl StorageTargetResolver {
    /// Проверяет цель и отчёт префлайта; при недоступном USB OTG строго запрещает старт без отката.
    pub fn resolve(
        destination: &StorageDestination,
        probe: Option<&StoragePreflightReport>,
    ) -> Result<ResolvedStorageTarget, StartRejected> {
        match destination {
            StorageDestination::DefaultMediaStore => Ok(ResolvedStorageTarget::MediaStoreDcimCamera),
            StorageDestination::CustomSafFolder(uri) => {
                let Some(report) = probe else {
                    return Err(StartRejected::CustomFolderUnavailable {
                        reason: "нет ответа проверки доступности SAF-папки".to_owned(),
                    });
                };
                Ok(ResolvedStorageTarget::SafDirectory {
                    tree_uri: uri.as_str().to_owned(),
                    label: report.label.clone(),
                    is_removable_usb: report.is_removable_usb,
                })
            }
            StorageDestination::UsbOtgSaf(uri) => {
                let Some(report) = probe else {
                    return Err(StartRejected::ExternalStorageUnavailable {
                        reason: "USB OTG накопитель не подключён или не ответил".to_owned(),
                    });
                };
                Ok(ResolvedStorageTarget::SafDirectory {
                    tree_uri: uri.as_str().to_owned(),
                    label: report.label.clone(),
                    is_removable_usb: true,
                })
            }
        }
    }
}

/// Вычисляет аудиобитрейт в бит/с по активной конфигурации звука.
pub const fn audio_bitrate_bps_for(records_audio: bool, audio: &AudioRecordingConfig) -> u64 {
    if !records_audio {
        return 0;
    }
    match audio.format {
        AudioFormat::Aac { bitrate_kbps } => bitrate_kbps.as_bps() as u64,
        AudioFormat::WavLpcm { bits } => 48_000_u64 * audio.dsp.channels.channel_count() as u64 * bits.bits() as u64,
    }
}

/// Бюджет свободного места и оставшегося времени записи в реальном времени (`A1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSpaceBudget {
    initial_free_bytes: u64,
    last_observed_free_bytes: u64,
    last_observed_written_bytes: u64,
    total_bitrate_bps: u64,
    reserve_bytes: u64,
    warning_threshold: LowSpaceWarningThreshold,
}

impl RecordingSpaceBudget {
    /// Создаёт бюджет места по стартовому остатку, битрейту видео + аудио и порогу предупреждения.
    pub const fn new(
        initial_free_bytes: u64,
        video_bitrate_bps: u64,
        audio_bitrate_bps: u64,
        warning_threshold: LowSpaceWarningThreshold,
    ) -> Self {
        let total_bitrate_bps = video_bitrate_bps.saturating_add(audio_bitrate_bps);
        let reserve_bytes = effective_hard_stop_reserve_bytes(total_bitrate_bps);
        Self {
            initial_free_bytes,
            last_observed_free_bytes: initial_free_bytes,
            last_observed_written_bytes: 0,
            total_bitrate_bps,
            reserve_bytes,
            warning_threshold,
        }
    }

    /// Эффективный порог автостопа (`max(1 ГиБ, 10 с текущего битрейта)`).
    pub const fn reserve_bytes(&self) -> u64 {
        self.reserve_bytes
    }

    /// Суммарный целевой битрейт видео + аудио, бит/с.
    pub const fn total_bitrate_bps(&self) -> u64 {
        self.total_bitrate_bps
    }

    /// Текущая оценка без нового опроса ОС (по последнему снимку и приросту записанных байт).
    pub fn current_estimate(&self) -> RecordingSpaceEstimate {
        self.estimate_for_free(self.last_observed_free_bytes)
    }

    /// Обновляет бюджет по свежему замеру свободного места от ОС/SAF и числу записанных байт.
    pub fn update_from_free_bytes(&mut self, free_bytes: u64, bytes_written: u64) -> RecordingSpaceEstimate {
        self.last_observed_free_bytes = free_bytes;
        self.last_observed_written_bytes = bytes_written;
        self.estimate_for_free(free_bytes)
    }

    /// Обновляет оценку между секундными опросами ОС по приросту реально записанных байт.
    pub fn update_from_written_delta(&mut self, bytes_written: u64) -> RecordingSpaceEstimate {
        let delta = bytes_written.saturating_sub(self.last_observed_written_bytes);
        self.last_observed_written_bytes = bytes_written;
        self.last_observed_free_bytes = self.last_observed_free_bytes.saturating_sub(delta);
        self.estimate_for_free(self.last_observed_free_bytes)
    }

    /// Оценивает квоту для заданного `free_bytes` без изменения внутреннего состояния.
    pub fn estimate_for_free(&self, free_bytes: u64) -> RecordingSpaceEstimate {
        let status = if free_bytes <= self.reserve_bytes {
            SpaceStatus::BelowHardStop
        } else {
            self.warning_threshold.evaluate_free_space(free_bytes)
        };
        let remaining_seconds = remaining_seconds_for(free_bytes, self.reserve_bytes, self.total_bitrate_bps);
        RecordingSpaceEstimate {
            free_bytes,
            reserve_bytes: self.reserve_bytes,
            total_bitrate_bps: self.total_bitrate_bps,
            remaining_seconds,
            status,
        }
    }

    /// Стартовый свободный объём на момент открытия записи.
    pub const fn initial_free_bytes(&self) -> u64 {
        self.initial_free_bytes
    }
}

fn remaining_seconds_for(free_bytes: u64, reserve_bytes: u64, total_bitrate_bps: u64) -> u64 {
    let usable_bytes = free_bytes.saturating_sub(reserve_bytes);
    if usable_bytes == 0 || total_bitrate_bps == 0 {
        return 0;
    }
    let bits = u128::from(usable_bytes) * 8;
    let secs = bits / u128::from(total_bitrate_bps);
    u64::try_from(secs).unwrap_or(u64::MAX)
}

/// Класс ошибки ввода-вывода при записи на носитель (обрыв USB OTG vs переполнение).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageIoFailureKind {
    /// Физическое отключение или обрыв USB OTG (`EIO`, `ENODEV`, `ENXIO`, `ESTALE`, `EROFS`, `EBADF`).
    Disconnected,
    /// Переполнение диска (`ENOSPC`).
    NoSpace,
    /// Прочая ошибка ввода-вывода.
    Other,
}

impl StorageIoFailureKind {
    const fn to_code(self) -> u8 {
        match self {
            Self::Disconnected => 1,
            Self::NoSpace => 2,
            Self::Other => 3,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Disconnected),
            2 => Some(Self::NoSpace),
            3 => Some(Self::Other),
            _ => None,
        }
    }
}

/// Классифицирует `std::io::Error` при записи на внешний носитель/SAF fd.
pub fn classify_io_error(err: &io::Error) -> StorageIoFailureKind {
    if let Some(code) = err.raw_os_error() {
        match code {
            // Linux errno: EIO=5, ENXIO=6, EBADF=9, ENODEV=19, EROFS=30, ESTALE=116
            5 | 6 | 9 | 19 | 30 | 116 => return StorageIoFailureKind::Disconnected,
            // Linux errno: ENOSPC=28, EDQUOT=122
            28 | 122 => return StorageIoFailureKind::NoSpace,
            _ => {}
        }
    }
    match err.kind() {
        ErrorKind::BrokenPipe | ErrorKind::NotFound | ErrorKind::PermissionDenied => StorageIoFailureKind::Disconnected,
        ErrorKind::StorageFull => StorageIoFailureKind::NoSpace,
        _ => {
            let msg = err.to_string();
            if msg.contains("No such device") || msg.contains("I/O error") || msg.contains("ENODEV") {
                StorageIoFailureKind::Disconnected
            } else if msg.contains("No space") || msg.contains("ENOSPC") {
                StorageIoFailureKind::NoSpace
            } else {
                StorageIoFailureKind::Other
            }
        }
    }
}

/// Буферизованный `Write + Seek` поверх файлового дескриптора (`SAF ParcelFileDescriptor` или `File`).
///
/// Ведёт атомарный счётчик записанного размера файла (`bytes_written`) без двойного учёта
/// перезаписи заголовка `mdat` при `seek`, а также запоминает первую ошибку обрыва USB (`EIO`/`ENODEV`).
pub struct SeekableFdWriter<W: Write + Seek> {
    inner: BufWriter<W>,
    cursor: u64,
    high_water_bytes: Arc<AtomicU64>,
    last_failure_code: Arc<AtomicU8>,
}

impl<W: Write + Seek> SeekableFdWriter<W> {
    /// Создаёт буферизованный писатель (буфер 256 КиБ) с общим атомарным счётчиком байт.
    pub fn new(inner: W) -> Self {
        Self::with_capacity(WRITER_BUFFER_CAPACITY_BYTES, inner)
    }

    /// Создаёт писатель с заданной ёмкостью буфера.
    pub fn with_capacity(capacity_bytes: usize, inner: W) -> Self {
        Self {
            inner: BufWriter::with_capacity(capacity_bytes, inner),
            cursor: 0,
            high_water_bytes: Arc::new(AtomicU64::new(0)),
            last_failure_code: Arc::new(AtomicU8::new(0)),
        }
    }

    /// Атомарная ручка размера записанных данных для чтения с оркестратора без блокировок.
    pub fn bytes_written_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.high_water_bytes)
    }

    /// Атомарная ручка кода последнего I/O сбоя для быстрой диагностики отрыва USB.
    pub fn failure_code_handle(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.last_failure_code)
    }

    /// Возвращает последний зафиксированный класс I/O ошибки, если запись упала.
    pub fn last_io_failure(&self) -> Option<StorageIoFailureKind> {
        StorageIoFailureKind::from_code(self.last_failure_code.load(Ordering::Acquire))
    }

    /// Текущий максимум позиции записи в файле, байт.
    pub fn bytes_written(&self) -> u64 {
        self.high_water_bytes.load(Ordering::Acquire)
    }

    fn record_error(&self, err: &io::Error) {
        let kind = classify_io_error(err);
        let _ = self
            .last_failure_code
            .compare_exchange(0, kind.to_code(), Ordering::AcqRel, Ordering::Acquire);
    }
}

impl<W: Write + Seek> Write for SeekableFdWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.inner.write(buf) {
            Ok(n) => {
                self.cursor = self.cursor.saturating_add(n as u64);
                let prev = self.high_water_bytes.load(Ordering::Acquire);
                if self.cursor > prev {
                    self.high_water_bytes.store(self.cursor, Ordering::Release);
                }
                Ok(n)
            }
            Err(err) => {
                self.record_error(&err);
                Err(err)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Err(err) = self.inner.flush() {
            self.record_error(&err);
            return Err(err);
        }
        Ok(())
    }
}

impl<W: Write + Seek> Seek for SeekableFdWriter<W> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self.inner.seek(pos) {
            Ok(new_pos) => {
                self.cursor = new_pos;
                Ok(new_pos)
            }
            Err(err) => {
                self.record_error(&err);
                Err(err)
            }
        }
    }
}
