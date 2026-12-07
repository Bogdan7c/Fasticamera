//! Контракт продуктового видеорекордера на шве Android ↔ Rust (сессия 02).
//!
//! Определяет нейтральные типы и трейты [`VideoRecorderService`] / [`VideoRecorderSession`]
//! для записи `HEVC` (`8/10-bit`) и `H.264` (`8-bit SDR`) в `.mp4` через `MediaCodec` +
//! `MediaMuxer`, управления `Pause/Resume`, проверки места, `ForegroundService` и звуков
//! старта/стопа. Реализация для телефона — `android-shell`, для тестов на ПК — fake.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::commands::CommandOutcome;
use crate::surface::NativeSurface;

/// Видеокодек на уровне платформенного моста.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodecKind {
    H264,
    Hevc,
}

/// Цветовой режим видеокодера на уровне шва (сессия 03: `Sdr8Bt709`, `Hdr10Hlg`, `Hdr10Pq`, `LogAcescct`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoRecorderColor {
    /// 8-бит SDR Rec.709.
    #[default]
    Sdr8Bt709,
    /// 10-бит HDR HLG Rec.2020.
    Hdr10Hlg,
    /// 10-бит HDR10 PQ Rec.2020 (SMPTE ST 2084 + CTA-861.3).
    Hdr10Pq {
        /// Номинальный пик яркости в нитах (по умолчанию `1000`).
        nominal_peak_nits: u16,
    },
    /// 10-бит LOG Academy ACEScct (AP1, `Main 10` без ложных HDR-тегов).
    LogAcescct,
}

/// Куда писать итоговый видеофайл.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VideoOutputTarget {
    /// Черновик в системной галерее (`MediaStore.Video.Media`, `IS_PENDING = 1` до `finish`).
    MediaStore {
        display_name: String,
        relative_path: String,
    },
    /// Прямой путь на файловой системе (для тестовых и отладочных прогонов).
    FilePath { path: String },
}

/// Настройки временной аудиодорожки в сессии 02 (полный двойной движок придёт в 04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VideoAudioTrackSpec {
    /// Без звука (например, Slow-Mo 4×/5×).
    Disabled,
    /// AAC-LC поверх `AudioRecord` (`TIMEBASE_BOOTTIME`).
    Aac {
        sample_rate_hz: u32,
        channel_count: u16,
        bitrate_bps: u32,
        /// Сколько миллисекунд старта глушить PCM нулями, чтобы звук начала записи не попал в дорожку.
        initial_mute_ms: u32,
    },
}

/// Полная спецификация открытия сессии видеокодера.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoRecorderSpec {
    pub target: VideoOutputTarget,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub i_frame_interval_s: u32,
    pub orientation_hint_degrees: u16,
    pub codec: VideoCodecKind,
    pub color: VideoRecorderColor,
    pub audio: VideoAudioTrackSpec,
}

/// Обновление паузы для активного рекордера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPauseUpdate {
    /// Поставить аудиопоток на паузу (буфер продолжает вычитываться и отбрасываться).
    Paused,
    /// Возобновить запись с вычетом суммарной длительности пауз из меток времени, мкс.
    Resumed { total_paused_offset_us: i64 },
}

/// Нужен ли микрофон при запуске `ForegroundService` (Android 14+ требует точного флага).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundMicUsage {
    CameraOnly,
    CameraAndMicrophone,
}

/// Состояние работающей сессии видеозаписи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoRecorderRuntimeState {
    Running,
    Paused,
    Failed(VideoRecorderFailure),
}

/// Отказ платформенного видеорекордера (не сливаются в одну строку).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "error_kind", rename_all = "snake_case")]
pub enum VideoRecorderFailure {
    #[error("нет разрешения RECORD_AUDIO")]
    AudioPermissionDenied,
    #[error("кодер не запустился: {reason}")]
    EncoderStartFailed { reason: String },
    #[error("кодер отказал во время записи: {reason}")]
    EncoderFailedMidStream { reason: String },
    #[error("не хватило места на носителе: {reason}")]
    StorageFull { reason: String },
    #[error("не удалось инициализировать звук: {reason}")]
    AudioInitFailed { reason: String },
    #[error("ошибка муксера MP4: {reason}")]
    MuxerFailed { reason: String },
    #[error("ошибка платформы: {reason}")]
    Platform { reason: String },
}

/// Итоговая статистика завершённой записи.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct VideoRecorderStats {
    pub media_uri: Option<String>,
    pub file_path: Option<String>,
    pub encoded_video_frames: u64,
    pub encoded_video_bytes: u64,
    pub video_key_frames: u64,
    pub video_first_pts_us: Option<i64>,
    pub video_last_pts_us: Option<i64>,
    #[serde(skip_serializing)]
    pub video_raw_pts_us: Vec<i64>,
    pub encoded_audio_frames: u64,
    pub encoded_audio_bytes: u64,
    pub audio_first_pts_us: Option<i64>,
    pub audio_last_pts_us: Option<i64>,
    pub audio_timestamps_available: u64,
    pub audio_timestamps_unavailable: u64,
    pub origin_boottime_ns: Option<i64>,
    pub reached_eos: bool,
    pub file_size_bytes: u64,
}

/// Открытая сессия записи на стороне платформы.
pub trait VideoRecorderSession: Send {
    /// Входная `Surface` кодера (отдаётся один раз).
    fn take_input_surface(&mut self) -> Option<NativeSurface>;

    /// Переводит сессию на паузу или обратно.
    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure>;

    /// Неблокирующий опрос фоновых потоков.
    fn poll_state(&self) -> VideoRecorderRuntimeState;

    /// Финализирует видео, закрывает `MediaMuxer` и публикует черновик в MediaStore.
    fn finish(self: Box<Self>, timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure>;

    /// Аварийно прерывает запись и удаляет черновик.
    fn abort(self: Box<Self>);
}

/// Сервис платформенной видеозаписи и `ForegroundService`.
pub trait VideoRecorderService: Send + Sync {
    /// Выдано ли разрешение `RECORD_AUDIO`.
    fn has_audio_permission(&self) -> bool;

    /// Асинхронный запрос разрешения `RECORD_AUDIO`.
    fn request_audio_permission(&self) -> CommandOutcome;

    /// Свободное место на носителе для целевого файла, байт.
    fn available_space_bytes(&self, target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure>;

    /// Открывает аппаратный видеокодер, звук и `MediaMuxer`.
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure>;

    /// Запускает `ForegroundService` на время записи и сохранения.
    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome;

    /// Останавливает `ForegroundService` после сохранения файла.
    fn stop_foreground_service(&self) -> CommandOutcome;
}
