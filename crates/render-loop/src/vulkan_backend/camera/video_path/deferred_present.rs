//! Очередь показов картинок кодера, ждущих завершения своего шага на GPU.
//!
//! # Зачем
//! Окно кодера (`MediaCodec` input `Surface`) подключается загрузчиком Vulkan как `NATIVE_WINDOW_API_EGL`.
//! Для такого соединения `BufferQueueProducer::queueBuffer` ждёт (`waitForever`, «Throttling EGL Production»)
//! fence ПРЕДЫДУЩЕЙ поставленной в очередь картинки: показ шага N не возвращается, пока GPU не закончил шаг N-1.
//! Если показывать сразу после сабмита, поток рендера простаивает ~12-25 мс на каждом втором шаге и не записывает
//! следующий шаг, пока GPU работает над предыдущим: CPU и GPU идут не параллельно, а по очереди (4K60 давал
//! 37-43 к/с вместо 60). Показ шага, уже завершённого на GPU, не ждёт ничего.
//!
//! # Что откладывается
//! Только сам вызов `vkQueuePresentKHR`. Всё остальное (учёт кормления кодера, метка `present_id`, события пробы)
//! выполняется в момент сабмита, как и раньше: правила `EncoderFeed` читают итог постановки предыдущего кадра
//! при планировании следующего. Спецификация Vulkan разрешает показывать полученную картинку в любое время после
//! сабмита, который сигналит её семафор; метка времени кадра задаётся полем `desired_present_time` (метка сенсора),
//! а не моментом вызова.
//!
//! # Порядок
//! Показы идут строго в порядке отправки шагов: очередь `FIFO`, головной элемент ждёт своего шага, остальные - его.
//! Fence шага сигналит только после всех более ранних сабмитов (одна очередь), поэтому ожидание головы не задерживает
//! показ лишний раз.
//!
//! Чистая логика без GPU: готовность шага приходит замыканием (тесты подставляют своё).

use std::collections::VecDeque;
use std::time::Instant;

use gpu_vulkan::video_encoder_target::AcquiredEncoderImage;

use crate::vulkan_backend::camera::journal::encoder::SubmitFacts;

/// Картинка кодера, записанная в сабмит шага `step_index`, которую осталось показать.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct DeferredPresent {
    /// Номер шага в кольце шагов, чей сабмит пишет эту картинку.
    pub step_index: usize,
    /// Полученная картинка и её семафоры.
    pub acquired: AcquiredEncoderImage,
    /// Номер показа (`VkPresentTimesInfoGOOGLE::presentID`).
    pub present_id: u32,
    /// Метка кадра в файле.
    pub pts_ns: i64,
    /// Порядковый номер кадра камеры (для событий об ошибке показа).
    pub sequence: Option<u64>,
    /// Когда кадр камеры пришёл в хаб потока (измеритель «от прихода до показа кодеру»); `None` — копия без кадра камеры.
    pub arrived_at: Option<Instant>,
    /// Ключ подачи для журнала: считан в момент постановки (ДО того, как `commit` двинул правила кормления), и в
    /// момент показа его уже не восстановить (дубль и заполнитель называют кадр по последнему записанному).
    pub submit: SubmitFacts,
}

/// Очередь отложенных показов (порядок = порядок отправки шагов).
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct DeferredPresents {
    queue: VecDeque<DeferredPresent>,
}

impl DeferredPresents {
    /// Ставит показ в конец очереди.
    pub(in crate::vulkan_backend::camera) fn push(&mut self, present: DeferredPresent) {
        self.queue.push_back(present);
    }

    /// Снимает головной показ, если его шаг завершён на GPU. Останавливается на первом незавершённом шаге: показы
    /// не обгоняют друг друга. `is_step_done(step_index)` отвечает без ожидания.
    pub(in crate::vulkan_backend::camera) fn pop_ready(
        &mut self,
        mut is_step_done: impl FnMut(usize) -> bool,
    ) -> Option<DeferredPresent> {
        let head = self.queue.front()?;
        if !is_step_done(head.step_index) {
            return None;
        }
        self.queue.pop_front()
    }

    /// Снимает головной показ без проверки готовности: GPU известно простаивает, либо показы отбрасываются.
    pub(in crate::vulkan_backend::camera) fn pop_any(&mut self) -> Option<DeferredPresent> {
        self.queue.pop_front()
    }

    /// Сколько показов ждёт своих шагов.
    pub(in crate::vulkan_backend::camera) fn len(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    fn present(step_index: usize, present_id: u32) -> DeferredPresent {
        DeferredPresent {
            step_index,
            acquired: AcquiredEncoderImage {
                image_index: present_id,
                frame_slot: step_index,
                acquire_semaphore: ash::vk::Semaphore::from_raw(0),
                render_finished_semaphore: ash::vk::Semaphore::from_raw(0),
            },
            present_id,
            pts_ns: i64::from(present_id) * 16_666_667,
            sequence: Some(u64::from(present_id)),
            arrived_at: None,
            submit: SubmitFacts {
                kind: frame_journal::record::EncoderSubmitKind::Live,
                seq: Some(u64::from(present_id)),
                sensor_ns: i64::from(present_id) * 16_666_667,
                pts_ns: i64::from(present_id) * 16_666_667,
            },
        }
    }

    #[test]
    fn nothing_is_released_until_the_head_step_finished() {
        let mut queue = DeferredPresents::default();
        queue.push(present(0, 1));
        queue.push(present(1, 2));
        // Шаг 1 уже готов, но голова (шаг 0) ещё работает: показ 2 не обгоняет показ 1.
        assert!(queue.pop_ready(|step| step == 1).is_none());
        assert_eq!(queue.len(), 2, "ничего не показано и ничего не потеряно");
    }

    #[test]
    fn finished_steps_are_released_in_submission_order() {
        let mut queue = DeferredPresents::default();
        queue.push(present(0, 1));
        queue.push(present(1, 2));
        queue.push(present(2, 3));
        let mut released = Vec::new();
        // Шаги 0 и 1 завершены, шаг 2 ещё нет.
        while let Some(ready) = queue.pop_ready(|step| step < 2) {
            released.push(ready.present_id);
        }
        assert_eq!(released, [1, 2]);
        assert_eq!(queue.len(), 1, "показ незавершённого шага остался в очереди");
    }

    #[test]
    fn pop_any_ignores_readiness_and_keeps_order() {
        let mut queue = DeferredPresents::default();
        queue.push(present(2, 7));
        queue.push(present(0, 8));
        assert_eq!(queue.pop_any().map(|p| p.present_id), Some(7));
        assert_eq!(queue.pop_any().map(|p| p.present_id), Some(8));
        assert!(queue.pop_any().is_none());
    }
}
