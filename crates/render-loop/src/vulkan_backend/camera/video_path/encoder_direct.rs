//! Прямая запись кадра файла в картинку кодера: захват картинки до ISP и сборка копии шага без прохода переноса.
//!
//! Дочерний модуль [`super`] (читает закрытые поля [`EncoderSession`]: приёмник, резервы картинок, состояние сбоя).
//!
//! # Жизненный цикл картинки
//! 1. До ISP шаг просит [`EncoderSession::claim_direct_write_target`]: картинка кодера, полученная заранее
//!    (`reserve_image`), ЗАБИРАЕТСЯ из резервов и превращается в [`EncoderDirectImage`] для хвоста ISP.
//! 2. ISP записал кадр успешно → [`EncoderSession::pending_direct_frame`] собирает копию шага. Сабмит, показ,
//!    отказ сабмита и закрытие кодера идут теми же путями, что у копий с переносом.
//! 3. ISP не записался → [`EncoderSession::return_unused_claim`] возвращает картинку в резервы: её семафор acquire
//!    всё ещё сигналит, и следующий шаг заберёт эту же картинку (ничего не теряется и не зависает).
//!
//! Семафор acquire ждёт стадия `COMPUTE_SHADER` ([`DIRECT_WRITE_ACQUIRE_WAIT_STAGE`]): картинку пишет compute, а не
//! цветовое вложение.

use ash::vk;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, EncoderDirectImage};

use super::super::encoder_feed::{EncoderCopy, FeedFrame};
use super::EncoderSession;
use super::PendingEncoderFrame;
use crate::path_timing::ThroughChainReason;

const LOG_TARGET: &str = "fasticamera::render::video_path";

/// Стадия ожидания семафора acquire для картинки, в которую пишет compute (хвост видео-ISP).
pub(in crate::vulkan_backend::camera) const DIRECT_WRITE_ACQUIRE_WAIT_STAGE: vk::PipelineStageFlags2 =
    vk::PipelineStageFlags2::COMPUTE_SHADER;

/// Картинка кодера, взятая под прямую запись ISP на время одного шага.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct DirectWriteClaim {
    lane: usize,
    acquired: AcquiredEncoderImage,
    image: EncoderDirectImage,
}

impl DirectWriteClaim {
    /// Картинка для записи хвостом ISP.
    pub(in crate::vulkan_backend::camera) fn image(&self) -> EncoderDirectImage {
        self.image
    }
}

/// Итог захвата картинки кодера под прямую запись.
#[derive(Debug)]
pub(in crate::vulkan_backend::camera) enum DirectWriteTarget {
    /// Картинка взята: ISP пишет в неё.
    Claimed(DirectWriteClaim),
    /// Прямой записи не будет: причина попадает в счётчик маршрутов.
    Unavailable(ThroughChainReason),
}

impl EncoderSession {
    /// Забирает заранее полученную картинку полосы `lane` под прямую запись. Резерв не трогается, если приёмник не
    /// умеет писать прямо, картинки нет (кадр потом пойдёт обычным путём и честно получит `Busy`) или приёмник
    /// отказался отдать её для записи.
    pub(in crate::vulkan_backend::camera) fn claim_direct_write_target(&mut self, lane: usize) -> DirectWriteTarget {
        if self.failed || !self.sink.supports_direct_write() {
            return DirectWriteTarget::Unavailable(ThroughChainReason::DirectWriteUnavailable);
        }
        let Some(acquired) = self.reserved_images.take(lane) else {
            return DirectWriteTarget::Unavailable(ThroughChainReason::NoReservedImage);
        };
        match self.sink.direct_write_image(acquired) {
            Ok(image) => DirectWriteTarget::Claimed(DirectWriteClaim { lane, acquired, image }),
            Err(error) => {
                // Картинка цела и не записана: возвращаем в резерв, шаг пойдёт переносом.
                tracing::warn!(target: LOG_TARGET, %error, lane, "картинка кодера не отдана под прямую запись: шаг пойдёт переносом");
                self.reserved_images.hold(lane, acquired);
                DirectWriteTarget::Unavailable(ThroughChainReason::DirectWriteUnavailable)
            }
        }
    }

    /// ISP не записал кадр: картинка возвращается в резервы нетронутой (семафор acquire не потреблён).
    pub(in crate::vulkan_backend::camera) fn return_unused_claim(&mut self, claim: DirectWriteClaim) {
        self.reserved_images.hold(claim.lane, claim.acquired);
    }

    /// Копия шага для кадра, который ISP уже записал в картинку `claim`. Метка, учёт и показ — как у копии с переносом;
    /// отличается только стадия ожидания семафора acquire.
    pub(in crate::vulkan_backend::camera) fn pending_direct_frame(
        &self,
        claim: DirectWriteClaim,
        frame: FeedFrame,
        pts_ns: i64,
        sequence: u64,
        arrived_at: std::time::Instant,
    ) -> PendingEncoderFrame {
        PendingEncoderFrame {
            acquired: claim.acquired,
            pts_ns,
            copy: EncoderCopy::Primary,
            frame: Some(frame),
            sequence: Some(sequence),
            used_pip: false,
            arrived_at: Some(arrived_at),
            acquire_wait_stage: DIRECT_WRITE_ACQUIRE_WAIT_STAGE,
        }
    }
}
