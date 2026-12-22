//! Кольцо шагов видео (D1 §3): у каждого кадра камеры взведённого видеопути — свой сабмит, свой fence и свои
//! полосы семафоров кодера, независимо от того, рисует ли тик показа.
//!
//! # Пространство слотов
//! Ресурсы проходов (ISP, шумодав, видеоцепочка, AE/AWB-статистика, метки времени) индексируются номером слота.
//! Слоты показа — `0..display`, слоты шагов — `display..display + steps`: шаг никогда не делит ресурсы со
//! слотом показа ([`SlotPlan`]). У кодера на каждый шаг две полосы (основной кадр и дубль фронтальной камеры).
//!
//! # Порядок и завершение
//! Все сабмиты (показ и шаги) идут в ОДНУ очередь с одного потока. Номер сабмита (`SubmissionSerial`) общий и
//! растёт в порядке отправки, поэтому «fence слота сигнален ⇒ завершены все более ранние сабмиты» верно для обоих
//! колец (спецификация: fence-сигнал `vkQueueSubmit2` покрывает все команды раньше в порядке отправки). На этом же
//! стоит единственная картинка выхода видеоцепочки: барьеры записи шага и чтения тика упорядочены очередью.

use std::time::Duration;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::submit_ring::SubmitRing;

use crate::vulkan_backend::camera::gpu_done_wake::GpuDoneWake;

/// Стадия сигнала завершения шага: после всей работы сабмита.
const COMPLETION_STAGE: ash::vk::PipelineStageFlags2 = ash::vk::PipelineStageFlags2::ALL_COMMANDS;

/// Сколько шагов видео может быть в полёте одновременно. Три: шаг 4K60 занимает GPU ~12 мс из 16,7 мс периода,
/// третий слот покрывает дрожь прихода кадров и тик показа между шагами, не копя задержку.
pub(in crate::vulkan_backend) const VIDEO_STEP_SLOTS: usize = crate::viewfinder::VIDEO_STEP_SLOTS;
/// Полос семафоров кодера на один шаг: основной кадр + дубль фронтальной камеры (или кадр заполнителя).
pub(in crate::vulkan_backend::camera) const ENCODER_LANES_PER_STEP: usize = 2;
/// Сколько ждать завершения шагов при снятии взвода / отключении кодера.
pub(in crate::vulkan_backend::camera) const STEP_DRAIN_TIMEOUT: Duration = crate::viewfinder::VIDEO_STEP_DRAIN_TIMEOUT;

/// Раскладка слотов ресурсов проходов: показ и шаги видео не пересекаются.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend) struct SlotPlan {
    /// Слотов кольца показа (кадров в полёте у swapchain).
    pub display: usize,
    /// Слотов шагов видео.
    pub steps: usize,
}

impl SlotPlan {
    /// Раскладка для цели показа с `display_frames_in_flight` кадрами в полёте.
    pub(in crate::vulkan_backend) fn for_display(display_frames_in_flight: usize) -> Self {
        Self {
            display: display_frames_in_flight,
            steps: VIDEO_STEP_SLOTS,
        }
    }

    /// Всего слотов ресурсов проходов.
    pub(in crate::vulkan_backend) fn total(self) -> usize {
        self.display + self.steps
    }

    /// Полос кодера на все шаги.
    pub(in crate::vulkan_backend) fn encoder_lanes(self) -> usize {
        self.steps * ENCODER_LANES_PER_STEP
    }
}

/// Что стало с кольцом шагов при снятии (единственный путь уничтожения кольца).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StepRingRetirement {
    /// GPU закончил все шаги: fence и пул команд уничтожены.
    Destroyed,
    /// GPU ещё мог исполнять шаги: кольцо намеренно оставлено в учтённой утечке (fence и пул команд живы). Уничтожить
    /// их под работающим GPU — использование после освобождения.
    LeakedBecauseGpuBusy,
}

/// Слот шага: номер в кольце шагов и номер слота ресурсов проходов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StepSlot {
    /// Номер в кольце шагов (`0..steps`).
    pub index: usize,
    /// Номер слота ресурсов проходов (`display + index`).
    pub resource_slot: usize,
}

impl StepSlot {
    /// Полоса кодера для копии `copy` (0 — основной кадр, 1 — дубль/заполнитель) этого шага.
    pub(in crate::vulkan_backend::camera) fn encoder_lane(self, copy: usize) -> usize {
        self.index * ENCODER_LANES_PER_STEP + copy.min(ENCODER_LANES_PER_STEP - 1)
    }

    /// Все полосы кодера этого шага.
    pub(in crate::vulkan_backend::camera) fn encoder_lanes(self) -> std::ops::Range<usize> {
        let first = self.index * ENCODER_LANES_PER_STEP;
        first..first + ENCODER_LANES_PER_STEP
    }
}

/// Кольцо шагов: сабмиты без swapchain и учёт, какой слот ждёт сбора итогов.
pub(in crate::vulkan_backend::camera) struct StepRing {
    ring: SubmitRing,
    plan: SlotPlan,
    next: usize,
    /// Слот отправлял работу, итоги которой ещё не собраны (сбор — при следующей выдаче слота).
    awaiting_collect: Vec<bool>,
    /// Каким по счёту сабмитом отправлен слот (только ПК): пошаговый режим собирает итоги в порядке отправки.
    #[cfg(not(target_os = "android"))]
    submitted_as: Vec<u64>,
    #[cfg(not(target_os = "android"))]
    submissions: u64,
}

impl StepRing {
    /// Создаёт кольцо шагов под раскладку `plan`.
    pub(in crate::vulkan_backend::camera) fn new(context: &GpuContext, plan: SlotPlan) -> Result<Self, GpuError> {
        Ok(Self {
            ring: SubmitRing::new(context, plan.steps)?,
            plan,
            next: 0,
            awaiting_collect: vec![false; plan.steps],
            #[cfg(not(target_os = "android"))]
            submitted_as: vec![0; plan.steps],
            #[cfg(not(target_os = "android"))]
            submissions: 0,
        })
    }

    /// Слот для следующего шага с учётом резерва картинки кодера. `reserved_lane` — полоса неиспользованного резерва
    /// (см. `EncoderSession::reserved_lane`): шаг обязан идти в слоте этой полосы, потому что картинку, однажды
    /// полученную у swapchain, нельзя вернуть и нельзя заменить второй (предел телефона — одна захваченная). Слот
    /// резерва ещё в полёте — `None`: кадр ждёт в очереди видоискателя, ничего не теряется. Без резерва — слот по кругу.
    pub(in crate::vulkan_backend::camera) fn try_next_free_honoring_reserve(
        &self,
        reserved_lane: Option<usize>,
    ) -> Result<Option<StepSlot>, GpuError> {
        let index = reserved_lane
            .map(|lane| lane / ENCODER_LANES_PER_STEP)
            .filter(|&index| index < self.plan.steps)
            .unwrap_or(self.next);
        if !self.ring.is_slot_free(index)? {
            return Ok(None);
        }
        Ok(Some(self.slot_of(index)))
    }

    /// Слот отправлял работу и её итоги надо собрать перед новой записью (true — один раз).
    pub(in crate::vulkan_backend::camera) fn take_collect_due(&mut self, slot: StepSlot) -> bool {
        std::mem::replace(&mut self.awaiting_collect[slot.index], false)
    }

    /// Начинает запись шага в слот.
    pub(in crate::vulkan_backend::camera) fn begin(
        &mut self,
        slot: StepSlot,
    ) -> Result<ash::vk::CommandBuffer, GpuError> {
        self.ring.begin_recording(slot.index)
    }

    /// Бросает запись шага (ничего не отправлено).
    pub(in crate::vulkan_backend::camera) fn abandon(&mut self, slot: StepSlot) {
        if let Err(error) = self.ring.abandon_recording(slot.index) {
            tracing::warn!(target: "fasticamera::render::video_path", %error, "брошенная запись шага не сброшена");
        }
    }

    /// Отправляет шаг; при успехе слот занят, следующий по кругу становится кандидатом.
    ///
    /// Шаг сигналит значение общего timeline-семафора `completion`: по его достижении поток-ожидатель будит поток
    /// рендера (отдача кадра кодеру сразу по готовности GPU, без опроса). Без событий (`completion` без сигнала) шаг
    /// уходит как раньше, а завершение замечается опросом.
    pub(in crate::vulkan_backend::camera) fn submit<'resources>(
        &mut self,
        slot: StepSlot,
        submission: gpu_vulkan::sync::QueueSubmission<'resources>,
        completion: &'resources GpuDoneWake,
    ) -> Result<gpu_vulkan::sync::SubmittedWork<'resources>, GpuError> {
        let signal = completion.next_signal();
        let submission = match signal {
            Some(signal) => submission.signal_timeline(signal.timeline, signal.value, COMPLETION_STAGE),
            None => submission,
        };
        let work = self.ring.submit(slot.index, submission)?;
        if let Some(signal) = signal {
            completion.note_submitted(signal);
        }
        self.awaiting_collect[slot.index] = true;
        #[cfg(not(target_os = "android"))]
        {
            self.submissions += 1;
            self.submitted_as[slot.index] = self.submissions;
        }
        self.next = (slot.index + 1) % self.plan.steps;
        Ok(work)
    }

    /// Закончил ли GPU шаг слота `index` (опрос без ожидания). Ошибка опроса не выдаёт шаг за завершённый: показ его
    /// картинки подождёт, а причина остаётся в логе.
    pub(in crate::vulkan_backend::camera) fn is_step_finished(&self, index: usize) -> bool {
        match self.ring.is_slot_free(index) {
            Ok(finished) => finished,
            Err(error) => {
                tracing::warn!(target: "fasticamera::render::video_path", %error, index, "состояние шага видео не прочитано");
                false
            }
        }
    }

    /// Слоты, чьи завершённые шаги ждут сбора итогов (опрос без ожидания).
    ///
    /// Порядок: по номеру слота (так на телефоне), а в пошаговом режиме ПК — по порядку отправки: вердикты и записи
    /// журнала кадра `k` идут раньше кадра `k + 1`, где бы в кольце ни стояли их слоты.
    pub(in crate::vulkan_backend::camera) fn finished_awaiting_collect(&self) -> Vec<StepSlot> {
        #[cfg_attr(target_os = "android", allow(unused_mut))]
        let mut finished: Vec<StepSlot> = (0..self.plan.steps)
            .filter(|&index| self.awaiting_collect[index] && self.ring.is_slot_free(index).unwrap_or(false))
            .map(|index| self.slot_of(index))
            .collect();
        #[cfg(not(target_os = "android"))]
        if shell_contract::turns::driven_by_steps() {
            finished.sort_by_key(|slot| self.submitted_as[slot.index]);
        }
        finished
    }

    /// Снятие кольца: `gpu_idle` — GPU закончил все его шаги (подтверждено ожиданием). Занятое GPU кольцо не
    /// уничтожается никогда: оно остаётся в учтённой утечке ([`StepRingRetirement::LeakedBecauseGpuBusy`]).
    pub(in crate::vulkan_backend::camera) fn retire(self, gpu_idle: bool) -> StepRingRetirement {
        if gpu_idle {
            return StepRingRetirement::Destroyed;
        }
        tracing::error!(
            target: "fasticamera::render::video_path",
            "GPU не освободился до снятия колец шагов видео: fence и пул команд оставлены в утечке"
        );
        std::mem::forget(self);
        StepRingRetirement::LeakedBecauseGpuBusy
    }

    /// Закончил ли GPU все шаги кольца — опрос БЕЗ ожидания. Ошибка опроса не прячется за «простой»: она в логе, ответ
    /// «не простаивает» (объекты кольца уничтожать нельзя).
    pub(in crate::vulkan_backend::camera) fn is_idle(&self) -> bool {
        match self.ring.wait_all_free(Duration::ZERO) {
            Ok(idle) => idle,
            Err(error) => {
                tracing::error!(target: "fasticamera::render::video_path", %error, "опрос шагов видео не удался");
                false
            }
        }
    }

    /// Дожидается простоя шагов не дольше `timeout`. `false` — GPU не успел ИЛИ ожидание не удалось (причина в логе):
    /// в обоих случаях объекты кольца уничтожать нельзя, поэтому ошибка не прячется за «простой».
    pub(in crate::vulkan_backend::camera) fn drain(&self, timeout: Duration) -> bool {
        match self.wait_all(timeout) {
            Ok(idle) => idle,
            Err(error) => {
                tracing::error!(target: "fasticamera::render::video_path", %error, "ожидание шагов видео не удалось");
                false
            }
        }
    }

    /// Ждёт завершения всех шагов (ограниченно). `Ok(false)` — GPU не успел.
    pub(in crate::vulkan_backend::camera) fn wait_all(&self, timeout: Duration) -> Result<bool, GpuError> {
        self.ring.wait_all_free(timeout)
    }

    fn slot_of(&self, index: usize) -> StepSlot {
        StepSlot {
            index,
            resource_slot: self.plan.display + index,
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_os = "android"))]
    use std::sync::Arc;

    use super::*;

    /// Контекст `Headless`; без GPU тест падает, если не включён осознанный пропуск `FASTICAMERA_SKIP_GPU_TESTS=1`.
    fn gpu_context_or_skip() -> Option<GpuContext> {
        use gpu_vulkan::context::GpuContextConfig;
        use gpu_vulkan::device::DeviceProfile;
        use gpu_vulkan::validation::ValidationMode;
        match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
            Ok(context) => Some(context),
            Err(error) if std::env::var("FASTICAMERA_SKIP_GPU_TESTS").as_deref() == Ok("1") => {
                eprintln!("ПРОПУСК GPU-теста: {error}");
                None
            }
            Err(error) => panic!("GPU недоступен: {error}"),
        }
    }

    #[test]
    fn ring_still_busy_on_gpu_is_leaked_and_never_destroyed_while_an_idle_ring_is_destroyed() {
        let Some(context) = gpu_context_or_skip() else {
            return;
        };
        let baseline = context.live_objects();
        let busy = StepRing::new(&context, SlotPlan::for_display(2)).expect("busy ring");
        let with_one_ring = context.live_objects();
        assert_ne!(with_one_ring, baseline, "кольцо создало fence и пул команд");
        // GPU не освободился за срок ожидания: fence и пул команд уничтожать нельзя.
        assert_eq!(busy.retire(false), StepRingRetirement::LeakedBecauseGpuBusy);
        assert_eq!(
            context.live_objects(),
            with_one_ring,
            "занятое кольцо остаётся живым (учтённая утечка), а не уничтожается под GPU"
        );
        let idle = StepRing::new(&context, SlotPlan::for_display(2)).expect("idle ring");
        assert_ne!(context.live_objects(), with_one_ring);
        assert_eq!(idle.retire(true), StepRingRetirement::Destroyed);
        assert_eq!(
            context.live_objects(),
            with_one_ring,
            "простаивающее кольцо уничтожено: счётчики вернулись к состоянию с одним утёкшим кольцом"
        );
    }

    /// Отправляет пустые шаги в слоты `order` и возвращает, в каком порядке кольцо отдаёт их на сбор.
    #[cfg(not(target_os = "android"))]
    fn collect_order(context: &GpuContext, order: [usize; 3]) -> Vec<usize> {
        let mut ring = StepRing::new(context, SlotPlan::for_display(2)).expect("кольцо шагов");
        let completion = GpuDoneWake::not_attached();
        for index in order {
            let slot = ring.slot_of(index);
            ring.begin(slot).expect("запись шага");
            ring.submit(slot, gpu_vulkan::sync::QueueSubmission::new(), &completion)
                .expect("пустой шаг принят");
        }
        assert!(ring.wait_all(Duration::from_secs(5)).expect("ожидание шагов"));
        let collected = ring.finished_awaiting_collect().iter().map(|slot| slot.index).collect();
        assert_eq!(ring.retire(true), StepRingRetirement::Destroyed);
        collected
    }

    // Очередь ходов есть только на ПК.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn driven_thread_collects_steps_in_submission_order_and_a_free_running_one_by_slot() {
        use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
        use shell_contract::time_source::fake::ManualTimeSource;
        use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};

        let Some(context) = gpu_context_or_skip() else {
            return;
        };
        assert_eq!(
            collect_order(&context, [2, 0, 1]),
            vec![0, 1, 2],
            "живой режим: по номеру слота"
        );

        let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
        let table = TurnTable::new(
            time,
            TurnLimits {
                longest_turn: Duration::from_secs(30),
                most_rounds: 16,
            },
        );
        let _dismiss = DismissOnDrop(Arc::clone(&table));
        let driven = {
            let context = context.clone();
            table
                .spawn("render", move || collect_order(&context, [2, 0, 1]))
                .expect("поток под очередью")
        };
        table.settle().expect("поток отработал свой ход");
        assert!(driven.is_finished());
        assert_eq!(
            driven.join().expect("без паники"),
            vec![2, 0, 1],
            "пошаговый режим: по отправке"
        );
    }

    #[test]
    fn step_slots_follow_display_slots_and_lanes_do_not_overlap() {
        let plan = SlotPlan::for_display(2);
        assert_eq!(plan.total(), 2 + VIDEO_STEP_SLOTS);
        let first = StepSlot {
            index: 0,
            resource_slot: plan.display,
        };
        let second = StepSlot {
            index: 1,
            resource_slot: plan.display + 1,
        };
        assert_eq!(first.encoder_lanes(), 0..2);
        assert_eq!(second.encoder_lanes(), 2..4);
        assert_eq!(second.encoder_lane(1), 3);
        assert_eq!(plan.encoder_lanes(), VIDEO_STEP_SLOTS * ENCODER_LANES_PER_STEP);
    }
}
