//! Какими командами запускается `ffmpeg`: видео (сырые кадры → Annex B) и звук (PCM → ADTS).

use shell_contract::ready_frame::{ReadyFrameMatrix, ReadyFramePixels};
use shell_contract::video_recorder::{VideoCodecKind, VideoRecorderColor, VideoRecorderSpec};

use super::config::VideoEncoderChoice;

/// Общее начало команд: только предупреждения и ошибки, без строки хода и без чтения клавиатуры.
const COMMON_ARGS: &[&str] = &["-hide_banner", "-loglevel", "warning", "-nostats", "-nostdin"];

/// Что именно сжимать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VideoStreamFormat {
    pub codec: VideoCodecKind,
    pub color: VideoRecorderColor,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    /// Через сколько кадров ключевой.
    pub keyframe_interval_frames: u32,
}

impl VideoStreamFormat {
    /// Формат из заказа приложения; `Err` — такой кодер ПК не делает.
    pub(super) fn of(spec: &VideoRecorderSpec) -> Result<Self, String> {
        if spec.codec == VideoCodecKind::H264 && spec.color != VideoRecorderColor::Sdr8Bt709 {
            return Err(format!(
                "H.264 на ПК пишется только в 8 бит SDR, просили {:?}",
                spec.color
            ));
        }
        let size = (spec.width, spec.height);
        if ReadyFramePixels::Nv12.frame_bytes(spec.width, spec.height).is_none() || spec.fps == 0 {
            return Err(format!("недопустимый формат кадра: {size:?} @ {}", spec.fps));
        }
        Ok(Self {
            codec: spec.codec,
            color: spec.color,
            width: spec.width,
            height: spec.height,
            fps: spec.fps,
            bitrate_bps: spec.bitrate_bps,
            keyframe_interval_frames: spec.fps.saturating_mul(spec.i_frame_interval_s).max(1),
        })
    }

    /// Раскладка байтов кадра, которую просим у рендера: HDR и LOG — 10 бит.
    pub(super) fn pixels(&self) -> ReadyFramePixels {
        match self.color {
            VideoRecorderColor::Sdr8Bt709 => ReadyFramePixels::Nv12,
            VideoRecorderColor::Hdr10Hlg | VideoRecorderColor::Hdr10Pq { .. } | VideoRecorderColor::LogAcescct => {
                ReadyFramePixels::P010
            }
        }
    }

    /// Матрица YUV. У LOG в файле нет меток цвета (как на телефоне), а без них плееры считают матрицу BT.709.
    pub(super) fn matrix(&self) -> ReadyFrameMatrix {
        match self.color {
            VideoRecorderColor::Sdr8Bt709 | VideoRecorderColor::LogAcescct => ReadyFrameMatrix::Bt709,
            VideoRecorderColor::Hdr10Hlg | VideoRecorderColor::Hdr10Pq { .. } => ReadyFrameMatrix::Bt2020NonConstant,
        }
    }

    fn pixel_format(&self) -> &'static str {
        match self.pixels() {
            ReadyFramePixels::Nv12 => "nv12",
            ReadyFramePixels::P010 => "p010le",
        }
    }

    /// Метки цвета входа: кодер переносит их в VUI потока. Диапазон всегда ограниченный («ТВ»).
    fn color_tags(&self) -> &'static [&'static str] {
        match self.color {
            VideoRecorderColor::Sdr8Bt709 => &[
                "-color_range",
                "tv",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
            ],
            VideoRecorderColor::Hdr10Hlg => &[
                "-color_range",
                "tv",
                "-colorspace",
                "bt2020nc",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "arib-std-b67",
            ],
            VideoRecorderColor::Hdr10Pq { .. } => &[
                "-color_range",
                "tv",
                "-colorspace",
                "bt2020nc",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "smpte2084",
            ],
            VideoRecorderColor::LogAcescct => &["-color_range", "tv"],
        }
    }
}

/// Команда сжатия видео: кадры из stdin, поток Annex B в stdout, без B-кадров (порядок пакетов = порядок кадров).
pub(super) fn video_args(encoder: &VideoEncoderChoice, async_depth: u32, format: &VideoStreamFormat) -> Vec<String> {
    let codec = match format.codec {
        VideoCodecKind::Hevc => "hevc",
        VideoCodecKind::H264 => "h264",
    };
    let (api, device) = match encoder {
        VideoEncoderChoice::Vaapi { device } => ("vaapi", device),
        VideoEncoderChoice::Vulkan { device } => ("vulkan", device),
    };
    let surface_format = match format.pixels() {
        ReadyFramePixels::Nv12 => "nv12",
        ReadyFramePixels::P010 => "p010",
    };
    let mut args = strings(COMMON_ARGS);
    args.extend(strings(&["-init_hw_device"]));
    args.push(format!("{api}=gpu:{device}"));
    args.extend(strings(&[
        "-filter_hw_device",
        "gpu",
        "-f",
        "rawvideo",
        "-pix_fmt",
        format.pixel_format(),
    ]));
    args.extend([
        "-s".to_owned(),
        format!("{}x{}", format.width, format.height),
        "-r".to_owned(),
        format.fps.to_string(),
    ]);
    args.extend(strings(format.color_tags()));
    args.extend(strings(&["-i", "pipe:0", "-vf"]));
    args.push(format!("format={surface_format},hwupload"));
    args.push("-c:v".to_owned());
    args.push(format!("{codec}_{api}"));
    args.extend([
        "-bf".to_owned(),
        "0".to_owned(),
        "-g".to_owned(),
        format.keyframe_interval_frames.to_string(),
        "-async_depth".to_owned(),
        async_depth.to_string(),
        "-b:v".to_owned(),
        format.bitrate_bps.to_string(),
    ]);
    // Разделитель кадров в потоке: по нему граница видна на кадр раньше. У Vulkan-кодера HEVC такого ключа нет.
    if matches!(encoder, VideoEncoderChoice::Vaapi { .. }) {
        args.extend(strings(&["-aud", "1"]));
    }
    args.extend(strings(&[
        "-fps_mode",
        "passthrough",
        "-flush_packets",
        "1",
        "-f",
        codec,
        "pipe:1",
    ]));
    args
}

/// Команда сжатия звука: PCM 16 бит из stdin, AAC в кадрах ADTS в stdout.
pub(super) fn audio_args(sample_rate_hz: u32, channel_count: u16, bitrate_bps: u32) -> Vec<String> {
    let mut args = strings(COMMON_ARGS);
    // Без разведки входа и буферов демультиплексора пакеты выходят по мере подачи звука.
    args.extend(strings(&[
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-fflags",
        "nobuffer",
        "-f",
        "s16le",
    ]));
    args.extend([
        "-ar".to_owned(),
        sample_rate_hz.to_string(),
        "-ch_layout".to_owned(),
        format!("{channel_count}c"),
        "-i".to_owned(),
        "pipe:0".to_owned(),
        "-c:a".to_owned(),
        "aac".to_owned(),
        "-b:a".to_owned(),
        bitrate_bps.to_string(),
    ]);
    args.extend(strings(&["-flush_packets", "1", "-f", "adts", "pipe:1"]));
    args
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}
