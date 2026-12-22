//! Фото во время записи, которое ждёт полный кадр цепочки (блок P2 сессии video 11a).
//!
//! Прямой шаг с половинным превью не пишет полноразмерную картинку цепочки, а фото снимается именно из неё (в размере
//! файла). Поэтому запрос фото при устаревшей полной картинке не отвергается и не берёт старый кадр, а ЗАКАЗЫВАЕТ
//! полный кадр: пока запрос лежит здесь, следующий шаг видео идёт с переносом (`FullFrameNeed::Photo`) и пишет
//! полную картинку. Когда такой шаг записан (растёт `full_serial`), фото стартует из этой картинки на ближайшем
//! пробуждении потока рендера. Срок ответа — прежний ([`VIDEO_STILL_REPLY_DEADLINE`]), отсчёт от создания запроса.
//!
//! Чистое решение без GPU: что делать с запросом на входе и на каждом пробуждении.

use std::time::{Duration, Instant};

use isp_vulkan::video::VideoPreviewScale;

use crate::viewfinder::VideoStillRequest;
use crate::vulkan_backend::camera::pipelines::video_chain::pictures::{DisplayPicture, LivePictures};

/// Что делать с только что пришедшим запросом фото.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StillIntake {
    /// Фото снимается сразу (полная картинка свежа, превью полное или цепочки нет: прежнее поведение).
    StartNow,
    /// Нужно заказать полный кадр; `full_serial_at_request` — сколько полных кадров было записано к моменту заказа.
    WaitForFullFrame { full_serial_at_request: u64 },
}

/// Решает судьбу нового запроса по размеру превью и состоянию картинок цепочки.
pub(in crate::vulkan_backend::camera) fn intake(
    preview: Option<VideoPreviewScale>,
    pictures: Option<LivePictures>,
) -> StillIntake {
    match (preview, pictures) {
        // Последний шаг записал только превью: полная картинка отстаёт (или её не было), её надо заказать. Пока кадров
        // не было вовсе (`display` ещё `FullOutput`), заказывать нечего: прежний отказ «живой кадр ещё не готов».
        (Some(VideoPreviewScale::Half), Some(live)) if live.display == DisplayPicture::HalfPreview => {
            StillIntake::WaitForFullFrame {
                full_serial_at_request: live.full_serial,
            }
        }
        _ => StillIntake::StartNow,
    }
}

/// Запрос фото, ждущий полного кадра.
pub(in crate::vulkan_backend::camera) struct PendingStill {
    request: VideoStillRequest,
    full_serial_at_request: u64,
}

/// Что делать с ждущим запросом на очередном пробуждении.
pub(in crate::vulkan_backend::camera) enum PendingStillStep {
    /// Полный кадр ещё не записан, срок не вышел.
    KeepWaiting(PendingStill),
    /// Полный кадр записан после заказа: снимать фото.
    Start(VideoStillRequest),
    /// Ждать больше нельзя: запрос получает отказ с причиной.
    Refuse { request: VideoStillRequest, reason: String },
}

impl PendingStill {
    pub(in crate::vulkan_backend::camera) fn new(request: VideoStillRequest, full_serial_at_request: u64) -> Self {
        Self {
            request,
            full_serial_at_request,
        }
    }

    /// Забирает запрос (отмена ожидания).
    pub(in crate::vulkan_backend::camera) fn into_request(self) -> VideoStillRequest {
        self.request
    }

    /// Двигает ожидание: `pictures` — состояние картинок цепочки сейчас (`None` — цепочки нет).
    pub(in crate::vulkan_backend::camera) fn advance(
        self,
        pictures: Option<LivePictures>,
        now: Instant,
        deadline: Duration,
    ) -> PendingStillStep {
        let Some(live) = pictures else {
            return PendingStillStep::Refuse {
                request: self.request,
                reason: "видеоцепочка снята, пока фото ждало полного кадра".to_owned(),
            };
        };
        if live.full_serial > self.full_serial_at_request {
            return PendingStillStep::Start(self.request);
        }
        let waited = now.saturating_duration_since(self.request.requested_at());
        if waited >= deadline {
            let reason = format!(
                "видеофото не получило полного кадра цепочки за {} мс при сроке {} мс (шаги видео не идут)",
                waited.as_millis(),
                deadline.as_millis()
            );
            return PendingStillStep::Refuse {
                request: self.request,
                reason,
            };
        }
        PendingStillStep::KeepWaiting(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewfinder::{StillResponder, VideoStillFormat};
    use crate::vulkan_backend::camera::pipelines::video_chain::pictures::FullPicture;

    fn live(full: FullPicture, full_serial: u64) -> LivePictures {
        LivePictures {
            display: DisplayPicture::HalfPreview,
            full,
            full_serial,
            frame: None,
        }
    }

    fn request(age: Duration) -> VideoStillRequest {
        let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
        VideoStillRequest::new(VideoStillFormat::Jpeg, StillResponder::new(sender), Instant::now()).aged_by(age)
    }

    #[test]
    fn a_stale_full_picture_with_half_preview_makes_the_photo_order_a_full_frame() {
        for full in [FullPicture::Stale, FullPicture::Never] {
            assert_eq!(
                intake(Some(VideoPreviewScale::Half), Some(live(full, 7))),
                StillIntake::WaitForFullFrame {
                    full_serial_at_request: 7
                },
                "{full:?}"
            );
        }
    }

    #[test]
    fn a_fresh_full_picture_or_a_full_preview_or_no_chain_or_no_frame_yet_starts_the_photo_at_once() {
        let fresh = LivePictures {
            display: DisplayPicture::FullOutput,
            full: FullPicture::Latest,
            full_serial: 3,
            frame: None,
        };
        assert_eq!(
            intake(Some(VideoPreviewScale::Half), Some(fresh)),
            StillIntake::StartNow
        );
        assert_eq!(
            intake(Some(VideoPreviewScale::Full), Some(live(FullPicture::Never, 0))),
            StillIntake::StartNow
        );
        assert_eq!(intake(None, None), StillIntake::StartNow);
        // Кадров ещё не было: заказывать нечего, запрос получит прежний отказ «живой кадр ещё не готов».
        let no_frame_yet = LivePictures {
            display: DisplayPicture::FullOutput,
            full: FullPicture::Never,
            full_serial: 0,
            frame: None,
        };
        assert_eq!(
            intake(Some(VideoPreviewScale::Half), Some(no_frame_yet)),
            StillIntake::StartNow
        );
    }

    #[test]
    fn the_photo_starts_only_after_a_full_frame_written_after_the_order() {
        let pending = PendingStill::new(request(Duration::ZERO), 5);
        let pending = match pending.advance(
            Some(live(FullPicture::Stale, 5)),
            Instant::now(),
            Duration::from_secs(3),
        ) {
            PendingStillStep::KeepWaiting(pending) => pending,
            _ => panic!("полного кадра после заказа ещё нет: ждать"),
        };
        match pending.advance(
            Some(live(FullPicture::Stale, 6)),
            Instant::now(),
            Duration::from_secs(3),
        ) {
            PendingStillStep::Start(_) => {}
            _ => panic!("полный кадр записан после заказа: снимать"),
        }
    }

    #[test]
    fn an_overdue_or_orphaned_order_is_refused_with_a_reason() {
        let overdue = PendingStill::new(request(Duration::from_secs(4)), 5);
        match overdue.advance(
            Some(live(FullPicture::Stale, 5)),
            Instant::now(),
            Duration::from_secs(3),
        ) {
            PendingStillStep::Refuse { reason, .. } => assert!(reason.contains("полного кадра"), "{reason}"),
            _ => panic!("срок вышел: отказ"),
        }
        let orphaned = PendingStill::new(request(Duration::ZERO), 5);
        match orphaned.advance(None, Instant::now(), Duration::from_secs(3)) {
            PendingStillStep::Refuse { reason, .. } => assert!(reason.contains("снята"), "{reason}"),
            _ => panic!("цепочки нет: отказ"),
        }
    }
}
