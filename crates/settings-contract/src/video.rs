//! Группа настроек видеорежима (`VD1`–`VD19`).

use serde::{Deserialize, Serialize};
use video_contract::{
    AudioRecordingConfig, BitratePreset, DualCamSettings, LowSpaceWarningThreshold, Mp4MuxerBackend, SlowMoBehavior,
    StabilizationSettings, StorageDestination, TorchVideoMode, VideoCodec, VideoColorProfile, VideoFps,
    VideoResolution, ViewAssistMode,
};

/// Блокировка переключения объективов во время записи (`VD16`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockCameraSetting {
    /// Смена объектива `0.6× ↔ 1×` во время записи разрешена — умолчание.
    #[default]
    Off,
    /// Блокировать смену объектива во время записи.
    On,
}

/// Автоматическое снижение частоты кадров в темноте при записи видео (`VD19`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoLowLightFpsSetting {
    /// Выключено (постоянный выбранный FPS) — умолчание (`VD19`).
    #[default]
    Off,
    /// Разрешено снижать FPS в темноте ради экспозиции.
    On,
}

/// Звуковые сигналы старта/паузы/стопа записи (с учётом беззвучного режима, решение `VD19`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoRecordSoundSetting {
    /// Включены (проигрываются вне аудиопотока записи) — умолчание.
    #[default]
    On,
    /// Беззвучно (только хаптика).
    Off,
}

/// Полный набор пользовательских настроек видеорежима.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoSettings {
    /// Разрешение записи (`720p / 1080p / 4K`).
    pub resolution: VideoResolution,
    /// Целевая частота кадров (`24 / 30 / 50 / 60`).
    pub fps: VideoFps,
    /// Видеокодек (`H.264 / HEVC`).
    pub codec: VideoCodec,
    /// Цветовой профиль (`SDR8 / HLG10 / PQ10 / ACEScct LOG`).
    pub color: VideoColorProfile,
    /// Режим просмотра на экране для `ACEScct LOG` (по умолчанию плоский LOG, решение `VD7`).
    pub view_assist: ViewAssistMode,
    /// Пресет битрейта (`Social / YouTube / Standard / High / Maximum / ManualMbps`).
    pub bitrate_preset: BitratePreset,
    /// Настройки гиро-стабилизации и чувствительности.
    pub stabilization: StabilizationSettings,
    /// Настройки звука (вендорская vs своя система, формат AAC/WAV, источник, DSP).
    pub audio: AudioRecordingConfig,
    /// Место сохранения (`MediaStore / Custom SAF / USB OTG SAF`).
    pub storage: StorageDestination,
    /// Выбор реализации муксера для `.mp4` (`VD22`: системный `MediaMuxer` или наш Rust ISOBMFF).
    pub mp4_muxer: Mp4MuxerBackend,
    /// Порог предупреждения о малом свободном месте (2 / 5 / 10 ГиБ, решение `A4`).
    pub low_space_warning: LowSpaceWarningThreshold,
    /// Настройки Dual-Cam (вкл/выкл, 1 файл PiP или 2 отдельных файла, геометрия PiP).
    pub dual_cam: DualCamSettings,
    /// Поведение режима Slow-Mo на `120 fps` RAW основной камеры (`A3`).
    pub slow_mo: SlowMoBehavior,
    /// Блокировка переключения камер во время записи (`Lock Camera`).
    pub lock_camera: LockCameraSetting,
    /// Автоматическое снижение FPS при недостатке света (`Auto Low Light FPS`, выкл. по ум.).
    pub auto_low_light_fps: AutoLowLightFpsSetting,
    /// Режим фонарика в видео (`Off / On / Auto`).
    pub torch: TorchVideoMode,
    /// Звук старта/стопа видеозаписи.
    pub record_sound: VideoRecordSoundSetting,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            view_assist: ViewAssistMode::FlatLog,
            bitrate_preset: BitratePreset::Standard,
            stabilization: StabilizationSettings::default(),
            audio: AudioRecordingConfig::default(),
            storage: StorageDestination::DefaultMediaStore,
            mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
            low_space_warning: LowSpaceWarningThreshold::Gb5,
            dual_cam: DualCamSettings::default(),
            slow_mo: SlowMoBehavior::Slow4xTo30Fps,
            lock_camera: LockCameraSetting::Off,
            auto_low_light_fps: AutoLowLightFpsSetting::Off,
            torch: TorchVideoMode::Off,
            record_sound: VideoRecordSoundSetting::On,
        }
    }
}
