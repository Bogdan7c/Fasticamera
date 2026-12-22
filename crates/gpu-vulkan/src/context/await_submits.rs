//! Пошаговый режим (только ПК): отправка в очередь и показ дожидаются конца прямо в вызове (`sim-10`, E167).
//!
//! # Зачем
//! Приложение решает по опросам без ожидания: свободен ли слот шага, закончена ли проявка снимка, отдавать ли кадр
//! кодеру. Когда видеокарта отвечает «ещё нет», решение становится другим, а ответ зависит от загрузки ПК. Поэтому
//! в пошаговом режиме ответ готов всегда: сразу после отправки очередь пуста, и любой следующий опрос того же хода
//! отвечает одинаково в каждом прогоне.
//!
//! # Инварианты
//! * включается один раз на контекст и не выключается: половина прогона «с ожиданием», половина без — два разных
//!   поведения;
//! * ожидание ограничено `submit_wait_timeout`; отказ ожидания НЕ делает отправку неудачной (работа уже принята,
//!   объекты под ней уничтожать нельзя) — он пишется в журнал приложения, а дальше говорят обычные опросы;
//! * на телефоне модуля нет.

use std::sync::atomic::Ordering;

use ash::vk;

use super::GpuContext;
use crate::error::{GpuError, run_step};

impl GpuContext {
    /// Дальше каждая отправка в очередь и каждый показ возвращаются, только когда очередь закончила работу.
    ///
    /// Зовёт поток, ведомый водителем по шагам. Повторный вызов безвреден.
    pub fn await_every_submit(&self) {
        self.inner.await_submits.store(true, Ordering::Release);
    }

    /// Дожидаются ли отправки конца прямо в вызове.
    pub fn awaits_every_submit(&self) -> bool {
        self.inner.await_submits.load(Ordering::Acquire)
    }

    /// Если контекст в пошаговом режиме, ждёт всю уже отданную очереди работу. Вызывать под замком очереди.
    pub(super) fn await_submitted_work(&self, queue: vk::Queue) {
        if !self.awaits_every_submit() {
            return;
        }
        if let Err(error) = self.wait_queue_fence(queue) {
            tracing::error!(target: "fasticamera::gpu", %error, "пошаговый режим: GPU не ответил на отправленную работу");
        }
    }

    /// Пустая отправка с fence: его сигнал покрывает всё, что очередь приняла раньше.
    fn wait_queue_fence(&self, queue: vk::Queue) -> Result<(), GpuError> {
        let device = self.device();
        // SAFETY: устройство валидно, структура создания не ссылается на внешнюю память.
        let fence = run_step(
            unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) },
            "vkCreateFence(await_submits)",
        )?;
        // SAFETY: очередь заблокирована вызывающим; fence только что создан и несигнален.
        let submitted = run_step(
            unsafe { device.queue_submit2(queue, &[], fence) },
            "vkQueueSubmit2(await_submits)",
        );
        if let Err(error) = submitted {
            // SAFETY: отправка не принята — fence никто не держит.
            unsafe { device.destroy_fence(fence, None) };
            return Err(error);
        }
        let timeout_ns = u64::try_from(self.submit_wait_timeout().as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: fence принадлежит этому устройству и отправлен выше.
        let waited = unsafe { device.wait_for_fences(&[fence], true, timeout_ns) };
        match waited {
            Ok(()) => {
                // SAFETY: fence сигнален — очередь его больше не держит.
                unsafe { device.destroy_fence(fence, None) };
                Ok(())
            }
            // Очередь может держать fence дальше: уничтожать его нельзя, он остаётся (редкая авария стенда).
            Err(vk::Result::TIMEOUT) => Err(GpuError::Timeout {
                step: "vkWaitForFences(await_submits)",
            }),
            Err(result) => Err(GpuError::Vulkan {
                step: "vkWaitForFences(await_submits)",
                result,
            }),
        }
    }
}
