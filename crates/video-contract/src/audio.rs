//! Контракт захвата звука, форматов и собственного DSP-тракта (`VD11`–`VD13`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::range::{Clamped, clamp_to_range};

/// Минимальное усиление DSP в дБ.
pub const MIN_AUDIO_GAIN_DB: i8 = -24;
/// Максимальное усиление DSP в дБ.
pub const MAX_AUDIO_GAIN_DB: i8 = 24;

/// Выбор системы захвата и обработки звука (`VD12`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioPipelineMode {
    /// Вендорская система (`AudioRecord` + `CAMCORDER` с аппаратным АРУ/шумодавом Qualcomm).
    Vendor,
    /// Своя система (`AAudio UNPROCESSED` в `PERFORMANCE_MODE_NONE` + наш Rust DSP-тракт) — умолчание.
    #[default]
    OwnDsp,
}

impl AudioPipelineMode {
    /// Все варианты аудиосистемы.
    pub const ALL: [Self; 2] = [Self::OwnDsp, Self::Vendor];
}

/// Доступные битрейты кодирования AAC-LC, кбит/с (`VD11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AacBitrateKbps {
    /// 128 кбит/с.
    Kbps128,
    /// 192 кбит/с.
    Kbps192,
    /// 256 кбит/с — умолчание.
    #[default]
    Kbps256,
    /// 320 кбит/с.
    Kbps320,
}

impl AacBitrateKbps {
    /// Все варианты битрейта AAC.
    pub const ALL: [Self; 4] = [Self::Kbps128, Self::Kbps192, Self::Kbps256, Self::Kbps320];

    /// Значение в кбит/с.
    pub const fn as_kbps(self) -> u16 {
        match self {
            Self::Kbps128 => 128,
            Self::Kbps192 => 192,
            Self::Kbps256 => 256,
            Self::Kbps320 => 320,
        }
    }

    /// Значение в бит/с для `MediaFormat.KEY_BIT_RATE`.
    pub const fn as_bps(self) -> u32 {
        (self.as_kbps() as u32) * 1_000
    }
}

/// Разрядность несжатого LPCM (`WAV` в контейнере `.mov`, решение `VD11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PcmBitDepth {
    /// 16 бит (signed little/big-endian в QuickTime `sowt`/`twos`).
    Bits16,
    /// 24 бита (`in24` в QuickTime `.mov`, совпадает с нативным трактом `CPH2447`) — умолчание.
    #[default]
    Bits24,
}

impl PcmBitDepth {
    /// Все варианты разрядности LPCM.
    pub const ALL: [Self; 2] = [Self::Bits16, Self::Bits24];

    /// Число бит на отсчёт.
    pub const fn bits(self) -> u8 {
        match self {
            Self::Bits16 => 16,
            Self::Bits24 => 24,
        }
    }
}

/// Формат звуковой дорожки видеофайла (`VD11`: без MP3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    /// Сжатый AAC-LC (пишется в контейнер `.mp4`).
    Aac {
        /// Целевой битрейт AAC.
        bitrate_kbps: AacBitrateKbps,
    },
    /// Несжатый WAV/LPCM (пишется нашим Rust-муксером в контейнер `.mov`).
    WavLpcm {
        /// Разрядность отсчётов.
        bits: PcmBitDepth,
    },
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps256,
        }
    }
}

impl AudioFormat {
    /// Вид формата без параметра качества.
    pub const fn kind(self) -> AudioFormatKind {
        match self {
            Self::Aac { .. } => AudioFormatKind::Aac,
            Self::WavLpcm { .. } => AudioFormatKind::WavLpcm,
        }
    }
}

/// Вид звукового формата без качества: выбор строки `AAC / WAV` в настройках.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormatKind {
    /// Сжатый AAC-LC.
    Aac,
    /// Несжатый WAV/LPCM.
    WavLpcm,
}

impl AudioFormatKind {
    /// Все виды в порядке показа.
    pub const ALL: [Self; 2] = [Self::Aac, Self::WavLpcm];
}

/// Качество, выбранное для КАЖДОГО звукового формата отдельно.
///
/// Переключение `WAV → AAC → WAV` не должно сбрасывать разрядность WAV (и битрейт AAC при
/// обратном переходе): у каждого формата своё запомненное качество, активный формат берёт своё.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AudioQualityPreferences {
    /// Битрейт, который получит AAC.
    pub aac_bitrate: AacBitrateKbps,
    /// Разрядность, которую получит WAV.
    pub wav_depth: PcmBitDepth,
}

impl AudioQualityPreferences {
    /// Полный формат для выбранного вида с его запомненным качеством.
    pub const fn format_of(self, kind: AudioFormatKind) -> AudioFormat {
        match kind {
            AudioFormatKind::Aac => AudioFormat::Aac {
                bitrate_kbps: self.aac_bitrate,
            },
            AudioFormatKind::WavLpcm => AudioFormat::WavLpcm { bits: self.wav_depth },
        }
    }

    /// Запоминает качество из действующего формата (качество другого формата не трогает).
    pub const fn remember(&mut self, format: AudioFormat) {
        match format {
            AudioFormat::Aac { bitrate_kbps } => self.aac_bitrate = bitrate_kbps,
            AudioFormat::WavLpcm { bits } => self.wav_depth = bits,
        }
    }
}

/// Предпочитаемый источник звука для `setPreferredDevice` (`VD12`, решение разведки 00).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSourceKind {
    /// Автовыбор системы (`setPreferredDevice(null)` — внешний при подключении, иначе встроенный) — умолчание.
    #[default]
    Auto,
    /// Принудительно встроенные микрофоны телефона (случайная гарнитура не перехватывает запись).
    BuiltIn,
    /// Внешний USB-C микрофон или аудиоинтерфейс.
    UsbC,
    /// Bluetooth-гарнитура.
    Bluetooth,
}

impl AudioSourceKind {
    /// Все варианты источника звука.
    pub const ALL: [Self; 4] = [Self::Auto, Self::BuiltIn, Self::UsbC, Self::Bluetooth];
}

/// Конфигурация каналов звуковой дорожки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioChannelLayout {
    /// Моно (1 канал).
    Mono,
    /// Стерео (2 канала) — умолчание.
    #[default]
    Stereo,
}

impl AudioChannelLayout {
    /// Количество каналов.
    pub const fn channel_count(self) -> u8 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
        }
    }
}

/// Ошибка создания [`AudioGainDb`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("усиление звука должно быть в диапазоне {MIN_AUDIO_GAIN_DB}..={MAX_AUDIO_GAIN_DB} дБ, получено {value}")]
pub struct AudioGainError {
    /// Отклонённое значение.
    pub value: i8,
}

/// Ручное усиление DSP в дБ (`-24..=24`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "i8", into = "i8")]
pub struct AudioGainDb(i8);

impl AudioGainDb {
    /// Нижняя граница (`-24` дБ).
    pub const MIN: Self = Self(MIN_AUDIO_GAIN_DB);
    /// Верхняя граница (`+24` дБ).
    pub const MAX: Self = Self(MAX_AUDIO_GAIN_DB);

    /// Число с клавиатуры → ближайшее допустимое значение и признак зажима.
    pub const fn clamped_from(requested_db: i64) -> Clamped<Self> {
        let (value, clamp) = clamp_to_range(requested_db, Self::MIN.0 as i64, Self::MAX.0 as i64);
        // После зажима значение лежит в `-24..=24` и без потерь помещается в `i8`.
        Clamped {
            value: Self(value as i8),
            clamp,
        }
    }

    /// Возвращает усиление в дБ.
    pub const fn value(self) -> i8 {
        self.0
    }
}

impl TryFrom<i8> for AudioGainDb {
    type Error = AudioGainError;

    fn try_from(value: i8) -> Result<Self, Self::Error> {
        if (MIN_AUDIO_GAIN_DB..=MAX_AUDIO_GAIN_DB).contains(&value) {
            Ok(Self(value))
        } else {
            Err(AudioGainError { value })
        }
    }
}

impl From<AudioGainDb> for i8 {
    fn from(value: AudioGainDb) -> Self {
        value.0
    }
}

/// Частота среза ФВЧ от шума ветра в «Своей системе» (`A2`: по умолчанию выключен).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindFilterHpf {
    /// Отключён (чтобы не резать низкие частоты без запроса) — умолчание.
    #[default]
    Off,
    /// Срез 80 Гц.
    Hz80,
    /// Агрессивный срез 120 Гц для сильного ветра.
    Hz120,
}

impl WindFilterHpf {
    /// Все варианты фильтра ветра.
    pub const ALL: [Self; 3] = [Self::Off, Self::Hz80, Self::Hz120];

    /// Частота среза в герцах (`None` при `Off`).
    pub const fn cutoff_hz(self) -> Option<u16> {
        match self {
            Self::Off => None,
            Self::Hz80 => Some(80),
            Self::Hz120 => Some(120),
        }
    }
}

/// Состояние лимитера перегрузки в `audio-engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioLimiterToggle {
    /// Включён (защита от клиппинга) — умолчание.
    #[default]
    On,
    /// Выключен (чистый неурезанный сигнал).
    Off,
}

impl AudioLimiterToggle {
    /// Активен ли лимитер.
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Параметры собственного DSP-тракта `audio-engine` (`VD12`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AudioDspSettings {
    /// Ручное усиление в дБ.
    pub gain_db: AudioGainDb,
    /// Защитный лимитер от перегруза.
    pub limiter: AudioLimiterToggle,
    /// Фильтр ветра (HPF).
    pub wind_hpf: WindFilterHpf,
    /// Моно или стерео.
    pub channels: AudioChannelLayout,
}

/// Итоговый статус маршрутизации микрофона на старте записи (`A1`, `A3`, `VD12`–`VD13`).
///
/// Явно сообщает экрану и диагностике, сработал ли откат отсутствующего внешнего микрофона
/// на встроенные (`A1`) и активировался ли голосовой профиль Bluetooth HFP (`A3`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AudioRouteStatus {
    /// Какой источник выбрал пользователь.
    pub requested_source: AudioSourceKind,
    /// Какой источник реально открыт системой захвата.
    pub actual_source: AudioSourceKind,
    /// Выбранный внешний микрофон (`UsbC` или `Bluetooth`) отсутствовал — выполнен откат на `BuiltIn` (`A1`).
    pub fell_back_to_built_in: bool,
    /// Активен Bluetooth-микрофон (`A3`): ОС переключила гарнитуру в HFP/SCO, музыка A2DP остановлена.
    pub bluetooth_hfp_warning: bool,
    /// Имя выбранного аудиустройства от ОС (если доступно).
    pub device_name: Option<String>,
}

/// Полная конфигурация записи звука в видеорежиме.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AudioRecordingConfig {
    /// Вендорская или своя аудиосистема.
    pub pipeline: AudioPipelineMode,
    /// Формат дорожки (`AAC` для `.mp4` или `WAV/LPCM` для `.mov`).
    pub format: AudioFormat,
    /// Выбранный микрофон / вход.
    pub source: AudioSourceKind,
    /// Настройки нашего DSP-тракта (применяются при `OwnDsp`).
    pub dsp: AudioDspSettings,
}
