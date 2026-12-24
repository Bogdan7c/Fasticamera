//! Картинка кодера в 16 бит на канал и её цвет.

use render_loop::vulkan_backend::SumPixelFormat;
use serde::Serialize;
use video_contract::VideoColorProfile;

/// Байт на пиксель в картинке кодера (8- и 10-битные форматы).
const SOURCE_BYTES_PER_PIXEL: usize = 4;
/// Наибольший код 10-битного канала.
const TEN_BIT_MAX: u32 = 1023;
/// Наибольший код 16-битного канала.
const SIXTEEN_BIT_MAX: u32 = 65535;

/// Растягивает 10-битный код на всю 16-битную шкалу с округлением; обратно восстанавливается точно.
fn widen_ten(code: u32) -> u16 {
    u16::try_from((code * SIXTEEN_BIT_MAX + TEN_BIT_MAX / 2) / TEN_BIT_MAX).unwrap_or(u16::MAX)
}

/// 8-битный код: ×257 переводит 255 ровно в 65535.
fn widen_eight(code: u8) -> u16 {
    u16::from(code) * 257
}

/// Каналы R, G, B одного пикселя; `None` — формат незнаком.
fn rgb16_of(format: SumPixelFormat, pixel: [u8; 4]) -> Option<[u16; 3]> {
    let word = u32::from_le_bytes(pixel);
    let ten = |shift: u32| widen_ten((word >> shift) & TEN_BIT_MAX);
    let [first, second, third, _alpha] = pixel;
    match format {
        SumPixelFormat::Rgba8 => Some([first, second, third].map(widen_eight)),
        SumPixelFormat::Bgra8 => Some([third, second, first].map(widen_eight)),
        SumPixelFormat::A2B10G10R10 => Some([ten(0), ten(10), ten(20)]),
        SumPixelFormat::A2R10G10B10 => Some([ten(20), ten(10), ten(0)]),
        SumPixelFormat::Other(_) => None,
    }
}

/// RGB по 16 бит big-endian (порядок байтов PNG) из байтов картинки кодера; `None` — формат незнаком или длина не
/// кратна пикселю. Альфа отбрасывается: она есть в сыром дампе.
pub(super) fn to_rgb16_be(format: SumPixelFormat, bytes: &[u8]) -> Option<Vec<u8>> {
    let (pixels, rest) = bytes.as_chunks::<SOURCE_BYTES_PER_PIXEL>();
    if !rest.is_empty() {
        return None;
    }
    if matches!(format, SumPixelFormat::Other(_)) {
        return None;
    }
    let mut rgb = Vec::with_capacity(pixels.len() * 6);
    for pixel in pixels {
        for channel in rgb16_of(format, *pixel)? {
            rgb.extend_from_slice(&channel.to_be_bytes());
        }
    }
    Some(rgb)
}

/// Цвет картинки, как он назван в `frames.jsonl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct FrameColor {
    /// Профиль записи из заголовка журнала прогона.
    pub recording_profile: VideoColorProfile,
    /// Основные цвета самих пикселей.
    pub primaries: &'static str,
    /// Кривая передачи пикселей.
    pub transfer: &'static str,
}

impl FrameColor {
    /// Цвет кадра по профилю записи и пространству экрана. Правило то же, что у цепочки видео рендера
    /// (`video_color_view`): SDR считается в пространстве экрана с кривой sRGB, остальные профили — в своих.
    /// `None` — для SDR пространство экрана незнакомо.
    pub(super) fn of(profile: VideoColorProfile, screen_space: Option<&str>) -> Option<Self> {
        let (primaries, transfer) = match profile {
            VideoColorProfile::Sdr8Rec709 => match screen_space? {
                "srgb" => ("bt709", "srgb"),
                "display_p3" => ("display_p3", "srgb"),
                _ => return None,
            },
            VideoColorProfile::Hdr10Hlg => ("bt2020", "hlg"),
            VideoColorProfile::Hdr10Pq => ("bt2020", "pq"),
            VideoColorProfile::LogAcescct => ("aces_ap1", "acescct"),
        };
        Some(Self {
            recording_profile: profile,
            primaries,
            transfer,
        })
    }

    /// Тело чанка cICP (ITU-T H.273: первичные, передача, матрица 0 = RGB, полный диапазон). `None` — у цвета нет
    /// кодов H.273 (ACEScct на AP1): лучше без метки, чем с чужой.
    pub(super) fn cicp(&self) -> Option<[u8; 4]> {
        let primaries = match self.primaries {
            "bt709" => 1,
            "bt2020" => 9,
            "display_p3" => 12,
            _ => return None,
        };
        let transfer = match self.transfer {
            "srgb" => 13,
            "pq" => 16,
            "hlg" => 18,
            _ => return None,
        };
        Some([primaries, transfer, 0, 1])
    }
}

#[cfg(test)]
#[path = "picture_tests.rs"]
mod tests;
