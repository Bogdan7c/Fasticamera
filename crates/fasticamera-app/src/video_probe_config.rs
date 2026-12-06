//! Настройки измерительной пробы записи видео 06a (`camera.scenarios.video_probe`).
//!
//! Значения могут прийти из intent-параметра `video_probe_plan` (JSON) и проверяются при
//! старте процесса с указанием точного поля ошибки. Опечатки в именах полей отвергаются (`deny_unknown_fields`).

use std::path::PathBuf;

use render_loop::viewfinder::{VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent};
use serde::{Deserialize, Serialize};
use shell_contract::video_probe::{VideoProbeAudioMode, VideoProbeCodecProfile, VideoProbeSpec};

/// Имя аппаратного 10-битного HLG-кодека OnePlus 11 (факт сессии 00, DN74).
pub const DEFAULT_HLG10_CODEC: &str = "c2.qti.hevc.encoder.hdr";
/// Имя аппаратного 8-битного SDR-кодека OnePlus 11 (DN74).
pub const DEFAULT_SDR8_CODEC: &str = "c2.qti.hevc.encoder";

/// Режим прогона сценария `video-probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeRunMode {
    /// Одиночный прогон заданной длительности (`duration_ms`).
    #[default]
    Single,
    /// Парный A/B-замер тока батареи и времени GPU: кодер ВЫКЛ vs ВКЛ (DN75, схема ABBA).
    AbPower,
    /// Длинный прогон с минутными снимками тепла/частоты/потерь и опциональными хлопками A/V.
    Endurance,
}

/// Формат цвета кодера в плане пробы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeFormatSetting {
    #[default]
    Hlg10,
    Sdr8,
}

impl VideoProbeFormatSetting {
    /// Переводит в цветовой режим цели рендера.
    pub fn render_color_mode(self) -> VideoProbeColorMode {
        match self {
            Self::Hlg10 => VideoProbeColorMode::Hlg10,
            Self::Sdr8 => VideoProbeColorMode::Sdr8,
        }
    }

    /// Дефолтное имя кодека Android для этого формата.
    pub fn default_codec_name(self) -> &'static str {
        match self {
            Self::Hlg10 => DEFAULT_HLG10_CODEC,
            Self::Sdr8 => DEFAULT_SDR8_CODEC,
        }
    }
}

/// Полная секция `camera.scenarios.video_probe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoProbeConfig {
    pub mode: VideoProbeRunMode,
    /// Режим GPU-цепочки видео (`UnifiedVideoIsp` — единый проход 16b, `LegacyViewfinderUpscale` — откат).
    pub chain_mode: VideoProbeChainMode,
    /// Запас ячеек 2×2 вокруг выходного кадра под стабилизацию `[x, y]`.
    pub stab_margin_cells: [u32; 2],
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub format: VideoProbeFormatSetting,
    pub codec: Option<String>,
    pub bitrate_bps: u32,
    pub i_frame_interval_s: u32,
    pub orientation_hint_degrees: u16,
    pub duration_ms: u64,
    pub snapshot_interval_ms: u64,
    pub audio: bool,
    pub audio_sample_rate_hz: u32,
    pub audio_channels: u16,
    pub audio_bitrate_bps: u32,
    pub clap_prompts: bool,
    pub ab_pairs: usize,
    pub ab_window_ms: u64,
    pub keep_file: bool,
    pub file_name: Option<String>,
    pub output_dir: Option<String>,
}

impl Default for VideoProbeConfig {
    fn default() -> Self {
        Self {
            mode: VideoProbeRunMode::Single,
            chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
            stab_margin_cells: [0, 0],
            width: 3840,
            height: 2160,
            fps: 60,
            format: VideoProbeFormatSetting::Hlg10,
            codec: None,
            bitrate_bps: 80_000_000,
            i_frame_interval_s: 1,
            orientation_hint_degrees: 90,
            duration_ms: 10_000,
            snapshot_interval_ms: 60_000,
            audio: true,
            audio_sample_rate_hz: 48_000,
            audio_channels: 2,
            audio_bitrate_bps: 192_000,
            clap_prompts: false,
            ab_pairs: 2,
            ab_window_ms: 20_000,
            keep_file: false,
            file_name: None,
            output_dir: None,
        }
    }
}

/// Ошибка проверки настроек пробы `video_probe`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VideoProbeConfigError {
    #[error("video_probe.{field} должно быть больше нуля")]
    Zero { field: &'static str },
    #[error("video_probe.codec не может быть пустой строкой")]
    EmptyCodec,
    #[error("video_probe.orientation_hint_degrees={0}: допустимы только 0, 90, 180, 270")]
    InvalidOrientation(u16),
    #[error("video_probe.file_name={0:?}: должно быть простым именем файла без '/'")]
    InvalidFileName(String),
    #[error("video_probe.stab_margin_cells.{axis}={value}: максимум {max} ячеек")]
    StabMarginTooLarge { axis: &'static str, value: u32, max: u32 },
}

/// Верхний предел запаса ячеек 2×2 на ось (ограничение конфига до геометрии сенсора).
pub const MAX_STAB_MARGIN_CELLS: u32 = 256;

impl VideoProbeConfig {
    /// Проверяет корректность полей плана.
    pub fn validate(&self) -> Result<(), VideoProbeConfigError> {
        for (field, value) in [
            ("width", u64::from(self.width)),
            ("height", u64::from(self.height)),
            ("fps", u64::from(self.fps)),
            ("bitrate_bps", u64::from(self.bitrate_bps)),
            ("i_frame_interval_s", u64::from(self.i_frame_interval_s)),
            ("duration_ms", self.duration_ms),
            ("snapshot_interval_ms", self.snapshot_interval_ms),
            ("ab_pairs", self.ab_pairs as u64),
            ("ab_window_ms", self.ab_window_ms),
        ] {
            if value == 0 {
                return Err(VideoProbeConfigError::Zero { field });
            }
        }
        if self.audio {
            for (field, value) in [
                ("audio_sample_rate_hz", u64::from(self.audio_sample_rate_hz)),
                ("audio_channels", u64::from(self.audio_channels)),
                ("audio_bitrate_bps", u64::from(self.audio_bitrate_bps)),
            ] {
                if value == 0 {
                    return Err(VideoProbeConfigError::Zero { field });
                }
            }
        }
        if let Some(codec) = &self.codec
            && codec.trim().is_empty()
        {
            return Err(VideoProbeConfigError::EmptyCodec);
        }
        if !matches!(self.orientation_hint_degrees, 0 | 90 | 180 | 270) {
            return Err(VideoProbeConfigError::InvalidOrientation(self.orientation_hint_degrees));
        }
        if let Some(name) = &self.file_name
            && (name.trim().is_empty() || name.contains('/') || name.contains('\\'))
        {
            return Err(VideoProbeConfigError::InvalidFileName(name.clone()));
        }
        for (axis, value) in [("x", self.stab_margin_cells[0]), ("y", self.stab_margin_cells[1])] {
            if value > MAX_STAB_MARGIN_CELLS {
                return Err(VideoProbeConfigError::StabMarginTooLarge {
                    axis,
                    value,
                    max: MAX_STAB_MARGIN_CELLS,
                });
            }
        }
        Ok(())
    }

    /// Целевой размер swapchain кодера.
    pub fn target_extent(&self) -> VideoProbeTargetExtent {
        VideoProbeTargetExtent {
            width: self.width,
            height: self.height,
        }
    }

    /// Эффективное имя аппаратного кодека.
    pub fn resolved_codec_name(&self) -> String {
        self.codec
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.format.default_codec_name())
            .to_owned()
    }

    /// Собирает полную спецификацию [`VideoProbeSpec`] для указанного суффикса файла.
    pub fn build_spec(&self, run_tag: &str) -> Result<VideoProbeSpec, String> {
        let dir = self
            .output_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "video_probe.output_dir не задан: некуда писать временный MP4".to_owned())?;
        let file_name = self.file_name.clone().unwrap_or_else(|| format!("{run_tag}.mp4"));
        let mut path = PathBuf::from(dir);
        path.push(file_name);
        let codec_name = self.resolved_codec_name();
        let profile = match self.format {
            VideoProbeFormatSetting::Hlg10 => VideoProbeCodecProfile::Hevc10BitHlg { codec_name },
            VideoProbeFormatSetting::Sdr8 => VideoProbeCodecProfile::Hevc8BitSdr { codec_name },
        };
        let audio = if self.audio {
            VideoProbeAudioMode::Aac {
                sample_rate_hz: self.audio_sample_rate_hz,
                channel_count: self.audio_channels,
                bitrate_bps: self.audio_bitrate_bps,
            }
        } else {
            VideoProbeAudioMode::Disabled
        };
        Ok(VideoProbeSpec {
            output_path: path.to_string_lossy().into_owned(),
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_bps: self.bitrate_bps,
            i_frame_interval_s: self.i_frame_interval_s,
            orientation_hint_degrees: self.orientation_hint_degrees,
            profile,
            audio,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_overrides_parse_and_validate() {
        let def = VideoProbeConfig::default();
        assert_eq!(def.chain_mode, VideoProbeChainMode::UnifiedVideoIsp);
        assert_eq!(def.stab_margin_cells, [0, 0]);

        let cfg: VideoProbeConfig = serde_json::from_str(
            r#"{"mode":"ab_power","chain_mode":"legacy_viewfinder_upscale","stab_margin_cells":[32,18],"format":"sdr8","width":1920,"height":1080,"audio":false}"#,
        )
        .expect("json");
        cfg.validate().expect("valid");
        assert_eq!(cfg.mode, VideoProbeRunMode::AbPower);
        assert_eq!(cfg.chain_mode, VideoProbeChainMode::LegacyViewfinderUpscale);
        assert_eq!(cfg.stab_margin_cells, [32, 18]);
        assert_eq!(cfg.resolved_codec_name(), DEFAULT_SDR8_CODEC);
        assert!(!cfg.audio);
    }

    #[test]
    fn unknown_field_and_zero_dimension_are_rejected() {
        let err = serde_json::from_str::<VideoProbeConfig>(r#"{"typo_key": 1}"#);
        assert!(err.is_err());
        let zero = VideoProbeConfig {
            width: 0,
            ..VideoProbeConfig::default()
        };
        assert!(matches!(
            zero.validate(),
            Err(VideoProbeConfigError::Zero { field: "width" })
        ));
        let bad_margin = VideoProbeConfig {
            stab_margin_cells: [MAX_STAB_MARGIN_CELLS + 1, 0],
            ..VideoProbeConfig::default()
        };
        assert!(matches!(
            bad_margin.validate(),
            Err(VideoProbeConfigError::StabMarginTooLarge { axis: "x", .. })
        ));
    }
}
