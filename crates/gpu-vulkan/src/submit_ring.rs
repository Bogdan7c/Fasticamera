//! [`SubmitRing`] — кольцо сабмитов БЕЗ swapchain: фиксированные слоты «командный буфер + fence».
//!
//! # Зачем
//! [`crate::frame_ring::FrameRing`] привязан к показу (семафоры картинки swapchain). Видеопуть (D1) отправляет по
//! сабмиту на КАЖДЫЙ кадр камеры независимо от тиков экрана: ему нужны свои слоты с постоянным номером (номер
//! слота индексирует ресурсы проходов — дескрипторы, метки времени), свой fence и произвольная синхронизация
//! (ожидание fence камеры, семафоры кодера, экспорт release-fence) через [`QueueSubmission`].
//!
//! # Инварианты
//! * Номер слота постоянен: вызывающий сам выбирает слот и отвечает за то, что ресурсы слота свободны, ТОЛЬКО
//!   после [`SubmitRing::is_slot_free`] / [`SubmitRing::wait_slot_free`].
//! * Fence слота сбрасывается только прямо перед сабмитом: незавершённая запись (ошибка) не оставляет
//!   несигнального fence, слот остаётся свободным ([`SubmitRing::abandon_recording`]).
//! * Отказ сабмита ПОСЛЕ сброса fence не вешает слот: по спецификации неудавшийся `vkQueueSubmit2` оставляет
//!   fence несигнальным и без привязки к очереди (иначе — `VK_ERROR_DEVICE_LOST`), и ничто его уже не сигналит.
//!   Слот помечается «fence несигнален, но свободен» ([`SubmitRing::failed_submits`]): он годится для новой записи и
//!   сабмита (сброс несигнального fence — допустимый no-op), а ожидания его fence пропускаются.
//! * Все ожидания ограничены сроком. Fence слота, сигналящий после сабмита k, по спецификации покрывает и все
//!   более ранние сабмиты очереди («all commands that occur earlier in submission order»).

use std::time::Duration;

use ash::vk;

use crate::context::GpuContext;
use crate::error::{GpuError, run_step};
use crate::frame_ring::timeout_nanos;
use crate::live_objects::{OwnedCommandPool, OwnedFence};
use crate::sync::{QueueSubmission, SubmittedWork};

/// Один слот кольца.
struct RingSlot {
    command_buffer: vk::CommandBuffer,
    fence: OwnedFence,
    /// Запись начата и ещё не отправлена/не брошена.
    recording: bool,
    /// Сабмит слота не принят после сброса fence: fence несигнален, но к очереди не привязан — слот свободен.
    fence_unsignaled_after_failed_submit: bool,
}

/// Кольцо сабмитов без swapchain (см. модуль).
pub struct SubmitRing {
    // Порядок полей: слоты (fence) освобождаются раньше пула с буферами.
    slots: Vec<RingSlot>,
    _command_pool: OwnedCommandPool,
    context: GpuContext,
    /// Сколько сабмитов не принято после сброса fence (за жизнь кольца).
    failed_submits: u64,
    /// Тестовый шов: следующий сабмит «не принимается очередью» (после сброса fence, как настоящий отказ).
    #[cfg(test)]
    inject_submit_failure: bool,
}

impl std::fmt::Debug for SubmitRing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "SubmitRing(слотов {})", self.slots.len())
    }
}

impl SubmitRing {
    /// Создаёт кольцо на `slot_count` слотов (> 0); fence слотов изначально сигнальны (слоты свободны).
    pub fn new(context: &GpuContext, slot_count: usize) -> Result<Self, GpuError> {
        if slot_count == 0 {
            return Err(GpuError::InvalidArgument {
                what: "в кольце сабмитов должен быть хотя бы один слот".to_owned(),
            });
        }
        let device = context.device();
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(context.queue_family_index())
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: устройство валидно; pool_info — живая локальная структура.
        let command_pool = OwnedCommandPool::from_raw(
            context,
            run_step(
                unsafe { device.create_command_pool(&pool_info, None) },
                "vkCreateCommandPool(кольцо сабмитов)",
            )?,
        );
        let allocate_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool.handle())
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(u32::try_from(slot_count).map_err(|_| GpuError::InvalidArgument {
                what: "число слотов кольца сабмитов не помещается в u32".to_owned(),
            })?);
        // SAFETY: пул создан этим устройством; буферы освободятся вместе с пулом.
        let command_buffers = run_step(
            unsafe { device.allocate_command_buffers(&allocate_info) },
            "vkAllocateCommandBuffers(кольцо сабмитов)",
        )?;
        let mut slots = Vec::with_capacity(slot_count);
        for command_buffer in command_buffers {
            let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
            // SAFETY: устройство валидно; fence_info — живая локальная структура.
            let fence = OwnedFence::from_raw(
                context,
                run_step(
                    unsafe { device.create_fence(&fence_info, None) },
                    "vkCreateFence(кольцо сабмитов)",
                )?,
            );
            slots.push(RingSlot {
                command_buffer,
                fence,
                recording: false,
                fence_unsignaled_after_failed_submit: false,
            });
        }
        Ok(Self {
            slots,
            _command_pool: command_pool,
            context: context.clone(),
            failed_submits: 0,
            #[cfg(test)]
            inject_submit_failure: false,
        })
    }

    /// Число слотов.
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Сколько сабмитов не принято после сброса fence (учтённый отказ: кадр возвращён вызывающим, слот жив).
    pub fn failed_submits(&self) -> u64 {
        self.failed_submits
    }

    /// Свободен ли слот (его прошлый сабмит закончен на GPU), без ожидания.
    pub fn is_slot_free(&self, slot: usize) -> Result<bool, GpuError> {
        let ring_slot = self.slot(slot)?;
        if ring_slot.fence_unsignaled_after_failed_submit {
            // Сабмит не принят: GPU слот не использует, fence никогда не просигналит — свободен.
            return Ok(true);
        }
        // SAFETY: fence принадлежит этому устройству; опрос не требует внешней синхронизации.
        run_step(
            unsafe { self.context.device().get_fence_status(ring_slot.fence.handle()) },
            "vkGetFenceStatus(кольцо сабмитов)",
        )
    }

    /// Ждёт освобождения слота не дольше `timeout`; `Ok(false)` — срок вышел.
    pub fn wait_slot_free(&self, slot: usize, timeout: Duration) -> Result<bool, GpuError> {
        let ring_slot = self.slot(slot)?;
        if ring_slot.fence_unsignaled_after_failed_submit {
            return Ok(true);
        }
        // SAFETY: fence принадлежит этому устройству; срок конечный.
        let wait = unsafe {
            self.context
                .device()
                .wait_for_fences(&[ring_slot.fence.handle()], true, timeout_nanos(timeout))
        };
        match wait {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(result) => Err(GpuError::Vulkan {
                step: "vkWaitForFences(кольцо сабмитов)",
                result,
            }),
        }
    }

    /// Ждёт все слоты не дольше `timeout` (остановка/отключение).
    pub fn wait_all_free(&self, timeout: Duration) -> Result<bool, GpuError> {
        // Слоты с несигнальным fence после отказа сабмита ничего не исполняют: ждать их нечего (и нечем).
        let fences: Vec<vk::Fence> = self
            .slots
            .iter()
            .filter(|slot| !slot.fence_unsignaled_after_failed_submit)
            .map(|slot| slot.fence.handle())
            .collect();
        if fences.is_empty() {
            return Ok(true);
        }
        // SAFETY: все fence принадлежат этому устройству; срок конечный.
        let wait = unsafe {
            self.context
                .device()
                .wait_for_fences(&fences, true, timeout_nanos(timeout))
        };
        match wait {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(result) => Err(GpuError::Vulkan {
                step: "vkWaitForFences(кольцо сабмитов целиком)",
                result,
            }),
        }
    }

    /// Начинает запись слота (`ONE_TIME_SUBMIT`). Слот обязан быть свободен.
    pub fn begin_recording(&mut self, slot: usize) -> Result<vk::CommandBuffer, GpuError> {
        if !self.is_slot_free(slot)? {
            return Err(GpuError::InvalidState {
                what: format!("слот {slot} кольца сабмитов ещё занят GPU"),
            });
        }
        let device = self.context.device().clone();
        let ring_slot = self.slot_mut(slot)?;
        let command_buffer = ring_slot.command_buffer;
        let begin_info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: fence слота сигнален (проверено выше) — GPU буфер не использует; пул с RESET_COMMAND_BUFFER.
        unsafe {
            run_step(
                device.reset_command_buffer(command_buffer, vk::CommandBufferResetFlags::empty()),
                "vkResetCommandBuffer(кольцо сабмитов)",
            )?;
            run_step(
                device.begin_command_buffer(command_buffer, &begin_info),
                "vkBeginCommandBuffer(кольцо сабмитов)",
            )?;
        }
        ring_slot.recording = true;
        Ok(command_buffer)
    }

    /// Бросает начатую запись без сабмита (слот остаётся свободным, fence сигнален).
    pub fn abandon_recording(&mut self, slot: usize) -> Result<(), GpuError> {
        let device = self.context.device().clone();
        let ring_slot = self.slot_mut(slot)?;
        if !ring_slot.recording {
            return Ok(());
        }
        ring_slot.recording = false;
        // SAFETY: буфер не отправлялся; пул с RESET_COMMAND_BUFFER; запись из одного потока.
        run_step(
            unsafe { device.reset_command_buffer(ring_slot.command_buffer, vk::CommandBufferResetFlags::empty()) },
            "vkResetCommandBuffer(брошенная запись)",
        )
    }

    /// Заканчивает запись слота и отправляет её с синхронизацией `submission` (буфер и fence слота добавляются
    /// здесь). Ошибка не занимает слот: fence остаётся сигнальным, запись брошена.
    pub fn submit<'resources>(
        &mut self,
        slot: usize,
        submission: QueueSubmission<'resources>,
    ) -> Result<SubmittedWork<'resources>, GpuError> {
        let device = self.context.device().clone();
        let ring_slot = self.slot(slot)?;
        if !ring_slot.recording {
            return Err(GpuError::InvalidState {
                what: format!("слот {slot} кольца сабмитов не записывается"),
            });
        }
        let command_buffer = ring_slot.command_buffer;
        // SAFETY: буфер в состоянии записи (begin_recording), запись идёт из этого потока.
        if let Err(error) = run_step(
            unsafe { device.end_command_buffer(command_buffer) },
            "vkEndCommandBuffer(кольцо сабмитов)",
        ) {
            let _ = self.abandon_recording(slot);
            return Err(error);
        }
        let fence = self.slot(slot)?.fence.handle();
        // SAFETY: fence принадлежит устройству и сигнален (слот свободен) либо несигнален без привязки к очереди
        // (прошлый сабмит не принят); сброс прямо перед сабмитом.
        if let Err(error) = run_step(
            unsafe { device.reset_fences(&[fence]) },
            "vkResetFences(кольцо сабмитов)",
        ) {
            // Состояние fence неизвестно (обычно потеря устройства): запись брошена, слот не остаётся «пишущимся».
            self.note_submit_not_accepted(slot)?;
            return Err(error);
        }
        #[cfg(test)]
        let injected = std::mem::take(&mut self.inject_submit_failure);
        #[cfg(not(test))]
        let injected = false;
        let ring_slot = self.slot(slot)?;
        let result = if injected {
            drop(submission);
            Err(GpuError::InvalidState {
                what: "тестовый отказ сабмита кольца".to_owned(),
            })
        } else {
            submission
                .run_command_buffer(command_buffer)
                .signal_fence(&ring_slot.fence)
                .submit(&self.context)
        };
        match result {
            Ok(work) => {
                let ring_slot = self.slot_mut(slot)?;
                ring_slot.recording = false;
                ring_slot.fence_unsignaled_after_failed_submit = false;
                Ok(work)
            }
            Err(error) => {
                // Сабмит не принят: по спецификации fence остался несигнальным и ни к чему не привязан, GPU буфер
                // не видел. Ничто его уже не просигналит — слот помечается свободным, иначе кольцо навсегда
                // застряло бы на нём (ожидание такого fence упёрлось бы в срок).
                self.note_submit_not_accepted(slot)?;
                Err(error)
            }
        }
    }

    /// Сабмит слота не принят после сброса fence: запись закончена, fence несигнален, но слот свободен; отказ учтён.
    fn note_submit_not_accepted(&mut self, slot: usize) -> Result<(), GpuError> {
        let ring_slot = self.slot_mut(slot)?;
        ring_slot.recording = false;
        ring_slot.fence_unsignaled_after_failed_submit = true;
        self.failed_submits += 1;
        Ok(())
    }

    /// Тестовый шов: следующий сабмит не будет принят очередью (после сброса fence).
    #[cfg(test)]
    fn fail_next_submit(&mut self) {
        self.inject_submit_failure = true;
    }

    fn slot(&self, slot: usize) -> Result<&RingSlot, GpuError> {
        self.slots.get(slot).ok_or_else(|| GpuError::InvalidArgument {
            what: format!("слот {slot} вне кольца сабмитов ({} слотов)", self.slots.len()),
        })
    }

    fn slot_mut(&mut self, slot: usize) -> Result<&mut RingSlot, GpuError> {
        let count = self.slots.len();
        self.slots.get_mut(slot).ok_or_else(|| GpuError::InvalidArgument {
            what: format!("слот {slot} вне кольца сабмитов ({count} слотов)"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::test_support::gpu_context_or_skip;

    #[test]
    fn empty_submission_occupies_slot_until_gpu_finishes() {
        let Some(context) = gpu_context_or_skip() else {
            return;
        };
        let mut ring = SubmitRing::new(&context, 2).expect("ring");
        assert!(ring.is_slot_free(0).expect("status"));
        ring.begin_recording(0).expect("begin");
        ring.submit(0, QueueSubmission::new()).expect("submit");
        assert!(ring.wait_slot_free(0, Duration::from_secs(5)).expect("wait"));
        assert!(ring.wait_all_free(Duration::from_secs(5)).expect("wait all"));
        // Слот снова записываемый после завершения.
        ring.begin_recording(0).expect("begin again");
        ring.abandon_recording(0).expect("abandon");
        assert!(ring.is_slot_free(0).expect("free after abandon"));
    }

    #[test]
    fn submit_without_recording_and_out_of_range_slots_are_errors() {
        let Some(context) = gpu_context_or_skip() else {
            return;
        };
        let mut ring = SubmitRing::new(&context, 1).expect("ring");
        assert!(ring.submit(0, QueueSubmission::new()).is_err());
        assert!(ring.is_slot_free(5).is_err());
        assert!(SubmitRing::new(&context, 0).is_err());
    }

    #[test]
    fn rejected_submit_after_fence_reset_leaves_the_slot_usable_and_is_counted() {
        let Some(context) = gpu_context_or_skip() else {
            return;
        };
        let mut ring = SubmitRing::new(&context, 2).expect("ring");
        ring.begin_recording(0).expect("begin");
        ring.fail_next_submit();
        assert!(
            ring.submit(0, QueueSubmission::new()).is_err(),
            "очередь не приняла сабмит"
        );
        assert_eq!(ring.failed_submits(), 1, "отказ учтён");
        // Fence несигнален и никто его не просигналит: слот обязан считаться свободным, а не висеть вечно.
        assert!(ring.is_slot_free(0).expect("status"), "слот после отказа свободен");
        assert!(
            ring.wait_slot_free(0, Duration::from_millis(50)).expect("wait"),
            "ожидание такого слота не упирается в срок"
        );
        assert!(
            ring.wait_all_free(Duration::from_millis(50)).expect("wait all"),
            "ожидание всего кольца пропускает слот без исполнения"
        );
        // Слот снова записывается и сабмитится как обычный; успех снимает пометку.
        ring.begin_recording(0).expect("begin again");
        ring.submit(0, QueueSubmission::new()).expect("submit after failure");
        assert!(ring.wait_slot_free(0, Duration::from_secs(5)).expect("wait"));
        assert_eq!(ring.failed_submits(), 1, "успешный сабмит счётчик не двигает");
        assert!(ring.is_slot_free(0).expect("status"));
    }
}
