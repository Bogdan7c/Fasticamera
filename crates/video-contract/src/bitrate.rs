//! Пресеты битрейта, проверенные числовые обёртки и аппаратные пределы устройства (`VD8`, сессия 00).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::format::{VideoCodec, VideoColorProfile, VideoFps, VideoResolution};

/// Минимальный ручной битрейт, Мбит/с.
pub const MIN_MANUAL_BITRATE_MBPS: u16 = 1;
/// Максимальный паспортный ручной битрейт (`c2.qti.avc.encoder` из разведки 00), Мбит/с.
pub const MAX_MANUAL_BITRATE_MBPS: u16 = 220;
/// Минимальный битрейт кодера в кбит/с (`MediaCodecInfo` = 1 Мбит/с).
pub const MIN_VIDEO_BITRATE_KBPS: u32 = 1_000;

/// Ошибка создания [`ManualBitrateMbps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "ручной битрейт должен быть от {MIN_MANUAL_BITRATE_MBPS} до {MAX_MANUAL_BITRATE_MBPS} Мбит/с, получено {value}"
)]
pub struct ManualBitrateError {
    /// Отклонённое значение.
    pub value: u16,
}

/// Ручной целевой битрейт в Мбит/с (`1..=220`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct ManualBitrateMbps(u16);

impl ManualBitrateMbps {
    /// Возвращает значение в Мбит/с.
    pub const fn value(self) -> u16 {
        self.0
    }

    /// Переводит в кбит/с.
    pub const fn to_kbps(self) -> VideoBitrateKbps {
        VideoBitrateKbps((self.0 as u32) * 1_000)
    }
}

impl Default for ManualBitrateMbps {
    fn default() -> Self {
        Self(50)
    }
}

impl TryFrom<u16> for ManualBitrateMbps {
    type Error = ManualBitrateError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        if (MIN_MANUAL_BITRATE_MBPS..=MAX_MANUAL_BITRATE_MBPS).contains(&value) {
            Ok(Self(value))
        } else {
            Err(ManualBitrateError { value })
        }
    }
}

impl From<ManualBitrateMbps> for u16 {
    fn from(value: ManualBitrateMbps) -> Self {
        value.0
    }
}

/// Ошибка создания [`VideoBitrateKbps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("битрейт в кбит/с должен быть не меньше {MIN_VIDEO_BITRATE_KBPS}, получено {value}")]
pub struct VideoBitrateError {
    /// Отклонённое значение.
    pub value: u32,
}

/// Битрейт видеопотока в кбит/с (для точного представления таблиц YouTube 6.5 / 7.5 / 9.5 Мбит/с).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct VideoBitrateKbps(u32);

impl VideoBitrateKbps {
    /// Проверяет и создаёт битрейт в кбит/с.
    pub const fn new_kbps(value: u32) -> Result<Self, VideoBitrateError> {
        if value >= MIN_VIDEO_BITRATE_KBPS {
            Ok(Self(value))
        } else {
            Err(VideoBitrateError { value })
        }
    }

    /// Возвращает значение в кбит/с.
    pub const fn as_kbps(self) -> u32 {
        self.0
    }

    /// Возвращает значение в бит/с для настройки `MediaFormat.KEY_BIT_RATE`.
    pub const fn as_bps(self) -> u32 {
        self.0.saturating_mul(1_000)
    }

    /// Возвращает значение в Мбит/с (с плавающей точкой для UI).
    pub const fn as_mbps_f32(self) -> f32 {
        (self.0 as f32) / 1_000.0
    }
}

impl TryFrom<u32> for VideoBitrateKbps {
    type Error = VideoBitrateError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new_kbps(value)
    }
}

impl From<VideoBitrateKbps> for u32 {
    fn from(value: VideoBitrateKbps) -> Self {
        value.0
    }
}

/// Политика выбора битрейта (`VD8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BitratePreset {
    /// Автополитика «Соцсети»: активна **строго** на `1080p SDR8`, на остальных режимах тихо откатывается на `Standard`.
    Social,
    /// Официальные рекомендованные таблицы YouTube под `(разрешение, FPS, SDR/HDR)`.
    YouTube,
    /// Сбалансированный пресет — умолчание.
    #[default]
    Standard,
    /// Повышенный битрейт с приоритетом под монтаж (одобрено владельцем, решение `A1`).
    High,
    /// Максимальный безопасный потолок конкретного устройства (без дропов по замерам сессии 00).
    Maximum,
    /// Ручной ползунок в Мбит/с.
    ManualMbps(ManualBitrateMbps),
}

/// Реальные паспортные и замеренные потолки аппаратных видеокодеков и камер устройства.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoDeviceLimits {
    /// Паспортный потолок HEVC (`MediaCodecInfo`), кбит/с.
    pub hevc_max_kbps: VideoBitrateKbps,
    /// Паспортный потолок H.264/AVC (`MediaCodecInfo`), кбит/с.
    pub avc_max_kbps: VideoBitrateKbps,
    /// Безопасный потолок запроса для `4K 50/60 HDR/LOG` (`c2.qti.hevc.encoder.hdr`), кбит/с.
    pub safe_4k_hfr_hdr_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `4K 50/60 SDR HEVC`, кбит/с.
    pub safe_4k_hfr_sdr_hevc_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `4K 50/60 SDR H.264`, кбит/с.
    pub safe_4k_hfr_avc_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `4K 24/30`, кбит/с.
    pub safe_4k_sfr_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `1080p 50/60/120`, кбит/с.
    pub safe_1080p_hfr_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `1080p 24/30`, кбит/с.
    pub safe_1080p_sfr_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `720p 50/60/120`, кбит/с.
    pub safe_720p_hfr_kbps: VideoBitrateKbps,
    /// Безопасный потолок для `720p 24/30`, кбит/с.
    pub safe_720p_sfr_kbps: VideoBitrateKbps,
    /// Аппаратный потолок FPS фронтальной камеры (`S5K3P9` = 30 fps).
    pub front_max_fps: VideoFps,
    /// Рабочая ширина фронтальной камеры в `Dual-Cam` (`2304`, так как `2304×1296` даёт 0 кадров).
    pub front_dual_cam_width: u32,
    /// Рабочая высота фронтальной камеры в `Dual-Cam` (`1728`).
    pub front_dual_cam_height: u32,
    /// Доступен ли 120 fps RAW на основной камере без root.
    pub main_supports_120fps_raw: bool,
    /// Доступен ли 120 fps RAW на сверхширокоугольной камере без root.
    pub ultrawide_supports_120fps_raw: bool,
    /// Максимальный 4K FPS для 10-битного кодера `hevc.hdr`.
    pub hdr_encoder_max_4k_fps: VideoFps,
    /// Подтверждено ли физическое отключение линзы OIS через `LENS_OPTICAL_STABILIZATION_MODE = OFF`.
    pub ois_physically_disableable: bool,
}

impl VideoDeviceLimits {
    /// Измеренные пределы OnePlus 11 (`CPH2447`) по итогам разведки сессии 00.
    pub const fn oneplus_cph2447() -> Self {
        Self {
            hevc_max_kbps: VideoBitrateKbps(160_000),
            avc_max_kbps: VideoBitrateKbps(220_000),
            // В разведке 00 `hevc.hdr` 4K60 при запросе 80 Мбит/с держит 60.00 fps с `acquire_over = 0` (~117 Мбит/с факт).
            safe_4k_hfr_hdr_kbps: VideoBitrateKbps(80_000),
            safe_4k_hfr_sdr_hevc_kbps: VideoBitrateKbps(100_000),
            safe_4k_hfr_avc_kbps: VideoBitrateKbps(80_000),
            safe_4k_sfr_kbps: VideoBitrateKbps(100_000),
            safe_1080p_hfr_kbps: VideoBitrateKbps(60_000),
            safe_1080p_sfr_kbps: VideoBitrateKbps(50_000),
            safe_720p_hfr_kbps: VideoBitrateKbps(35_000),
            safe_720p_sfr_kbps: VideoBitrateKbps(25_000),
            front_max_fps: VideoFps::Fps30,
            front_dual_cam_width: 2304,
            front_dual_cam_height: 1728,
            main_supports_120fps_raw: true,
            ultrawide_supports_120fps_raw: false,
            hdr_encoder_max_4k_fps: VideoFps::Fps60,
            ois_physically_disableable: true,
        }
    }

    /// Безопасный потолок битрейта (кбит/с) для конкретной конфигурации потока.
    pub fn safe_max_bitrate_kbps(
        &self,
        resolution: VideoResolution,
        fps: VideoFps,
        codec: VideoCodec,
        color: VideoColorProfile,
    ) -> VideoBitrateKbps {
        let codec_cap = match codec {
            VideoCodec::Hevc => self.hevc_max_kbps,
            VideoCodec::H264 => self.avc_max_kbps,
        };
        let is_hfr = fps.is_high_frame_rate();
        let raw_cap = match (resolution, is_hfr, codec, color.requires_10_bit()) {
            (VideoResolution::Uhd4K, true, _, true) => self.safe_4k_hfr_hdr_kbps,
            (VideoResolution::Uhd4K, true, VideoCodec::Hevc, false) => self.safe_4k_hfr_sdr_hevc_kbps,
            (VideoResolution::Uhd4K, true, VideoCodec::H264, false) => self.safe_4k_hfr_avc_kbps,
            (VideoResolution::Uhd4K, false, _, _) => self.safe_4k_sfr_kbps,
            (VideoResolution::P1080, true, _, _) => self.safe_1080p_hfr_kbps,
            (VideoResolution::P1080, false, _, _) => self.safe_1080p_sfr_kbps,
            (VideoResolution::P720, true, _, _) => self.safe_720p_hfr_kbps,
            (VideoResolution::P720, false, _, _) => self.safe_720p_sfr_kbps,
        };
        VideoBitrateKbps(raw_cap.as_kbps().min(codec_cap.as_kbps()))
    }
}

impl Default for VideoDeviceLimits {
    fn default() -> Self {
        Self::oneplus_cph2447()
    }
}

/// Возвращает целевой битрейт для пресета `Social` (гарантированно вызывается только на `1080p SDR8`).
pub(crate) const fn social_1080p_sdr_kbps(fps: VideoFps) -> VideoBitrateKbps {
    if fps.is_high_frame_rate() {
        VideoBitrateKbps(16_000)
    } else {
        VideoBitrateKbps(12_000)
    }
}

/// Официальная таблица рекомендованных битрейтов YouTube под `(разрешение, FPS, SDR/10-bit)`.
pub(crate) const fn youtube_target_kbps(
    resolution: VideoResolution,
    fps: VideoFps,
    color: VideoColorProfile,
) -> VideoBitrateKbps {
    let is_hfr = fps.is_high_frame_rate();
    let is_10bit = color.requires_10_bit();
    let kbps = match (resolution, is_hfr, is_10bit) {
        (VideoResolution::Uhd4K, false, false) => 40_000,
        (VideoResolution::Uhd4K, false, true) => 50_000,
        (VideoResolution::Uhd4K, true, false) => 60_000,
        (VideoResolution::Uhd4K, true, true) => 75_000,
        (VideoResolution::P1080, false, false) => 8_000,
        (VideoResolution::P1080, false, true) => 10_000,
        (VideoResolution::P1080, true, false) => 12_000,
        (VideoResolution::P1080, true, true) => 15_000,
        (VideoResolution::P720, false, false) => 5_000,
        (VideoResolution::P720, false, true) => 6_500,
        (VideoResolution::P720, true, false) => 7_500,
        (VideoResolution::P720, true, true) => 9_500,
    };
    VideoBitrateKbps(kbps)
}

/// Таблица пресета `Standard`.
pub(crate) const fn standard_target_kbps(
    resolution: VideoResolution,
    fps: VideoFps,
    color: VideoColorProfile,
) -> VideoBitrateKbps {
    let is_hfr = fps.is_high_frame_rate();
    let is_10bit = color.requires_10_bit();
    let kbps = match (resolution, is_hfr, is_10bit) {
        (VideoResolution::Uhd4K, false, false) => 35_000,
        (VideoResolution::Uhd4K, false, true) => 42_000,
        (VideoResolution::Uhd4K, true, false) => 50_000,
        (VideoResolution::Uhd4K, true, true) => 60_000,
        (VideoResolution::P1080, false, false) => 14_000,
        (VideoResolution::P1080, false, true) => 18_000,
        (VideoResolution::P1080, true, false) => 20_000,
        (VideoResolution::P1080, true, true) => 25_000,
        (VideoResolution::P720, false, false) => 8_000,
        (VideoResolution::P720, false, true) => 10_000,
        (VideoResolution::P720, true, false) => 12_000,
        (VideoResolution::P720, true, true) => 15_000,
    };
    VideoBitrateKbps(kbps)
}

/// Таблица пресета `High` (поднят для 4K24/30 и 1080p ближе к потолку для монтажа, решение `A1`).
pub(crate) const fn high_target_kbps(
    resolution: VideoResolution,
    fps: VideoFps,
    color: VideoColorProfile,
) -> VideoBitrateKbps {
    let is_hfr = fps.is_high_frame_rate();
    let is_10bit = color.requires_10_bit();
    let kbps = match (resolution, is_hfr, is_10bit) {
        (VideoResolution::Uhd4K, false, false) => 75_000,
        (VideoResolution::Uhd4K, false, true) => 85_000,
        (VideoResolution::Uhd4K, true, false) => 75_000,
        (VideoResolution::Uhd4K, true, true) => 75_000,
        (VideoResolution::P1080, false, false) => 35_000,
        (VideoResolution::P1080, false, true) => 42_000,
        (VideoResolution::P1080, true, false) => 45_000,
        (VideoResolution::P1080, true, true) => 52_000,
        (VideoResolution::P720, false, false) => 18_000,
        (VideoResolution::P720, false, true) => 22_000,
        (VideoResolution::P720, true, false) => 25_000,
        (VideoResolution::P720, true, true) => 30_000,
    };
    VideoBitrateKbps(kbps)
}
