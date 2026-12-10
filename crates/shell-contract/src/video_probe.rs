//! Контракт измерительной пробы записи видео (сессия 06a, решение DN17).
//!
//! Это нейтральный словарь и трейты между сценарием пробы, платформенным кодером/аудио/муксером
//! (`android-shell`) и приёмником кадров на GPU (`render-loop`). Кнопки записи и продуктовых
//! настроек видео здесь нет (решение 168 foundation).

use std::time::Duration;

use serde::Serialize;

use crate::commands::CommandOutcome;
use crate::surface::NativeSurface;
use crate::thermal::ThermalStatus;

/// Профиль видеокодека для пробы (DN74).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VideoProbeCodecProfile {
    /// 10 бит HLG (`c2.qti.hevc.encoder.hdr`, BT.2020 HLG).
    Hevc10BitHlg { codec_name: String },
    /// 8 бит SDR (`c2.qti.hevc.encoder`, BT.709 SDR, как системная камера).
    Hevc8BitSdr { codec_name: String },
}

impl VideoProbeCodecProfile {
    /// Имя аппаратного кодека Android (`MediaCodec.createByCodecName`).
    pub fn codec_name(&self) -> &str {
        match self {
            Self::Hevc10BitHlg { codec_name } | Self::Hevc8BitSdr { codec_name } => codec_name,
        }
    }

    /// Используется ли 10-битный HLG-профиль.
    pub fn is_ten_bit_hlg(&self) -> bool {
        matches!(self, Self::Hevc10BitHlg { .. })
    }
}

/// Настройки звуковой дорожки пробы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VideoProbeAudioMode {
    /// Запись без звука (если проверяется только видеокодер).
    Disabled,
    /// Захват через `AudioRecord` (`TIMEBASE_BOOTTIME`) → AAC-LC в том же MP4.
    Aac {
        sample_rate_hz: u32,
        channel_count: u16,
        bitrate_bps: u32,
    },
}

/// Полная спецификация одной сессии записи пробы.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VideoProbeSpec {
    /// Путь выходного MP4-файла (в каталоге приложения `video-probe/`).
    pub output_path: String,
    /// Ширина кодируемого видео (напр. 3840 или 1920).
    pub width: u32,
    /// Высота кодируемого видео (напр. 2160 или 1080).
    pub height: u32,
    /// Целевая частота кадров.
    pub fps: u32,
    /// Целевой битрейт видео, бит/с.
    pub bitrate_bps: u32,
    /// Интервал ключевых кадров, с.
    pub i_frame_interval_s: u32,
    /// Подсказка ориентации контейнера MP4 (`MediaMuxer.setOrientationHint`), 0/90/180/270.
    pub orientation_hint_degrees: u16,
    /// Профиль кодека.
    pub profile: VideoProbeCodecProfile,
    /// Звуковая дорожка.
    pub audio: VideoProbeAudioMode,
}

/// Причина потери или пропуска кадра в пробе (инвариант V1: ни один пропуск не молчит).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeDropReason {
    /// Потеря кадра на уровне камеры до поступления в поток (`CameraLossBeforeFrame`).
    CameraLost,
    /// Буфер вытеснен или переполнен в потоке видоискателя.
    ViewfinderOverflow,
    /// Обратное давление кодера (`vkAcquireNextImageKHR` вернул `NOT_READY`/`TIMEOUT`).
    EncoderBusy,
    /// Ошибка показа или записи кадра в поверхность кодера.
    EncoderError,
    /// Кадр камеры не дошёл до выхода видеоцепочки (нет параметров, геометрия, импорт, сбой ISP).
    RenderNotLive,
    /// Метка кадра не больше уже записанной (`pts <= last_pts`): кадр не записан, монотонность файла важнее.
    NonMonotonic,
}

/// Зафиксированная потеря/пропуск одного кадра с привязкой ко времени сенсора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoProbeDropRecord {
    pub sensor_timestamp_ns: Option<i64>,
    pub sequence: Option<u64>,
    pub reason: VideoProbeDropReason,
}

/// Статистика записанных дорожек из `MediaCodec` + `MediaMuxer`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct VideoProbeTrackStats {
    /// Число закодированных видеокадров (не считая `BUFFER_FLAG_CODEC_CONFIG`).
    pub encoded_video_frames: u64,
    /// Суммарный размер видеопотока, байт.
    pub encoded_video_bytes: u64,
    /// Число ключевых видеокадров.
    pub video_key_frames: u64,
    /// PTS первого видеокадра в MP4, мкс (от `origin_boottime_ns`).
    pub video_first_pts_us: Option<i64>,
    /// PTS последнего видеокадра в MP4, мкс.
    pub video_last_pts_us: Option<i64>,
    /// Сырые метки времени всех видеокадров на выходе кодера, мкс (в шкале `desiredPresentTime`,
    /// переданной в `VK_GOOGLE_display_timing`), для точной сверки с `SENSOR_TIMESTAMP`.
    /// В сериализованный JSON не выводится, чтобы длинные прогоны не переполняли бюджет строки logcat.
    #[serde(skip_serializing)]
    pub video_raw_pts_us: Vec<i64>,
    /// Число закодированных аудиофреймов (AAC-пакетов).
    pub encoded_audio_frames: u64,
    /// Суммарный размер аудиопотока, байт.
    pub encoded_audio_bytes: u64,
    /// PTS первого аудиопакета в MP4, мкс.
    pub audio_first_pts_us: Option<i64>,
    /// PTS последнего аудиопакета в MP4, мкс.
    pub audio_last_pts_us: Option<i64>,
    /// Сколько раз `AudioRecord.getTimestamp(TIMEBASE_BOOTTIME)` дал свежую метку часов.
    pub audio_timestamps_available: u64,
    /// Сколько чтений `AudioRecord` прошло без свежей `TIMEBASE_BOOTTIME` метки (фоллбэк от предыдущей).
    pub audio_timestamps_unavailable: u64,
    /// Общий ноль часов `CLOCK_BOOTTIME` (нс), от которого отсчитаны PTS обеих дорожек в MP4.
    pub origin_boottime_ns: Option<i64>,
    /// Получен ли `BUFFER_FLAG_END_OF_STREAM` от видеокодера.
    pub reached_eos: bool,
    /// Итоговый размер MP4-файла на диске, байт.
    pub file_size_bytes: u64,
}

/// Различимые ошибки платформенной части пробы (не сливаются в одну строку).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "error_kind", rename_all = "snake_case")]
pub enum VideoProbeFailure {
    #[error("нет разрешения RECORD_AUDIO")]
    AudioPermissionDenied,
    #[error("кодер не запустился: {reason}")]
    EncoderStartFailed { reason: String },
    #[error("кодер отказал во время записи: {reason}")]
    EncoderFailedMidStream { reason: String },
    #[error("не хватило места на диске: {reason}")]
    StorageFull { reason: String },
    #[error("не удалось инициализировать звук: {reason}")]
    AudioInitFailed { reason: String },
    #[error("ошибка муксера MP4: {reason}")]
    MuxerFailed { reason: String },
    #[error("ошибка платформы: {reason}")]
    Platform { reason: String },
}

/// Текущее состояние работающей сессии пробы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoProbeRuntimeState {
    Running,
    Failed(VideoProbeFailure),
}

/// Итог всей записи пробы (критерий архитектуры 06a: каждый исход различим).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VideoProbeOutcome {
    /// Записано без потерь и ошибок.
    Recorded { stats: VideoProbeTrackStats },
    /// Записано, но были пропуски кадров (причины названы отдельно).
    RecordedWithDrops { stats: VideoProbeTrackStats, drops: u64 },
    /// Кодер отказал при старте (до начала записи).
    EncoderStartFailed { reason: String },
    /// Кодер отказал посреди записи.
    EncoderFailedMidStream {
        reason: String,
        partial: VideoProbeTrackStats,
    },
    /// Кончилось место на накопителе.
    StorageFull {
        reason: String,
        partial: VideoProbeTrackStats,
    },
    /// Запись прервана перегревом (дефект по решению 145).
    ThermalAborted {
        status: ThermalStatus,
        partial: VideoProbeTrackStats,
    },
}

/// Открытая сессия записи пробы (на телефоне — Kotlin `VideoProbeRecorder.Session`).
pub trait VideoProbeSession: Send {
    /// Входная поверхность кодера; отдаётся один раз (повторный вызов возвращает `None`).
    fn take_input_surface(&mut self) -> Option<NativeSurface>;

    /// Опрос состояния фоновых потоков кодера/аудио/муксера (не блокирует).
    fn poll_state(&self) -> VideoProbeRuntimeState;

    /// Завершает запись (`signalEndOfInputStream`, закрывает аудио и `MediaMuxer`) с таймаутом.
    fn finish(self: Box<Self>, timeout: Duration) -> Result<VideoProbeTrackStats, VideoProbeFailure>;

    /// Аварийно прекращает запись и удаляет ресурсы без ожидания.
    fn abort(self: Box<Self>);
}

/// Фабрика платформенной записи пробы (реализация для телефона — `android-shell`, для тестов — fake).
pub trait VideoProbeRecorderService: Send + Sync {
    /// Проверяет, выдано ли runtime-разрешение `RECORD_AUDIO`.
    fn has_audio_permission(&self) -> bool;

    /// Асинхронно запрашивает разрешение `RECORD_AUDIO` у пользователя (итог — `ShellEvent::AudioPermission`).
    fn request_audio_permission(&self) -> CommandOutcome;

    /// Создаёт кодер, звук (если включён), муксер и возвращает открытую сессию с входной поверхностью.
    fn open(&self, spec: &VideoProbeSpec) -> Result<Box<dyn VideoProbeSession>, VideoProbeFailure>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_stats_omits_raw_pts_array_from_serialized_json() {
        let stats = VideoProbeTrackStats {
            encoded_video_frames: 300,
            video_raw_pts_us: vec![1_000, 17_667, 34_334],
            ..VideoProbeTrackStats::default()
        };
        let value = serde_json::to_value(&stats).expect("serialize VideoProbeTrackStats");
        assert_eq!(value["encoded_video_frames"], 300);
        assert!(value.get("video_raw_pts_us").is_none());
    }
}
