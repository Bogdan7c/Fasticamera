//! Ожидаемый видеотрек, выписанный из спецификации плана (а не вычисленный продуктовым кодом):
//! проверка сразу двух глаз — кодера (`VideoRecorderSpec`) и видеопути рендера (`VideoArmSpec`).

use render_loop::viewfinder::VideoProbeColorMode;
use shell_contract::video_recorder::{VideoCodecKind, VideoRecorderColor};

use super::stand::RecordedClip;

/// Номинальный пик HDR10 PQ, нит: значение, с которым продукт открывает кодер (`DEFAULT_HDR_PEAK_NITS`).
pub const PQ_NOMINAL_PEAK_NITS: u16 = 1000;
/// Бит в килобите: таблицы битрейтов плана записаны в кбит/с, кодер получает бит/с.
const BITS_PER_KILOBIT: u32 = 1_000;

/// Цвет ролика в словах плана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    Sdr,
    Hlg,
    Pq,
    Log,
}

impl Color {
    fn recorder(self) -> VideoRecorderColor {
        match self {
            Self::Sdr => VideoRecorderColor::Sdr8Bt709,
            Self::Hlg => VideoRecorderColor::Hdr10Hlg,
            Self::Pq => VideoRecorderColor::Hdr10Pq {
                nominal_peak_nits: PQ_NOMINAL_PEAK_NITS,
            },
            Self::Log => VideoRecorderColor::LogAcescct,
        }
    }

    fn render(self) -> VideoProbeColorMode {
        match self {
            Self::Sdr => VideoProbeColorMode::Sdr8,
            Self::Hlg => VideoProbeColorMode::Hlg10,
            Self::Pq => VideoProbeColorMode::Pq10 {
                nominal_peak_nits: PQ_NOMINAL_PEAK_NITS,
            },
            Self::Log => VideoProbeColorMode::LogAcescct10,
        }
    }
}

/// Ожидаемый видеотрек ролика.
#[derive(Debug, Clone, Copy)]
pub struct Track {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodecKind,
    pub color: Color,
    /// Битрейт видео, кбит/с (как в таблицах плана).
    pub bitrate_kbps: u32,
}

/// 4K60 HEVC SDR со стандартным битрейтом: умолчание продукта, от которого тесты отсчитывают правки.
pub const DEFAULT_TRACK: Track = Track {
    width: 3840,
    height: 2160,
    fps: 60,
    codec: VideoCodecKind::Hevc,
    color: Color::Sdr,
    bitrate_kbps: 50_000,
};

/// Сверяет кодер и видеопуть с ожидаемым треком.
pub fn assert_track(clip: &RecordedClip, expected: Track) {
    let spec = &clip.spec;
    assert_eq!(
        (spec.width, spec.height),
        (expected.width, expected.height),
        "размер кодера"
    );
    assert_eq!(spec.fps, expected.fps, "частота файла у кодера");
    assert_eq!(spec.codec, expected.codec, "кодек кодера");
    assert_eq!(spec.color, expected.color.recorder(), "цвет кодера");
    assert_eq!(
        spec.bitrate_bps,
        expected.bitrate_kbps * BITS_PER_KILOBIT,
        "битрейт видео у кодера"
    );
    let armed = &clip.armed;
    assert_eq!(
        (armed.target_extent.width, armed.target_extent.height),
        (expected.width, expected.height),
        "размер видеопути рендера"
    );
    assert_eq!(armed.fps.as_u32(), expected.fps, "частота видеопути рендера");
    assert_eq!(armed.color_mode, expected.color.render(), "цвет видеопути рендера");
}
