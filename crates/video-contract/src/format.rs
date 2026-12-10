//! Базовые форматы видеопотока, цвета, Slow-Mo и подсветки.

use serde::{Deserialize, Serialize};

/// Разрешение итогового видеофайла (`VD3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoResolution {
    /// 1280×720.
    P720,
    /// 1920×1080.
    P1080,
    /// 3840×2160 (4K UHD) — умолчание.
    #[default]
    Uhd4K,
}

impl VideoResolution {
    /// Все поддерживаемые разрешения в порядке роста.
    pub const ALL: [Self; 3] = [Self::P720, Self::P1080, Self::Uhd4K];

    /// Ширина и высота кадра в пикселях (альбомная ориентация кодера).
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
            Self::Uhd4K => (3840, 2160),
        }
    }
}

/// Частота кадров видео (`VD3`, `VD4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoFps {
    /// 24 к/с (кино-частота).
    Fps24,
    /// 30 к/с.
    Fps30,
    /// 50 к/с (PAL).
    Fps50,
    /// 60 к/с — умолчание для обычной записи.
    #[default]
    Fps60,
    /// 120 к/с (аппаратный RAW-режим основной камеры OnePlus 11, решение `VD4`).
    Fps120,
}

impl VideoFps {
    /// Обычные частоты записи (без HFR Slow-Mo).
    pub const STANDARD_ALL: [Self; 4] = [Self::Fps24, Self::Fps30, Self::Fps50, Self::Fps60];

    /// Число кадров в секунду.
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Fps24 => 24,
            Self::Fps30 => 30,
            Self::Fps50 => 50,
            Self::Fps60 => 60,
            Self::Fps120 => 120,
        }
    }

    /// Высокая частота кадров (`≥ 50 fps`), требующая повышенного битрейта.
    pub const fn is_high_frame_rate(self) -> bool {
        matches!(self, Self::Fps50 | Self::Fps60 | Self::Fps120)
    }

    /// Нижняя граница частоты для `Auto Low Light FPS` (решение владельца 09.12.2026).
    ///
    /// В темноте частота снижается **вдвое** в своём семействе, чтобы движение оставалось ровным:
    /// `60 → 30`, `50 → 25`, `120 → 60`; `30 → 24` (ниже 24 кино уже не кино); на `24` снижать некуда.
    /// `25 fps` в записи не выбирается, поэтому граница выражена числом кадров, а не [`VideoFps`].
    pub const fn low_light_floor(self) -> LowLightFpsFloor {
        match self {
            Self::Fps24 => LowLightFpsFloor::NoDrop,
            Self::Fps30 => LowLightFpsFloor::DropTo { floor_fps: 24 },
            Self::Fps50 => LowLightFpsFloor::DropTo { floor_fps: 25 },
            Self::Fps60 => LowLightFpsFloor::DropTo { floor_fps: 30 },
            Self::Fps120 => LowLightFpsFloor::DropTo { floor_fps: 60 },
        }
    }
}

/// Куда `Auto Low Light FPS` вправе опустить частоту кадров в темноте.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LowLightFpsFloor {
    /// Снижать некуда (`24 fps`): частота остаётся выбранной.
    NoDrop,
    /// Можно опустить частоту до `floor_fps` кадров в секунду.
    DropTo {
        /// Нижняя граница, кадров в секунду.
        floor_fps: u32,
    },
}

/// Видеокодек (`VD5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    /// H.264 / AVC (только 8-бит SDR Rec.709).
    H264,
    /// H.265 / HEVC (поддерживает 8-бит SDR и 10-бит HDR / ACEScct LOG) — умолчание.
    #[default]
    Hevc,
}

impl VideoCodec {
    /// Все поддерживаемые кодеки.
    pub const ALL: [Self; 2] = [Self::H264, Self::Hevc];

    /// Поддерживает ли кодек 10-битный профиль (`Main 10`).
    pub const fn supports_10_bit(self) -> bool {
        matches!(self, Self::Hevc)
    }
}

/// Цветовой профиль и передаточная характеристика видео (`VD5`–`VD7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoColorProfile {
    /// 8-бит SDR в пространстве Rec.709 — умолчание.
    #[default]
    Sdr8Rec709,
    /// 10-бит HDR HLG (Rec.2020, ARIB STD-B67).
    Hdr10Hlg,
    /// 10-бит HDR10 PQ (Rec.2020, SMPTE ST 2084).
    Hdr10Pq,
    /// 10-бит 4:2:0 LOG по спецификации Academy ACEScct (AP1).
    LogAcescct,
}

impl VideoColorProfile {
    /// Все цветовые профили в порядке показа в настройках.
    pub const ALL: [Self; 4] = [Self::Sdr8Rec709, Self::Hdr10Hlg, Self::Hdr10Pq, Self::LogAcescct];

    /// Требуется ли 10-битный кодек (`HEVC Main 10`).
    pub const fn requires_10_bit(self) -> bool {
        !matches!(self, Self::Sdr8Rec709)
    }

    /// Является ли профиль HDR (HLG или PQ).
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::Hdr10Hlg | Self::Hdr10Pq)
    }

    /// Должен ли ISP обходить настройки вида (`Look`) и основу тона (`VD7`, инвариант 2).
    pub const fn bypasses_look_and_tone_base(self) -> bool {
        matches!(self, Self::LogAcescct)
    }

    /// Цветовой режим, который видит пользователь (`SDR / HDR / LOG`), без стандарта HDR.
    pub const fn mode(self) -> VideoColorMode {
        match self {
            Self::Sdr8Rec709 => VideoColorMode::Sdr,
            Self::Hdr10Hlg | Self::Hdr10Pq => VideoColorMode::Hdr,
            Self::LogAcescct => VideoColorMode::Log,
        }
    }

    /// Профиль для выбранного режима: для `HDR` стандарт берётся из предпочтения пользователя.
    ///
    /// Режим и стандарт HDR — две независимые настройки: переход `HDR → SDR → HDR` не должен
    /// терять выбранный стандарт (`PQ` оставался бы `HLG`, если хранить только профиль).
    pub const fn for_mode(mode: VideoColorMode, hdr_standard: HdrStandard) -> Self {
        match mode {
            VideoColorMode::Sdr => Self::Sdr8Rec709,
            VideoColorMode::Hdr => hdr_standard.profile(),
            VideoColorMode::Log => Self::LogAcescct,
        }
    }

    /// Стандарт HDR этого профиля; [`HdrStandardOfProfile::NotHdr`] для `SDR` и `LOG`.
    pub const fn hdr_standard(self) -> HdrStandardOfProfile {
        match self {
            Self::Hdr10Hlg => HdrStandardOfProfile::Hdr(HdrStandard::Hlg),
            Self::Hdr10Pq => HdrStandardOfProfile::Hdr(HdrStandard::Pq),
            Self::Sdr8Rec709 | Self::LogAcescct => HdrStandardOfProfile::NotHdr,
        }
    }
}

/// Цветовой режим записи так, как его выбирает пользователь (быстрый выбор `SDR / HDR / LOG`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoColorMode {
    /// 8-бит SDR Rec.709 — умолчание.
    #[default]
    Sdr,
    /// 10-бит HDR; стандарт (`HLG` / `PQ`) — отдельное предпочтение [`HdrStandard`].
    Hdr,
    /// 10-бит ACEScct LOG.
    Log,
}

impl VideoColorMode {
    /// Все режимы в порядке показа.
    pub const ALL: [Self; 3] = [Self::Sdr, Self::Hdr, Self::Log];
}

/// Предпочитаемый стандарт HDR (`Settings → Video → HDR Standard`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrStandard {
    /// HLG (ARIB STD-B67) — умолчание, совместим с SDR-экранами.
    #[default]
    Hlg,
    /// HDR10 PQ (SMPTE ST 2084).
    Pq,
}

impl HdrStandard {
    /// Все стандарты в порядке показа.
    pub const ALL: [Self; 2] = [Self::Hlg, Self::Pq];

    /// Цветовой профиль записи для этого стандарта.
    pub const fn profile(self) -> VideoColorProfile {
        match self {
            Self::Hlg => VideoColorProfile::Hdr10Hlg,
            Self::Pq => VideoColorProfile::Hdr10Pq,
        }
    }
}

/// Стандарт HDR конкретного профиля (у `SDR` и `LOG` его нет).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HdrStandardOfProfile {
    /// Профиль не HDR.
    NotHdr,
    /// Профиль HDR этого стандарта.
    Hdr(HdrStandard),
}

/// Режим предпросмотра на экране во время записи в LOG (`VD7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewAssistMode {
    /// Плоский логарифм как есть — умолчание (`VD7`).
    #[default]
    FlatLog,
    /// Нормализованный просмотр Rec.709 поверх одного выхода ISP без второго прохода.
    Rec709Preview,
}

impl ViewAssistMode {
    /// Все варианты режима просмотра.
    pub const ALL: [Self; 2] = [Self::FlatLog, Self::Rec709Preview];
}

/// Поведение режима замедленной съёмки на `CPH2447` (`VD4`, итоги разведки 00, решение `A3`).
///
/// На OnePlus 11 без root работает честный `120 fps` RAW (`4096×2304`, режим 9) на основной камере;
/// на ширике и фронталке аппаратного режима > `60 fps` нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlowMoBehavior {
    /// 120 к/с → 30 к/с в контейнере (замедление 4×, без звука) — умолчание.
    #[default]
    Slow4xTo30Fps,
    /// 120 к/с → 24 к/с в контейнере (замедление 5×, без звука).
    Slow5xTo24Fps,
    /// Запись полного файла 120 к/с со звуком на нормальной скорости (`1×`).
    FullSpeed120FpsWithAudio,
}

impl SlowMoBehavior {
    /// Варианты в порядке отображения в настройках (решение `A3`).
    pub const ALL: [Self; 3] = [Self::Slow4xTo30Fps, Self::Slow5xTo24Fps, Self::FullSpeed120FpsWithAudio];

    /// Частота кадров захвата с сенсора.
    pub const fn capture_fps(self) -> VideoFps {
        VideoFps::Fps120
    }

    /// Частота кадров воспроизведения, записываемая в контейнер.
    pub const fn playback_fps(self) -> VideoFps {
        match self {
            Self::Slow4xTo30Fps => VideoFps::Fps30,
            Self::Slow5xTo24Fps => VideoFps::Fps24,
            Self::FullSpeed120FpsWithAudio => VideoFps::Fps120,
        }
    }

    /// Пишется ли звуковая дорожка в этом режиме Slow-Mo.
    pub const fn records_audio(self) -> bool {
        matches!(self, Self::FullSpeed120FpsWithAudio)
    }
}

/// Режим фонарика в видео (`VD19`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TorchVideoMode {
    /// Выключен — умолчание.
    #[default]
    Off,
    /// Включён постоянно на время превью/записи.
    On,
    /// Автоматическое включение при низкой освещённости (по замеру видео-3A).
    Auto,
}

impl TorchVideoMode {
    /// Все варианты режима фонарика.
    pub const ALL: [Self; 3] = [Self::Off, Self::On, Self::Auto];
}
