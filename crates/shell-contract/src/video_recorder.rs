//! Контракт продуктового видеорекордера на шве Android ↔ Rust (сессия 02).
//!
//! Определяет нейтральные типы и трейты [`VideoRecorderService`] / [`VideoRecorderSession`]
//! для записи `HEVC` (`8/10-bit`) и `H.264` (`8-bit SDR`) в `.mp4` через `MediaCodec` +
//! `MediaMuxer`, управления `Pause/Resume`, проверки места, `ForegroundService` и звуков
//! старта/стопа. Реализация для телефона — `android-shell`, для тестов на ПК — fake.

use std::sync::Arc;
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
        /// MIME записи (`video/quicktime` для `.mov`, `video/mp4` для `.mp4`): задаётся типом контейнера,
        /// а не выводится из расширения на стороне Kotlin.
        mime_type: String,
    },
    /// Прямой путь на файловой системе (для тестовых и отладочных прогонов).
    FilePath { path: String },
    /// Прямая запись в папку Android SAF или на внешний USB OTG через `ParcelFileDescriptor` (`VD15`).
    SafTree {
        tree_uri: String,
        display_name: String,
        mime_type: String,
        is_removable_usb: bool,
    },
}

/// Настройки аудиоканала на границе [`VideoRecorderService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VideoAudioTrackSpec {
    /// Без звука (например, Slow-Mo 4×/5×).
    Disabled,
    /// AAC-LC поверх встроенного `AudioRecord` (устаревший режим сессии 02 для регрессионных сценариев).
    Aac {
        sample_rate_hz: u32,
        channel_count: u16,
        bitrate_bps: u32,
        /// Сколько миллисекунд старта глушить PCM нулями, чтобы звук начала записи не попал в дорожку.
        initial_mute_ms: u32,
    },
    /// AAC-LC в `.mp4` с подачей готовых обработанных `PCM 16-bit LE` чанков из Rust `audio-engine`.
    AacExternalPcm {
        sample_rate_hz: u32,
        channel_count: u16,
        bitrate_bps: u32,
    },
    /// Чистый видеокодек для `.mov`: пакеты видео уходят в Rust [`QuickTimeMovMuxer`] вместе с LPCM 16/24-bit.
    ExternalMovLpcm {
        sample_rate_hz: u32,
        channel_count: u16,
        bits_per_sample: u8,
    },
    /// Видеокодек + AAC-LC кодек для `.mp4` в нашем чистом Rust-муксере (`VD22`).
    ExternalRustMp4Aac {
        sample_rate_hz: u32,
        channel_count: u16,
        bitrate_bps: u32,
    },
}

/// Выходной сжатый видеопакет от `MediaCodec` (используется в `.mov`-сессии).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEncodedPacket {
    /// Конфигурация кодека (`csd-0` / `csd-1` Annex-B) для заголовка `.mov`.
    pub is_config: bool,
    /// Ключевой кадр (`IDR` / `BUFFER_FLAG_KEY_FRAME`).
    pub is_keyframe: bool,
    /// Метка времени представления в `CLOCK_BOOTTIME` (мкс).
    pub pts_us: i64,
    /// Сырые байты кадра или конфигурации.
    pub payload: Vec<u8>,
}

/// Результат неблокирующего опроса пакета видео от кодера `.mov`/`.mp4` (Rust-муксер).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoPacketPoll {
    Packet(VideoEncodedPacket),
    Empty,
    EndOfStream,
}

/// Выходной сжатый AAC-пакет (или `AudioSpecificConfig` `csd-0`) от `MediaCodec` для Rust-муксера `.mp4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEncodedPacket {
    /// Конфигурация кодека (`csd-0` `AudioSpecificConfig`).
    pub is_config: bool,
    /// Метка времени представления в `CLOCK_BOOTTIME` (мкс).
    pub pts_us: i64,
    /// Число PCM-семплов на канал в этом пакете (обычно 1024 для AAC-LC).
    pub sample_count: u32,
    /// Сырые байты Access Unit (без ADTS-заголовка) или `csd-0`.
    pub payload: Vec<u8>,
}

/// Результат неблокирующего опроса сжатого аудиопакета для Rust-муксера `.mp4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioPacketPoll {
    Packet(AudioEncodedPacket),
    Empty,
    EndOfStream,
}

/// Потокобезопасный канал подачи обработанного `PCM 16-bit LE` от `audio-engine` в `AAC` (`.mp4`).
pub trait AudioPcmQueue: Send + Sync {
    /// Передаёт очередной чанк `PCM 16-bit LE` с меткой времени в `CLOCK_BOOTTIME` (мкс).
    fn queue_pcm(&self, pcm_i16_le: &[u8], pts_us: i64) -> Result<(), VideoRecorderFailure>;

    /// Сигнализирует `AAC`-кодеру об окончании входного аудиопотока.
    fn signal_eos(&self);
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
    /// Что писать в журнал «чёрный ящик» о пакетах файла. Решение принимает приложение при старте записи (набор
    /// слоёв фиксируется на всю запись), платформа его только исполняет: `Off` — ни одного вызова журнала на пакет.
    /// Нужен путям, где пакеты ведёт Kotlin (системный MP4, слив кодера `.mov`/`.mp4`); Rust-муксеры получают
    /// тот же признак другим путём.
    #[serde(default)]
    pub packet_journal: PacketJournaling,
    /// Каким муксером пишется файл — для подписи записей журнала на стороне Kotlin (`backend`). Kotlin сам не может
    /// отличить `.mov` от `.mp4` нашего муксера: у записи без звука оба идут по одному пути открытия.
    #[serde(default)]
    pub packet_journal_backend: PacketJournalBackend,
}

/// Что отдавать в журнал о пакетах файла. Отдельное перечисление, а не голый `bool`, чтобы место вызова читалось
/// без комментария. Числа на шве JNI — [`PacketJournaling::wire_code`] (зеркало Kotlin `PacketJournalLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacketJournaling {
    /// Журнал пакетов выключен (умолчание): платформа не делает ни одного вызова ради журнала.
    #[default]
    Off,
    /// Каждый пакет, записанный в файл или отброшенный, уходит записью `muxer_packet` в журнал.
    Packets,
    /// То же, что [`Self::Packets`], плюс времена пути пакета (`encoder_output`, `muxer_write`): включён слой
    /// «Speed & Encoder». Платформа обязана мерить и отдавать их; на уровнях ниже — ни одного лишнего вызова.
    PacketsAndTiming,
}

impl PacketJournaling {
    /// Код на шве JNI. Менять только вместе с Kotlin `PacketJournalLevel` (сверяет `test_jni_signatures.py`).
    pub const WIRE_OFF: i32 = 0;
    /// См. [`Self::WIRE_OFF`].
    pub const WIRE_PACKETS: i32 = 1;
    /// См. [`Self::WIRE_OFF`].
    pub const WIRE_PACKETS_AND_TIMING: i32 = 2;

    /// Число для JNI.
    #[must_use]
    pub const fn wire_code(self) -> i32 {
        match self {
            Self::Off => Self::WIRE_OFF,
            Self::Packets => Self::WIRE_PACKETS,
            Self::PacketsAndTiming => Self::WIRE_PACKETS_AND_TIMING,
        }
    }

    /// Нужно ли вообще вести журнал пакетов (`muxer_packet`).
    #[must_use]
    pub const fn writes_packets(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Нужно ли мерить и отдавать времена пути пакета (`encoder_output`, `muxer_write`).
    #[must_use]
    pub const fn writes_timing(self) -> bool {
        matches!(self, Self::PacketsAndTiming)
    }
}

/// Каким муксером пишется файл (для подписи записей журнала на стороне Kotlin). Зеркало `MuxerBackend` журнала:
/// `shell-contract` от `frame-journal` не зависит, поэтому перечисление своё, перевод — в приложении.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacketJournalBackend {
    /// Системный `MediaMuxer` (умолчание).
    #[default]
    SystemMp4,
    /// Наш QuickTime-муксер, `.mov`.
    RustMov,
    /// Наш ISOBMFF-муксер, `.mp4`.
    RustMp4,
}

impl PacketJournalBackend {
    /// Код на шве JNI (зеркало Kotlin `EncoderOutputWire.BACKEND_*`).
    pub const WIRE_SYSTEM_MP4: i32 = 0;
    /// См. [`Self::WIRE_SYSTEM_MP4`].
    pub const WIRE_RUST_MOV: i32 = 1;
    /// См. [`Self::WIRE_SYSTEM_MP4`].
    pub const WIRE_RUST_MP4: i32 = 2;

    /// Число для JNI.
    #[must_use]
    pub const fn wire_code(self) -> i32 {
        match self {
            Self::SystemMp4 => Self::WIRE_SYSTEM_MP4,
            Self::RustMov => Self::WIRE_RUST_MOV,
            Self::RustMp4 => Self::WIRE_RUST_MP4,
        }
    }

    /// Обратный перевод кода, пришедшего от Kotlin. Неизвестный код — `None`: домысливать подпись записи нельзя.
    #[must_use]
    pub const fn from_wire_code(code: i32) -> Option<Self> {
        match code {
            Self::WIRE_SYSTEM_MP4 => Some(Self::SystemMp4),
            Self::WIRE_RUST_MOV => Some(Self::RustMov),
            Self::WIRE_RUST_MP4 => Some(Self::RustMp4),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "video_recorder_tests.rs"]
mod tests;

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
    #[error("внешний USB OTG накопитель отключён: {reason}")]
    UsbDisconnected { reason: String },
    #[error("папка сохранения SAF недоступна: {reason}")]
    SafFolderUnavailable { reason: String },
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

/// Что остаётся от записи после остановки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordingOutput {
    /// Файл на носителе (телефон и все платформы с кодером): пустой файл — оборванная запись.
    #[default]
    File,
    /// Файла нет по устройству платформы: кадры принимаются и шкала времени ведётся, но ничего не сжимается.
    /// Нулевой размер здесь не означает сбой. Так отвечал приёмник ПК до настоящего кодера (`sim-12`); сейчас так не
    /// отвечает ни одна платформа.
    NoFile,
}

/// Задержка кодера AAC телефона (отсчётов на канал), если сессия не называет свою: столько `priming` системный
/// кодер телефона добавляет в начало дорожки, и столько пропускают плееры по `edts`/`elst` файла.
pub const DEFAULT_AAC_PRIMING_SAMPLES: u32 = 1600;

/// Есть ли у платформы системный муксер (`MediaMuxer`), который сам пишет файл `.mp4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemMuxerAvailability {
    /// Есть (телефон).
    Available,
    /// Нет (настольная сборка): `.mp4` собирает Rust-муксер приложения, даже когда настройки просят системный.
    Unavailable,
}

/// Открытая сессия записи на стороне платформы.
pub trait VideoRecorderSession: Send {
    /// Что остаётся после остановки этой сессии.
    fn output(&self) -> RecordingOutput {
        RecordingOutput::File
    }

    /// Входная `Surface` кодера (отдаётся один раз).
    fn take_input_surface(&mut self) -> Option<NativeSurface>;

    /// Переводит сессию на паузу или обратно.
    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure>;

    /// Неблокирующий опрос фоновых потоков.
    fn poll_state(&self) -> VideoRecorderRuntimeState;

    /// Финализирует видео, закрывает `MediaMuxer` и публикует черновик в MediaStore.
    fn finish(self: Box<Self>, timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure>;

    /// Передаёт обработанный `PCM 16-bit LE` чанк в AAC-кодер (для `VideoAudioTrackSpec::AacExternalPcm`).
    fn queue_audio_pcm(&self, _pcm_i16_le: &[u8], _pts_us: i64) -> Result<(), VideoRecorderFailure> {
        Err(VideoRecorderFailure::Platform {
            reason: "внешний PCM не поддерживается этой видеосессией".to_owned(),
        })
    }

    /// Возвращает потокобезопасный приёмник обработанных `PCM 16-bit LE` чанков (для `.mp4` с `AacExternalPcm`).
    fn audio_pcm_queue(&self) -> Option<Arc<dyn AudioPcmQueue>> {
        None
    }

    /// Сообщает AAC-кодеру об окончании входного аудиопотока.
    fn signal_audio_eos(&self) {}

    /// Задержка (`priming`) AAC-кодера этой сессии, отсчётов на канал. По ней приложение поправляет метки пакетов
    /// звука и пишет в файл, сколько отсчётов плееру пропустить в начале дорожки.
    fn aac_priming_samples(&self) -> u32 {
        DEFAULT_AAC_PRIMING_SAMPLES
    }

    /// Забирает открытый выходной `.mov`-файл (MediaStore PFD или локальный файл) для записи муксером Rust.
    fn take_mov_output_file(&mut self) -> Option<std::fs::File> {
        None
    }

    /// Забирает очередной закодированный видеопакет для `.mov`/`.mp4` Rust-муксера.
    fn poll_video_packet(&self, _timeout: Duration) -> Result<VideoPacketPoll, VideoRecorderFailure> {
        Err(VideoRecorderFailure::Platform {
            reason: "экспорт сырых видеопакетов поддерживается только Rust-муксерной сессией".to_owned(),
        })
    }

    /// Забирает очередной сжатый AAC-пакет (`csd-0` или Access Unit) для Rust-муксера `.mp4`.
    fn poll_audio_packet(&self, _timeout: Duration) -> Result<AudioPacketPoll, VideoRecorderFailure> {
        Ok(AudioPacketPoll::EndOfStream)
    }

    /// Актуальный объём данных, записанных на носитель (для оценки оставшегося времени).
    fn bytes_written(&self) -> u64 {
        0
    }

    /// Останавливает видеокодер `.mov` после `signalEndOfInputStream` и возвращает финальный URI/статус.
    fn signal_video_end_of_stream(&self) -> Result<(), VideoRecorderFailure> {
        Ok(())
    }

    /// Публикует черновик `.mov` в `MediaStore` (снимает `IS_PENDING = 1`) и возвращает `media_uri`.
    fn publish_mov_draft(&mut self, _final_size_bytes: u64) -> Result<Option<String>, VideoRecorderFailure> {
        Ok(None)
    }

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

    /// Есть ли системный муксер. Приложение спрашивает перед выбором муксера файла; по умолчанию есть (телефон).
    fn system_muxer(&self) -> SystemMuxerAvailability {
        SystemMuxerAvailability::Available
    }

    /// Открывает аппаратный видеокодер, звук и `MediaMuxer`.
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure>;

    /// Запускает `ForegroundService` на время записи и сохранения.
    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome;

    /// Останавливает `ForegroundService` после сохранения файла.
    fn stop_foreground_service(&self) -> CommandOutcome;
}
