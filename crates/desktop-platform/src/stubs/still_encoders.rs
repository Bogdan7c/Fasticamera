//! Кодеры снимка на ПК: HEIF недоступен до `sim-12`, JPEG настоящий ([`crate::still::jpeg`]).
//!
//! Выбранный HEIF снимок не срывает: кодер говорит службе «недоступен», она пишет JPEG, а на доске
//! пометок появляется строка об этом (решение владельца, sim-08).

use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind};
use shell_contract::still_media::{
    EncodeError, HeifAvailability, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, PendingMedia,
};

use crate::run_journal::{RunJournal, StubOutcome, StubService};
pub use crate::still::jpeg::DesktopJpegCompressor;

/// Причина отказа кодера HEIF.
pub const HEIF_UNAVAILABLE_REASON: &str = "кодер HEIF недоступен на ПК (sim-12)";
/// Ключ пометки о замене формата.
pub const HEIF_NOTICE_KEY: &str = "still.heif";
/// Текст пометки о замене формата.
pub const HEIF_NOTICE_TEXT: &str = "HEIF на ПК — sim-12, снимок сохранён в JPEG";

/// `HeifEncoderService` настольной сборки: кодера нет, снимок уходит в JPEG.
pub struct DesktopHeifEncoder {
    journal: RunJournal,
    notices: Option<NoticeBoard>,
}

impl DesktopHeifEncoder {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal, notices: None }
    }

    /// Доска пометок источника: без неё замена формата видна только в журнале прогона.
    #[must_use]
    pub fn with_notices(mut self, notices: NoticeBoard) -> Self {
        self.notices = Some(notices);
        self
    }
}

impl HeifEncoderService for DesktopHeifEncoder {
    fn availability(&self) -> HeifAvailability {
        self.journal.record(
            StubService::HeifEncoder,
            "availability",
            HEIF_NOTICE_TEXT,
            StubOutcome::Unsupported,
        );
        if let Some(notices) = &self.notices {
            notices.raise(Notice {
                key: NoticeKey::new(HEIF_NOTICE_KEY),
                kind: NoticeKind::NotFulfilled,
                text: HEIF_NOTICE_TEXT.to_owned(),
            });
        }
        HeifAvailability::Unavailable
    }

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
