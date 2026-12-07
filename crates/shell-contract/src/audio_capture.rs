//! Контракт захвата звука с микрофонов платформы, выбора источника и защиты музыки (`VD12`–`VD13`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Требуемый режим захвата микрофона на границе оболочки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCaptureBackendKind {
    /// Своя система (`AAudio UNPROCESSED` в `PERFORMANCE_MODE_NONE` с откатом на `AudioRecord`).
    #[default]
    OwnUnprocessed,
    /// Вендорская система (`AudioRecord` с `AudioSource.CAMCORDER`, АРУ/шумодав Qualcomm).
    VendorCamcorder,
}

/// Какой конкретный системный бэкенд/пресет реально открылся на устройстве.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioActualBackend {
    #[default]
    AAudioUnprocessed,
    AudioRecordUnprocessed,
    AudioRecordVoiceRecognition,
    AudioRecordMic,
    AudioRecordCamcorder,
}

/// Выбор источника звука для `setPreferredDevice` (`A1`, `A3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioInputSource {
    #[default]
    Auto,
    BuiltIn,
    UsbC,
    Bluetooth,
}

/// Сырой формат PCM-отсчётов, отдаваемый системным потоком захвата.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSampleEncoding {
    #[default]
    Pcm16Le,
    Pcm24PackedLe,
    PcmFloatLe,
}

impl AudioSampleEncoding {
    /// Размер одного семпла одного канала в байтах.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Pcm16Le => 2,
            Self::Pcm24PackedLe => 3,
            Self::PcmFloatLe => 4,
        }
    }
}

/// Состояние сосуществования записи с системной музыкой и профилем Bluetooth (`VD13`, `A3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioPlaybackCoexistenceState {
    pub a2dp_music_active: bool,
    pub bluetooth_sco_on: bool,
    pub audio_mode: i32,
}

/// Результат реальной маршрутизации аудиовхода на старте потока (`A1`, `A3`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioRouteInfo {
    pub requested_source: AudioInputSource,
    pub actual_source: AudioInputSource,
    pub actual_backend: AudioActualBackend,
    pub device_id: i32,
    pub device_name: Option<String>,
    pub fell_back_to_built_in: bool,
    pub bluetooth_hfp_warning: bool,
    pub coexistence: AudioPlaybackCoexistenceState,
}

/// Параметры открытия входного аудиопотока.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCaptureSpec {
    pub backend: AudioCaptureBackendKind,
    pub source: AudioInputSource,
    pub sample_rate_hz: u32,
    pub channel_count: u8,
    pub prefer_24bit: bool,
}

impl Default for AudioCaptureSpec {
    fn default() -> Self {
        Self {
            backend: AudioCaptureBackendKind::OwnUnprocessed,
            source: AudioInputSource::Auto,
            sample_rate_hz: 48_000,
            channel_count: 2,
            prefer_24bit: true,
        }
    }
}

/// Метаданные одного прочитанного аудиочанка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioReadStatus {
    pub frames_read: u32,
    pub bytes_read: usize,
    pub timestamp_boottime_ns: i64,
    pub timestamp_available: bool,
}

/// Ошибки захвата звука на платформе.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioCaptureError {
    #[error("нет разрешения RECORD_AUDIO")]
    PermissionDenied,
    #[error("не удалось открыть поток захвата звука: {reason}")]
    OpenFailed { reason: String },
    #[error("сбой чтения аудиопотока: {reason}")]
    ReadFailed { reason: String },
    #[error("ошибка платформы аудиозахвата: {reason}")]
    Platform { reason: String },
}

/// Открытый живой поток захвата PCM с микрофона.
pub trait AudioCaptureStream: Send {
    fn route_info(&self) -> &AudioRouteInfo;
    fn encoding(&self) -> AudioSampleEncoding;
    fn sample_rate_hz(&self) -> u32;
    fn channel_count(&self) -> u8;
    fn read_chunk(&mut self, out_bytes: &mut Vec<u8>) -> Result<AudioReadStatus, AudioCaptureError>;
    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState;
}

/// Платформенная фабрика входного аудиопотока (`android-shell` на телефоне, fake на ПК).
pub trait AudioCaptureService: Send + Sync {
    fn open_stream(&self, spec: &AudioCaptureSpec) -> Result<Box<dyn AudioCaptureStream>, AudioCaptureError>;
    fn query_coexistence(&self) -> AudioPlaybackCoexistenceState;
}
