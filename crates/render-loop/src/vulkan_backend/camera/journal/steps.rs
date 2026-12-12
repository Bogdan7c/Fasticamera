//! Записи шага видео: `video_step` (после сабмита) и `video_step_gpu` (когда время GPU шага собрано).
//!
//! Владелец факта шага — сессия камеры: только она знает исход сабмита. Время GPU приходит позже (через 1–3 кадра,
//! когда собирается слот после fence), поэтому здесь есть маленький учёт «шаг отправлен — ждём время GPU»,
//! привязанный к слоту ресурсов (как метки и fence слота).

use std::time::Duration;

use frame_journal::record::{BaseRecord, StaticLabel, VideoStepGpuRecord, VideoStepOutcome, VideoStepRecord};

use super::RenderJournal;
use crate::path_timing::{StepGpuSample, StepRoute};
use crate::viewfinder::AwbFrameIdentity;
use crate::vulkan_backend::camera::video_path::step_ring::StepSlot;

/// Что известно о шаге видео к концу его сабмита.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct StepJournalFacts {
    /// Чей кадр обработан шагом.
    pub identity: AwbFrameIdentity,
    /// Слот шага: кольцо шагов и слот ресурсов.
    pub slot: StepSlot,
    /// Как кадр файла попал в кодер.
    pub route: StepRoute,
    /// Чем кончился шаг.
    pub outcome: VideoStepOutcome,
}

impl StepJournalFacts {
    /// Сабмит принят. `isp_recorded = false` — запись ISP шага не удалась, но шаг всё равно отправлен (GPU его
    /// отработает, время GPU придёт): исход `isp_record_failed`, а не `submitted`.
    pub(in crate::vulkan_backend::camera) fn submitted(
        identity: AwbFrameIdentity,
        slot: StepSlot,
        route: StepRoute,
        isp_recorded: bool,
    ) -> Self {
        let outcome = if isp_recorded {
            VideoStepOutcome::Submitted
        } else {
            VideoStepOutcome::IspRecordFailed
        };
        Self {
            identity,
            slot,
            route,
            outcome,
        }
    }

    /// Сабмит не принят очередью: кадр возвращён камере, времени GPU у шага не будет.
    pub(in crate::vulkan_backend::camera) fn submit_failed(
        identity: AwbFrameIdentity,
        slot: StepSlot,
        route: StepRoute,
    ) -> Self {
        Self {
            identity,
            slot,
            route,
            outcome: VideoStepOutcome::SubmitFailed,
        }
    }
}

/// Сколько занял шаг на потоке рендера.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct StepTiming {
    /// Сколько кадр прождал в очереди камеры до начала шага.
    pub wait: Duration,
    /// Сколько CPU занял весь шаг.
    pub cpu: Duration,
}

/// Шаг, отправленный на GPU, чьё время ещё не собрано.
#[derive(Debug, Clone, Copy)]
pub(super) struct StepAwaitingGpu {
    sequence: u64,
    sensor_timestamp_ns: i64,
    /// Слот кольца шагов, как он записан в `video_step` (по нему запись GPU сопоставляется с шагом).
    ring_slot: u32,
}

/// Учёт шагов, ждущих времени GPU: по слоту ресурсов, один шаг на слот (слот не выдаётся новому шагу, пока
/// предыдущий не собран). Вектор растёт один раз на слот при первом шаге в нём, дальше без аллокаций.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct StepGpuLedger {
    pub(super) awaiting: Vec<Option<StepAwaitingGpu>>,
}

impl StepGpuLedger {
    fn remember(&mut self, resource_slot: usize, step: StepAwaitingGpu) {
        if self.awaiting.len() <= resource_slot {
            self.awaiting.resize(resource_slot + 1, None);
        }
        self.awaiting[resource_slot] = Some(step);
    }

    /// Забирает шаг слота (освобождая его): после сбора слота ждать нечего, даже если меток GPU не было.
    fn take(&mut self, resource_slot: usize) -> Option<StepAwaitingGpu> {
        self.awaiting.get_mut(resource_slot).and_then(Option::take)
    }
}

/// Длительность в нс для записи (насыщение вместо паники: запись не должна ронять поток).
fn nanos_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Номер слота кольца для записи (насыщение вместо паники).
fn ring_slot_number(slot: StepSlot) -> u32 {
    u32::try_from(slot.index).unwrap_or(u32::MAX)
}

impl RenderJournal {
    /// Шаг видео дошёл до исхода сабмита: запись `video_step`; принятый сабмит (в том числе с отказом ISP: GPU всё
    /// равно отработает шаг) становится ждущим времени GPU.
    pub(in crate::vulkan_backend::camera) fn note_step(&mut self, step: StepJournalFacts, timing: StepTiming) {
        if !self.sink.is_base_active() {
            return;
        }
        self.sink.emit_base(|| {
            BaseRecord::VideoStep(VideoStepRecord {
                seq: step.identity.sequence,
                sensor_ns: step.identity.sensor_timestamp_nanos,
                slot: ring_slot_number(step.slot),
                route: StaticLabel::new(step.route.journal_label()),
                wait_ns: nanos_of(timing.wait),
                cpu_ns: nanos_of(timing.cpu),
                outcome: step.outcome,
            })
        });
        if step.outcome != VideoStepOutcome::SubmitFailed {
            self.steps.remember(
                step.slot.resource_slot,
                StepAwaitingGpu {
                    sequence: step.identity.sequence,
                    sensor_timestamp_ns: step.identity.sensor_timestamp_nanos,
                    ring_slot: ring_slot_number(step.slot),
                },
            );
        }
    }

    /// Слот ресурсов собран после fence: если в нём ждал шаг и метки GPU пришли — запись `video_step_gpu`.
    /// Слот освобождается в любом случае.
    pub(in crate::vulkan_backend::camera) fn note_step_gpu(
        &mut self,
        resource_slot: usize,
        sample: Option<StepGpuSample>,
    ) {
        let Some(step) = self.steps.take(resource_slot) else {
            return;
        };
        let Some(sample) = sample else {
            return;
        };
        self.sink.emit_base(|| {
            BaseRecord::VideoStepGpu(VideoStepGpuRecord {
                seq: step.sequence,
                sensor_ns: step.sensor_timestamp_ns,
                slot: step.ring_slot,
                gpu_total_ns: nanos_of(sample.step_total),
                denoise_align_ns: Some(nanos_of(sample.denoise_align)),
                isp_warp_ns: Some(nanos_of(sample.isp_warp)),
                encoder_compose_ns: sample.encoder_compose.map(nanos_of),
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn awaiting(sequence: u64) -> StepAwaitingGpu {
        StepAwaitingGpu {
            sequence,
            sensor_timestamp_ns: i64::try_from(sequence).unwrap_or(0) * 1_000,
            ring_slot: 0,
        }
    }

    #[test]
    fn a_slot_hands_out_its_step_once_and_other_slots_are_independent() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(3, awaiting(7));
        ledger.remember(1, awaiting(8));
        assert!(ledger.take(0).is_none(), "слот без шага ничего не отдаёт");
        assert_eq!(ledger.take(3).map(|step| step.sequence), Some(7));
        assert!(ledger.take(3).is_none(), "шаг отдаётся один раз");
        assert_eq!(ledger.take(1).map(|step| step.sequence), Some(8));
    }

    #[test]
    fn a_new_step_replaces_the_stale_one_of_the_same_slot() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(2, awaiting(1));
        ledger.remember(2, awaiting(2));
        assert_eq!(ledger.take(2).map(|step| step.sequence), Some(2));
    }

    #[test]
    fn durations_saturate_instead_of_wrapping() {
        assert_eq!(nanos_of(Duration::from_micros(3)), 3_000);
        assert_eq!(nanos_of(Duration::MAX), u64::MAX);
    }
}
