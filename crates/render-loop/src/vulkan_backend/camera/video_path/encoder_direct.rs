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
use super::FailedCopy;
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

/// Нарисована ли карточка `Dual-Cam` PiP поверх прямой записи (для учёта кадров с PiP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum CardOverlay {
    /// Кадр без карточки: один слой или фронталка ещё не готова.
    NotDrawn,
    /// Карточка записана в тот же командный буфер поверх кадра.
    Drawn,
}

/// Кадр, под который рисуется карточка (для учёта потери при сбое).
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct CardOverFrame {
    pub pts_ns: i64,
    pub sequence: u64,
    pub sensor_ns: i64,
}

/// Карточку поверх прямой записи не записать: кодер помечен сбойным, копии в этом шаге не будет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct CardOverFailed;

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
        // Картинка обычно получена заранее (`reserve_image`). Но между резервом и записью шага её может забрать
        // заполнитель перехода: он идёт отдельным сабмитом на полосе того же слота и потребляет её семафор acquire.
        // Тогда берём новую без ожидания, как делал бы `record_copy` на пути с переносом (полоса свободна, семафор
        // потреблён в сабмите заполнителя); свободной картинки нет — путь с переносом, он честно посчитает `Busy`.
        if !self.acquire_into_reserve(lane) {
            return DirectWriteTarget::Unavailable(ThroughChainReason::NoReservedImage);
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

    /// Гарантирует, что в резерве полосы `lane` лежит картинка: уже полученная заранее остаётся, иначе делается
    /// неблокирующий acquire. `false` — свободной картинки нет (`Busy`) или acquire не удался (ошибка в журнале).
    fn acquire_into_reserve(&mut self, lane: usize) -> bool {
        if self.reserved_images.holds(lane) {
            return true;
        }
        match self.acquire_measured(lane) {
            Ok(gpu_vulkan::video_encoder_target::VideoEncoderAcquire::Ready(image)) => {
                self.reserved_images.hold(lane, image);
                true
            }
            Ok(gpu_vulkan::video_encoder_target::VideoEncoderAcquire::Busy) => false,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, lane, "acquire картинки кодера под прямую запись не удался");
                false
            }
        }
    }

    /// Берёт картинку под ДУБЛЬ кадра фронтальной камеры (полоса `lane`): получает её без ожидания, если заранее не
    /// получена, и отдаёт под прямую запись. `None` — второй картинки нет (все заняты, приёмник отказал): дубль в
    /// этом шаге не пишется и считается честным «кодер занят» ([`Self::pending_direct_duplicate`]). Флаг
    /// «шаг ждёт картинку» не трогается: дубль — необязательная копия, она не задерживает живые кадры.
    pub(in crate::vulkan_backend::camera) fn claim_duplicate_write_target(
        &mut self,
        lane: usize,
    ) -> Option<DirectWriteClaim> {
        if self.failed || !self.sink.supports_direct_write() {
            return None;
        }
        match self.claim_direct_write_target(lane) {
            DirectWriteTarget::Claimed(claim) => Some(claim),
            DirectWriteTarget::Unavailable(_) => None,
        }
    }

    /// Копия дубля для шага, где ISP записал кадр. Обещание дубля у правил кормления снимается СЕЙЧАС: дубль
    /// пишется вместе с кадром и «ждущим следующего живого кадра» не становится. Если дубль обещан, а картинки
    /// (`claim == None`) нет — счётчик «кодер занят» для дубля, обещание снято, GPU на него не тратится.
    pub(in crate::vulkan_backend::camera) fn pending_direct_duplicate(
        &mut self,
        claim: Option<DirectWriteClaim>,
        stats: &mut crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats,
    ) -> Option<PendingEncoderFrame> {
        let duplicate_pts_ns = self.feed.take_planned_duplicate()?;
        let Some(claim) = claim else {
            self.feed.commit(
                None,
                EncoderCopy::FrontDuplicate,
                duplicate_pts_ns,
                super::super::encoder_feed::CopyOutcome::Busy,
                0,
            );
            stats.video_probe_mut().note_feed_counters(self.feed.counters());
            return None;
        };
        Some(PendingEncoderFrame {
            acquired: claim.acquired,
            pts_ns: duplicate_pts_ns,
            copy: EncoderCopy::FrontDuplicate,
            frame: None,
            sequence: None,
            used_pip: false,
            arrived_at: None,
            acquire_wait_stage: DIRECT_WRITE_ACQUIRE_WAIT_STAGE,
        })
    }

    /// Рисует карточку PiP поверх кадра, который ISP только что записал в картинку `claim`.
    ///
    /// Ошибка записи переводит кодер в сбой, а приёмник помечает «испорченным» (как ошибка компоновки на пути с
    /// переносом): отключение дождётся простоя GPU. Копию шага вызывающий всё равно ставит в сабмит: ISP уже записал в
    /// картинку, и сабмит обязан дождаться её семафора acquire; показ же сбойный кодер отбрасывает, поэтому кадр без
    /// карточки в файл не попадает.
    pub(in crate::vulkan_backend::camera) fn record_card_over_direct_write(
        &mut self,
        command_buffer: vk::CommandBuffer,
        claim: &DirectWriteClaim,
        pip: gpu_vulkan::pip_compositor::PipLayerSource,
        pip_card: gpu_vulkan::pip_compositor::PipCardStyle,
        frame: CardOverFrame,
        stats: &mut crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats,
    ) -> Result<(), CardOverFailed> {
        match self
            .sink
            .record_pip_card_over(command_buffer, claim.acquired, pip, pip_card)
        {
            Ok(()) => Ok(()),
            Err(error) => {
                self.sink.mark_acquire_tainted();
                self.fail(
                    format!("ошибка карточки PiP поверх прямой записи: {error}"),
                    FailedCopy {
                        pts_ns: frame.pts_ns,
                        sequence: Some(frame.sequence),
                        sensor_ns: Some(frame.sensor_ns),
                    },
                    stats,
                );
                Err(CardOverFailed)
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
        overlay: CardOverlay,
    ) -> PendingEncoderFrame {
        PendingEncoderFrame {
            acquired: claim.acquired,
            pts_ns,
            copy: EncoderCopy::Primary,
            frame: Some(frame),
            sequence: Some(sequence),
            used_pip: overlay == CardOverlay::Drawn,
            arrived_at: Some(arrived_at),
            acquire_wait_stage: DIRECT_WRITE_ACQUIRE_WAIT_STAGE,
        }
    }
}

#[cfg(test)]
#[path = "encoder_direct_tests.rs"]
mod tests;
