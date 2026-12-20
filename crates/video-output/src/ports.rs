//! Изолированные порты-трейты для кодера, контейнера (`VA7`), часов, хранилища и сервиса живучести.
//!
//! Здесь нет зависимостей от Android, NDK и Vulkan — на ПК координатор проверяется с fake-портами.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use shell_contract::clock::BoottimeNanos;
use shell_contract::surface::NativeSurface;
use thiserror::Error;
use video_contract::{
    AudioRecordingConfig, ContainerFormat, Mp4MuxerBackend, SegmentPolicy, StorageDestination, VideoCodec,
    VideoColorProfile, VideoFps, VideoResolution,
};

use crate::storage::StoragePreflightReport;

/// Запрос на открытие аппаратной видеосессии.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoSessionOpenRequest {
    /// Разрешение кадра.
    pub resolution: VideoResolution,
    /// Целевой FPS выходного файла.
    pub output_fps: VideoFps,
    /// Кодек.
    pub codec: VideoCodec,
    /// Цветовой профиль.
    pub color: VideoColorProfile,
    /// Целевой битрейт, бит/с.
    pub bitrate_bps: u32,
    /// Интервал ключевых кадров, с.
    pub i_frame_interval_s: u32,
    /// Ориентация контейнера, градусы (0/90/180/270).
    pub orientation_hint_degrees: u16,
    /// Писать ли звуковую дорожку.
    pub records_audio: bool,
    /// Конфигурация аудио.
    pub audio: AudioRecordingConfig,
    /// Место назначения.
    pub destination: StorageDestination,
    /// Формат контейнера (`Mp4` / `Mov` / будущий `FragmentedMp4`).
    pub container: ContainerFormat,
    /// Бэкенд муксера для `.mp4` (`SystemMediaMuxer` vs `RustIsomMuxer`, решение `VD22`).
    pub mp4_muxer: Mp4MuxerBackend,
}

/// Состояние паузы для открытого кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderPauseState {
    /// Идёт запись; `total_paused_offset_ns` вычитается из аудио-меток времени.
    Recording { total_paused_offset_ns: i64 },
    /// Запись на паузе (аудиосэмплы отбрасываются до `Recording`).
    Paused,
}

/// Состояние здоровья работающего кодера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncoderHealth {
    /// Работает штатно.
    Running,
    /// Кодер или муксер упал во время записи.
    Failed { detail: String },
    /// Внешний накопитель USB OTG оторвался во время записи.
    UsbDisconnected,
}

/// Итоговая статистика закрытого кодера/муксера.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EncoderFinishStats {
    /// URI в MediaStore (если файл опубликован в галерею).
    pub media_uri: Option<String>,
    /// Путь файла на диске (если писался по прямому пути).
    pub file_path: Option<String>,
    /// Итоговый размер контейнера на носителе, байт.
    pub file_size_bytes: u64,
    /// Закодировано видеокадров.
    pub encoded_video_frames: u64,
    /// Закодировано аудиофреймов.
    pub encoded_audio_frames: u64,
    /// Записан ли атом `moov` / корректно закрыт контейнер.
    pub container_finalized: bool,
    /// Сколько меток видеосэмплов пришлось сдвинуть ради строгого роста (`0` — кодер выдал чистую шкалу).
    pub video_pts_forced_steps: u64,
}

/// Ошибка порта видеокодера.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VideoEncoderPortError {
    /// Не удалось запустить кодер или открыть файл.
    #[error("не удалось открыть видеокодер: {reason}")]
    StartFailed { reason: String },
    /// Сбой при финализации контейнера (`moov`/закрытие).
    #[error("ошибка финализации видеоконтейнера: {reason}")]
    FinalizeFailed { reason: String },
    /// Внешний накопитель USB OTG отключён.
    #[error("внешний накопитель USB OTG недоступен")]
    UsbDisconnected,
}

/// Ошибка проверки свободного места и доступности хранилища.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoragePortError {
    /// USB OTG накопитель отключён.
    #[error("внешний USB OTG накопитель не подключён")]
    UsbDisconnected,
    /// Пользовательская SAF-папка недоступна или отозваны права доступа.
    #[error("папка сохранения недоступна: {reason}")]
    CustomFolderUnavailable { reason: String },
    /// Иная ошибка чтения квоты места.
    #[error("не удалось определить свободное место: {reason}")]
    Unavailable { reason: String },
}

/// Работающая сессия кодера.
pub trait ActiveVideoEncoder: Send {
    /// Входная поверхность для GPU (`Surface` → Vulkan swapchain). Отдаётся один раз.
    fn take_input_surface(&mut self) -> Option<NativeSurface>;

    /// Передаёт кодеру переход между записью и паузой.
    fn set_paused(&mut self, state: EncoderPauseState);

    /// Неблокирующая проверка состояния фоновых потоков кодера.
    fn poll_health(&self) -> EncoderHealth;

    /// Текущий объём данных, записанных на носитель (байт), для оценки оставшегося времени.
    fn bytes_written(&self) -> u64 {
        0
    }

    /// Штатная или аварийная финализация контейнера (`signalEndOfInputStream` + `moov`).
    fn finish(self: Box<Self>, timeout: Duration) -> Result<EncoderFinishStats, VideoEncoderPortError>;

    /// Аварийное уничтожение ресурсов без ожидания.
    fn abort(self: Box<Self>);
}

/// Фабрика кодеров и проверка места назначения.
pub trait VideoEncoderPort: Send + Sync {
    /// Возвращает свободное место в байтах на целевом носителе.
    fn available_space_bytes(&self, destination: &StorageDestination) -> Result<u64, StoragePortError>;

    /// Префлайт-проверка носителя до старта кодера и камеры (`VD15`).
    fn preflight_storage(&self, destination: &StorageDestination) -> Result<StoragePreflightReport, StoragePortError> {
        let free_bytes = self.available_space_bytes(destination)?;
        let (label, is_removable_usb) = match destination {
            StorageDestination::DefaultMediaStore => ("DCIM/Camera".to_owned(), false),
            StorageDestination::CustomSafFolder(_) => ("SAF Folder".to_owned(), false),
            StorageDestination::UsbOtgSaf(_) => ("USB OTG".to_owned(), true),
        };
        Ok(StoragePreflightReport {
            free_bytes,
            total_bytes: 0,
            label,
            is_removable_usb,
        })
    }

    /// Открывает кодер/муксер и возвращает активную сессию.
    fn open(&self, request: &VideoSessionOpenRequest) -> Result<Box<dyn ActiveVideoEncoder>, VideoEncoderPortError>;
}

/// Источник времени `CLOCK_BOOTTIME`.
pub trait ClockPort: Send + Sync {
    /// Текущее время в наносекундах.
    fn now_boottime(&self) -> BoottimeNanos;
}

/// Режим микрофона для `ForegroundService` на Android 14+.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioGuardMode {
    /// Камера + микрофон.
    WithMicrophone,
    /// Только камера (например, Slow-Mo без звука).
    CameraOnly,
}

/// Охранник живучести процесса во время записи и сохранения (`ForegroundService` и тихая хаптика).
///
/// «Не гасить экран» сюда не входит: этим признаком владеет поток рендера, пока идёт показ.
pub trait LifecycleGuardPort: Send + Sync {
    /// Включает `ForegroundService` и режим записи до завершения финализации.
    fn begin_recording_guard(&self, audio: AudioGuardMode);

    /// Снимает `ForegroundService` и режим записи строго ПОСЛЕ финализации файла.
    fn end_recording_guard(&self);
}

// ============================================================================
// Задел VA7: абстракция контейнера для будущего rust .mov и фрагментированного fMP4
// ============================================================================

/// Тип медиадорожки внутри контейнера (`VA7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerTrackKind {
    /// Видеопоток (`HEVC` / `H.264`).
    Video,
    /// Аудиопоток (`AAC` / `LPCM WAV`).
    Audio,
    /// Метаданные (например, гироскоп для пост-стабилизации).
    Metadata,
}

/// Непрозрачный идентификатор добавленной дорожки в [`VideoContainerSink`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContainerTrackId(pub u32);

/// Сжатый или PCM-пакет для записи в контейнер (`VA7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPacket {
    /// Идентификатор дорожки.
    pub track: ContainerTrackId,
    /// Метка времени представления (уже с вычетом пауз), мкс.
    pub pts_us: i64,
    /// Ключевой ли кадр (`sync sample`).
    pub is_keyframe: bool,
    /// Полезная нагрузка.
    pub payload: Vec<u8>,
}

/// Ошибка записи в контейнер [`VideoContainerSink`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ContainerSinkError {
    /// Указана неизвестная дорожка.
    #[error("неизвестный идентификатор дорожки {0:?}")]
    UnknownTrack(ContainerTrackId),
    /// Нарушена монотонность PTS на дорожке.
    #[error("немонотонный PTS на дорожке {track:?}: {pts_us} <= {last_pts_us}")]
    NonMonotonicPts {
        track: ContainerTrackId,
        pts_us: i64,
        last_pts_us: i64,
    },
    /// Контейнер уже закрыт.
    #[error("контейнер уже финализирован")]
    AlreadyFinalized,
    /// Ошибка ввода-вывода или сборки заголовка при записи контейнера.
    #[error("ошибка записи контейнера: {reason}")]
    IoFailed { reason: String },
}

/// Итог контрольного сброса контейнера (`VA7`: основа будущего `fMP4` и автосегментации FAT32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerCheckpoint {
    /// Число выполненных контрольных точек (`moof/mdat` фрагментов или сбросов буфера).
    pub fragments_flushed: u64,
    /// Текущий накопленный объём файла/сегмента, байт.
    pub bytes_written: u64,
    /// Достигнут ли порог сегментации `SegmentPolicy::SplitBySizeBytes`.
    pub segment_limit_reached: bool,
}

/// Трейт-абстракция медиаконтейнера (`VA7`: `.mp4`, `.mov`, будущий потоковый `fMP4` + сегментация).
pub trait VideoContainerSink: Send {
    /// Формат контейнера.
    fn container_format(&self) -> ContainerFormat;

    /// Политика сегментации файла.
    fn segment_policy(&self) -> SegmentPolicy;

    /// Регистрирует новую дорожку в контейнере.
    fn add_track(&mut self, kind: ContainerTrackKind) -> Result<ContainerTrackId, ContainerSinkError>;

    /// Пишет очередной пакет с проверкой монотонности PTS.
    fn write_sample(&mut self, packet: &EncodedPacket) -> Result<(), ContainerSinkError>;

    /// Сбрасывает текущий фрагмент метаданных (`moof/mdat` для будущего `FragmentedMp4`).
    fn flush_fragment(&mut self) -> Result<u64, ContainerSinkError>;

    /// Контрольный сброс с проверкой лимита сегментации (`VA7`).
    fn flush_checkpoint(&mut self) -> Result<ContainerCheckpoint, ContainerSinkError>;

    /// Закрывает контейнер (`moov`) и возвращает общий объём записанных байт.
    fn finalize(&mut self) -> Result<u64, ContainerSinkError>;

    /// Аварийно прерывает запись без публикации неполного файла.
    fn abort(&mut self);
}

/// Тестовый/эталонный приёмник контейнера в памяти для проверки контракта `VA7` на ПК.
#[derive(Debug, Clone)]
pub struct InMemoryContainerSink {
    format: ContainerFormat,
    segment_policy: SegmentPolicy,
    tracks: Vec<ContainerTrackKind>,
    last_pts_by_track: Vec<Option<i64>>,
    packets_written: u64,
    bytes_written: u64,
    fragments_flushed: u64,
    finalized: bool,
    aborted: bool,
}

impl InMemoryContainerSink {
    /// Создаёт приёмник с заданным форматом и политикой сегментации.
    pub fn new(format: ContainerFormat, segment_policy: SegmentPolicy) -> Self {
        Self {
            format,
            segment_policy,
            tracks: Vec::new(),
            last_pts_by_track: Vec::new(),
            packets_written: 0,
            bytes_written: 0,
            fragments_flushed: 0,
            finalized: false,
            aborted: false,
        }
    }

    /// Сколько фрагментов (`moof/mdat`) сброшено.
    pub const fn fragments_flushed(&self) -> u64 {
        self.fragments_flushed
    }

    /// Финализирован ли контейнер.
    pub const fn is_finalized(&self) -> bool {
        self.finalized
    }

    /// Число записанных пакетов.
    pub const fn packets_written(&self) -> u64 {
        self.packets_written
    }
}

impl VideoContainerSink for InMemoryContainerSink {
    fn container_format(&self) -> ContainerFormat {
        self.format
    }

    fn segment_policy(&self) -> SegmentPolicy {
        self.segment_policy
    }

    fn add_track(&mut self, kind: ContainerTrackKind) -> Result<ContainerTrackId, ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        let id = ContainerTrackId(self.tracks.len() as u32);
        self.tracks.push(kind);
        self.last_pts_by_track.push(None);
        Ok(id)
    }

    fn write_sample(&mut self, packet: &EncodedPacket) -> Result<(), ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        let Some(last_slot) = self.last_pts_by_track.get_mut(packet.track.0 as usize) else {
            return Err(ContainerSinkError::UnknownTrack(packet.track));
        };
        if let Some(last_pts_us) = *last_slot
            && packet.pts_us <= last_pts_us
        {
            return Err(ContainerSinkError::NonMonotonicPts {
                track: packet.track,
                pts_us: packet.pts_us,
                last_pts_us,
            });
        }
        *last_slot = Some(packet.pts_us);
        self.packets_written += 1;
        self.bytes_written = self.bytes_written.saturating_add(packet.payload.len() as u64);
        Ok(())
    }

    fn flush_fragment(&mut self) -> Result<u64, ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        self.fragments_flushed += 1;
        Ok(self.fragments_flushed)
    }

    fn flush_checkpoint(&mut self) -> Result<ContainerCheckpoint, ContainerSinkError> {
        let fragments_flushed = self.flush_fragment()?;
        let segment_limit_reached = match self.segment_policy {
            SegmentPolicy::SingleFile => false,
            SegmentPolicy::SplitBySizeBytes { max_bytes } => self.bytes_written >= max_bytes.as_bytes(),
        };
        Ok(ContainerCheckpoint {
            fragments_flushed,
            bytes_written: self.bytes_written,
            segment_limit_reached,
        })
    }

    fn finalize(&mut self) -> Result<u64, ContainerSinkError> {
        if self.finalized || self.aborted {
            return Err(ContainerSinkError::AlreadyFinalized);
        }
        self.finalized = true;
        Ok(self.bytes_written)
    }

    fn abort(&mut self) {
        self.aborted = true;
    }
}
