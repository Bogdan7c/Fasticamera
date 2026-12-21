//! Настоящее сжатие JPEG на ПК под трейтом [`JpegCompressor`] (sim-08).
//!
//! Повторяет телефонный `Bitmap.compress`: вход RGBA8 sRGB, альфа отбрасывается, цветность 4:2:0,
//! внутри файла — профиль sRGB (APP2), Exif нет: его вставляет `photo-output`.

use jpeg_encoder::{ColorType, Encoder, EncodingError, SamplingFactor};

use android_shell::still_encode_input::prepare_jpeg_request;
use shell_contract::still_media::{EncodeError, JpegCompressor};

use super::srgb_icc::srgb_icc_profile;
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Цветность 4:2:0 при любом качестве, как у кодера Android (Skia). Умолчание библиотеки другое:
/// от качества 90 она не прореживает цвет, и файл ПК отличался бы от телефонного размером и краями.
const PHONE_CHROMA_SAMPLING: SamplingFactor = SamplingFactor::F_2_2;

/// Сжатие JPEG настольной сборки: чистый Rust вместо платформы телефона.
pub struct DesktopJpegCompressor {
    journal: RunJournal,
}

impl DesktopJpegCompressor {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl JpegCompressor for DesktopJpegCompressor {
    fn compress(&self, rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, EncodeError> {
        let result = encode_jpeg(rgba, width, height, quality);
        let detail = format!("{width}x{height}, качество {quality}");
        match &result {
            Ok(_) => self
                .journal
                .record(StubService::JpegCompressor, "compress", &detail, StubOutcome::Done),
            Err(error) => self.journal.record(
                StubService::JpegCompressor,
                "compress",
                &format!("{detail}: {error}"),
                StubOutcome::Failed,
            ),
        }
        result
    }
}

fn encode_jpeg(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, EncodeError> {
    // Те же проверки входа, что перед телефонным кодером: размеры, качество, длина буфера.
    prepare_jpeg_request(rgba.len(), width, height, quality)?;
    let (width, height) = (jpeg_side(width)?, jpeg_side(height)?);
    let mut jpeg = Vec::new();
    let mut encoder = Encoder::new(&mut jpeg, quality);
    encoder.set_sampling_factor(PHONE_CHROMA_SAMPLING);
    encoder.add_icc_profile(&srgb_icc_profile()).map_err(encoder_failure)?;
    encoder
        .encode(rgba, width, height, ColorType::Rgba)
        .map_err(encoder_failure)?;
    Ok(jpeg)
}

/// Сторона картинки в формате JPEG — 16 бит.
fn jpeg_side(side: u32) -> Result<u16, EncodeError> {
    u16::try_from(side).map_err(|_| EncodeError::InvalidInput(format!("сторона {side} больше предела JPEG 65535")))
}

fn encoder_failure(error: EncodingError) -> EncodeError {
    EncodeError::Platform(error.to_string())
}
