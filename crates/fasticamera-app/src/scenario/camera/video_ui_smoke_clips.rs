//! Ожидания к файлам, которые записал сценарий `video`: что ДОЛЖНО лежать в каждом ролике по плану записи.
//!
//! Сценарий не знает содержимого файла, он знает план: какую плашку формата показывал экран, какой цвет, звук и
//! муксер стояли в живых настройках в момент нажатия `Record`. Эти ожидания уходят в отчёт по одному на ролик, а
//! `scripts/smoke_checks_video_ui.py` после прогона сверяет их с тем, что `ffprobe` нашёл в скачанном файле.
//! Без этого проверка «файл валиден» не отличала бы `.mov` с `pcm_s24le` от `.mp4` с `aac`.

use serde::Serialize;
use settings_contract::VideoSettings;
use video_contract::{AudioFormat, PcmBitDepth, VideoCodec, VideoColorProfile};

use super::video_ui_smoke_view::PillView;

/// Контейнер файла по плану: `.mp4` (AAC) или `.mov` (WAV/LPCM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerKind {
    Mp4,
    Mov,
}

/// Передаточная характеристика, которую обязан объявить файл.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferExpectation {
    /// `SDR`: `bt709` (или не заявлена, но не HDR).
    Sdr,
    /// `HLG`: `arib-std-b67`.
    Hlg,
    /// `PQ`: `smpte2084`.
    Pq,
    /// `LOG ACEScct`: никакого HDR-тега быть не должно (ни `arib-std-b67`, ни `smpte2084`).
    NoHdrTag,
}

/// Что обязан содержать один записанный файл.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClipExpectation {
    /// Шаг сценария, который записал этот ролик.
    pub step: &'static str,
    pub container: ContainerKind,
    /// `hevc` или `h264` (`ffprobe codec_name`).
    pub video_codec: &'static str,
    /// `yuv420p` (8 бит) или `yuv420p10le` (10 бит).
    pub pix_fmt: &'static str,
    pub transfer: TransferExpectation,
    /// Размер кадра по плану (альбомный; поворот лежит в метаданных контейнера).
    pub width: u32,
    pub height: u32,
    /// Частота кадров ФАЙЛА по плану (фронталка 30 в 60-файле даёт 60: кадры дублируются).
    pub fps: u32,
    /// Потолок частоты файла, если план его задаёт (`Dual-Cam`: не больше 30).
    pub max_fps: Option<u32>,
    /// `aac`, `pcm_s24le` или `pcm_s16le` (`ffprobe codec_name` аудиодорожки).
    pub audio_codec: &'static str,
}

/// Ролик, записанный шагом: адрес в `MediaStore` и его ожидания.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClipRecord {
    pub uri: String,
    pub expect: ClipExpectation,
}

/// Кодек файла: `H.264` при `HDR/LOG` недопустим уже на уровне плана (спека получает `HEVC 10-bit`).
fn video_codec_of(settings: &VideoSettings) -> &'static str {
    match (settings.codec, settings.color) {
        (VideoCodec::H264, VideoColorProfile::Sdr8Rec709) => "h264",
        (VideoCodec::H264, _) | (VideoCodec::Hevc, _) => "hevc",
    }
}

fn transfer_of(color: VideoColorProfile) -> TransferExpectation {
    match color {
        VideoColorProfile::Sdr8Rec709 => TransferExpectation::Sdr,
        VideoColorProfile::Hdr10Hlg => TransferExpectation::Hlg,
        VideoColorProfile::Hdr10Pq => TransferExpectation::Pq,
        VideoColorProfile::LogAcescct => TransferExpectation::NoHdrTag,
    }
}

/// Ожидания к ролику по живым настройкам видео и плашке формата на момент нажатия `Record`.
///
/// `max_fps` задаёт потолок частоты файла (для `Dual-Cam`), `None` — потолка нет.
pub fn expectation_of(
    step: &'static str,
    settings: &VideoSettings,
    pill: &PillView,
    max_fps: Option<u32>,
) -> ClipExpectation {
    let (width, height) = pill.effective_resolution.dimensions();
    let (container, audio_codec) = match settings.audio.format {
        AudioFormat::Aac { .. } => (ContainerKind::Mp4, "aac"),
        AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        } => (ContainerKind::Mov, "pcm_s24le"),
        AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits16,
        } => (ContainerKind::Mov, "pcm_s16le"),
    };
    ClipExpectation {
        step,
        container,
        video_codec: video_codec_of(settings),
        pix_fmt: if settings.color == VideoColorProfile::Sdr8Rec709 {
            "yuv420p"
        } else {
            "yuv420p10le"
        },
        transfer: transfer_of(settings.color),
        width,
        height,
        fps: pill.effective_fps.as_u32(),
        max_fps,
        audio_codec,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use video_contract::{AacBitrateKbps, VideoFps, VideoResolution};

    fn pill(resolution: VideoResolution, fps: VideoFps) -> PillView {
        PillView {
            format_label: String::new(),
            effective_resolution: resolution,
            effective_fps: fps,
            fps_clamped_from: None,
            color_tag: None,
            view_assist_active: false,
        }
    }

    #[test]
    fn sdr_aac_plan_expects_an_8_bit_mp4_with_aac() {
        let mut settings = VideoSettings::default();
        settings.audio.format = AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps256,
        };
        let expect = expectation_of(
            "record",
            &settings,
            &pill(VideoResolution::Uhd4K, VideoFps::Fps60),
            None,
        );
        assert_eq!(expect.container, ContainerKind::Mp4);
        assert_eq!(
            (expect.video_codec, expect.pix_fmt, expect.audio_codec),
            ("hevc", "yuv420p", "aac")
        );
        assert_eq!((expect.width, expect.height, expect.fps), (3840, 2160, 60));
        assert_eq!(expect.transfer, TransferExpectation::Sdr);
    }

    #[test]
    fn log_wav24_plan_expects_a_10_bit_mov_with_pcm_and_no_hdr_tag() {
        let mut settings = VideoSettings {
            color: VideoColorProfile::LogAcescct,
            ..VideoSettings::default()
        };
        settings.audio.format = AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        };
        let expect = expectation_of("log", &settings, &pill(VideoResolution::Uhd4K, VideoFps::Fps60), None);
        assert_eq!(expect.container, ContainerKind::Mov);
        assert_eq!((expect.pix_fmt, expect.audio_codec), ("yuv420p10le", "pcm_s24le"));
        assert_eq!(expect.transfer, TransferExpectation::NoHdrTag);
    }

    #[test]
    fn h264_is_blocked_under_hdr_and_log_at_plan_level() {
        let mut settings = VideoSettings {
            codec: VideoCodec::H264,
            color: VideoColorProfile::Hdr10Hlg,
            ..VideoSettings::default()
        };
        let hdr = expectation_of("hdr", &settings, &pill(VideoResolution::P1080, VideoFps::Fps30), None);
        assert_eq!(
            hdr.video_codec, "hevc",
            "H.264 при HDR недопустим: план получает HEVC 10-bit"
        );
        assert_eq!(hdr.transfer, TransferExpectation::Hlg);
        settings.color = VideoColorProfile::Sdr8Rec709;
        let sdr = expectation_of("sdr", &settings, &pill(VideoResolution::P1080, VideoFps::Fps30), None);
        assert_eq!(sdr.video_codec, "h264");
    }

    #[test]
    fn wav16_and_the_pq_and_dual_cam_ceiling_are_carried_into_the_expectation() {
        let mut settings = VideoSettings {
            color: VideoColorProfile::Hdr10Pq,
            ..VideoSettings::default()
        };
        settings.audio.format = AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits16,
        };
        let expect = expectation_of(
            "pq",
            &settings,
            &pill(VideoResolution::Uhd4K, VideoFps::Fps30),
            Some(30),
        );
        assert_eq!(expect.audio_codec, "pcm_s16le");
        assert_eq!(expect.transfer, TransferExpectation::Pq);
        assert_eq!(expect.max_fps, Some(30));
    }
}
