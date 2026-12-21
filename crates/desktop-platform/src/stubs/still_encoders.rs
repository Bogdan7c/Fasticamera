//! Кодеры снимка: HEIF и JPEG платформой на ПК недоступны до `sim-12`.

use shell_contract::still_media::{
    EncodeError, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, JpegCompressor, PendingMedia,
};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Причина отказа кодера HEIF.
pub const HEIF_UNAVAILABLE_REASON: &str = "кодер HEIF недоступен на ПК (sim-12)";
/// Причина отказа сжатия JPEG.
pub const JPEG_UNAVAILABLE_REASON: &str = "сжатие JPEG платформой недоступно на ПК (sim-12)";

/// Заглушка `HeifEncoderService`: `open` отвечает ошибкой кодера с причиной.
pub struct DesktopHeifEncoder {
    journal: RunJournal,
}

impl DesktopHeifEncoder {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl HeifEncoderService for DesktopHeifEncoder {
    fn open(
        &self,
        target: &dyn PendingMedia,
        settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        let detail = format!("{}x{} в {}", settings.width, settings.height, target.uri());
        self.journal
            .record(StubService::HeifEncoder, "open", &detail, StubOutcome::Unsupported);
        Err(EncodeError::Platform(HEIF_UNAVAILABLE_REASON.to_owned()))
    }
}

/// Заглушка `JpegCompressor`.
pub struct DesktopJpegCompressor {
    journal: RunJournal,
}

impl DesktopJpegCompressor {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl JpegCompressor for DesktopJpegCompressor {
    fn compress(&self, _rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, EncodeError> {
        let detail = format!("{width}x{height}, качество {quality}");
        self.journal.record(
            StubService::JpegCompressor,
            "compress",
            &detail,
            StubOutcome::Unsupported,
        );
        Err(EncodeError::Platform(JPEG_UNAVAILABLE_REASON.to_owned()))
    }
}
