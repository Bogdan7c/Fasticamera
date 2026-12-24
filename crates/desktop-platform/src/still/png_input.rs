//! Вход программы `heif-enc`: PNG без потерь с профилем sRGB и блоком Exif — оба программа переносит в HEIC.

use std::borrow::Cow;
use std::io::Write;

use png::{BitDepth, ColorType, Compression, Encoder, EncodingError, Info};

use super::srgb_icc::srgb_icc_profile;

/// Пишет картинку RGBA8 (`width * height * 4` байт) как RGB8 PNG. Альфа снимка всегда непрозрачна и
/// отбрасывается, как у JPEG. `exif_tiff` — блок TIFF без заголовка `Exif\0\0` (ровно формат чанка `eXIf`).
pub(crate) fn write_png_input(
    target: impl Write,
    rgba: &[u8],
    width: u32,
    height: u32,
    exif_tiff: Option<&[u8]>,
) -> Result<(), EncodingError> {
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|pixel| &pixel[..3]).copied().collect();
    let mut info = Info::with_size(width, height);
    info.color_type = ColorType::Rgb;
    info.bit_depth = BitDepth::Eight;
    info.icc_profile = Some(Cow::Owned(srgb_icc_profile()));
    info.exif_metadata = exif_tiff.map(Cow::Borrowed);
    let mut encoder = Encoder::with_info(target, info)?;
    // Файл живёт доли секунды и читается только кодером: сжимать его сильно незачем.
    encoder.set_compression(Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgb)?;
    writer.finish()
}
