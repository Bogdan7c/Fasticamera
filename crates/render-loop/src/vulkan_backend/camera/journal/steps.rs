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

/// Кадр и слот шага, отправленного на GPU: ключи, по которым к нему привязываются поздние записи (время GPU,
/// сводки шейдеров).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StepKey {
    pub(super) sequence: u64,
    pub(super) sensor_timestamp_ns: i64,
    /// Слот кольца шагов, как он записан в `video_step` (по нему запись GPU сопоставляется с шагом).
    pub(super) ring_slot: u32,
}

/// Кто из потребителей ещё не забрал ключ шага. Потребители независимы и приходят в любом порядке: ключ живёт, пока
/// его ждёт хоть один.
#[derive(Debug, Clone, Copy)]
struct PendingClaims {
    gpu_time: bool,
    /// Сводка хвоста видеоцепочки (`video_tail`).
    summary: bool,
    /// Сводка уровней (`front_levels`: передний проход или первый проход шумодава).
    front_levels: bool,
    /// Сводки четырёх стадий шумодава (`denoise_hot`/`denoise_temporal`/`denoise_readout`/`denoise_spatial`): один
    /// проход слитого шумодава на шаг, поэтому одна заявка на все четыре.
    denoise_summary: bool,
    /// Вердикт GPU-решателя совмещения шумодава (`denoise_align`, событие `denoise_gpu_reset`).
    denoise_align: bool,
}

impl PendingClaims {
    fn is_empty(self) -> bool {
        !self.gpu_time && !self.summary && !self.front_levels && !self.denoise_summary && !self.denoise_align
    }
}

/// Шаг, отправленный на GPU, чьи поздние записи (время GPU, сводка) ещё не отданы.
#[derive(Debug, Clone, Copy)]
pub(super) struct StepAwaitingGpu {
    key: StepKey,
    claims: PendingClaims,
}

/// Нужна ли шагу сводка шейдера: её привязка к кадру начинается с шага, а не с того, кто её потом читает.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StepSummaryClaim {
    /// Сводка шага может прийти: ключ ждёт её чтения.
    Expected,
    /// Сводке этого шага верить нельзя (запись ISP шага не удалась, GPU мог исполнить неполные команды): пришедшая
    /// сводка будет отброшена. Сам сбой шага уже записан событием `isp_record_failed`.
    Untrustworthy,
}

/// Учёт шагов, ждущих поздних записей: по слоту ресурсов, один шаг на слот (слот не выдаётся новому шагу, пока
/// предыдущий не собран). Вектор растёт один раз на слот при первом шаге в нём, дальше без аллокаций.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend::camera) struct StepGpuLedger {
    pub(super) awaiting: Vec<Option<StepAwaitingGpu>>,
}

impl StepGpuLedger {
    fn remember(&mut self, resource_slot: usize, key: StepKey, summary: StepSummaryClaim) {
        if self.awaiting.len() <= resource_slot {
            self.awaiting.resize(resource_slot + 1, None);
        }
        self.awaiting[resource_slot] = Some(StepAwaitingGpu {
            key,
            claims: PendingClaims {
                gpu_time: true,
                summary: summary == StepSummaryClaim::Expected,
                front_levels: summary == StepSummaryClaim::Expected,
                denoise_summary: summary == StepSummaryClaim::Expected,
                // Вердикт решателя — не сводка шейдера кадра: он идёт в счётчики и мост движения при любом исходе записи ISP
                // шага, поэтому и журнал называет его всегда (как время GPU): иначе сброс опоры по вердикту остался
                // бы в журнале без события `denoise_gpu_reset`.
                denoise_align: true,
            },
        });
    }

    /// Забывает шаг слота: новый шаг в слоте (даже не принятый очередью или не записанный журналом) никогда не
    /// получит чужой ключ прошлого шага.
    pub(super) fn forget(&mut self, resource_slot: usize) {
        if let Some(entry) = self.awaiting.get_mut(resource_slot) {
            *entry = None;
        }
    }

    /// Ключ шага слота для записи времени GPU (отдаётся один раз). После сбора слота ждать нечего, даже если меток
    /// GPU не было.
    pub(super) fn claim_for_gpu_time(&mut self, resource_slot: usize) -> Option<StepKey> {
        self.claim(resource_slot, |claims| &mut claims.gpu_time)
    }

    /// Ключ шага слота для записи сводки шейдера (отдаётся один раз). Тот, кто собрал слот и сводки не нашёл,
    /// тоже обязан забрать ключ (`release`): иначе он дожил бы до чужого кадра.
    pub(super) fn claim_for_summary(&mut self, resource_slot: usize) -> Option<StepKey> {
        self.claim(resource_slot, |claims| &mut claims.summary)
    }

    /// Ключ шага слота для записи сводки уровней (отдаётся один раз; правила те же, что у [`Self::claim_for_summary`]).
    pub(super) fn claim_for_front_levels(&mut self, resource_slot: usize) -> Option<StepKey> {
        self.claim(resource_slot, |claims| &mut claims.front_levels)
    }

    /// Ключ шага слота для записей сводок стадий шумодава (отдаётся один раз; правила те же, что у
    /// [`Self::claim_for_summary`]: тот, кто собрал слот, обязан забрать ключ, даже если сводок в слоте не было).
    pub(super) fn claim_for_denoise_summary(&mut self, resource_slot: usize) -> Option<StepKey> {
        self.claim(resource_slot, |claims| &mut claims.denoise_summary)
    }

    /// Ключ шага слота для записи вердикта GPU-решателя совмещения (отдаётся один раз; правила те же, что у
    /// [`Self::claim_for_summary`]: тот, кто собрал слот, обязан забрать ключ, даже если решатель в слоте не работал).
    pub(super) fn claim_for_denoise_align(&mut self, resource_slot: usize) -> Option<StepKey> {
        self.claim(resource_slot, |claims| &mut claims.denoise_align)
    }

    fn claim(&mut self, resource_slot: usize, flag: impl FnOnce(&mut PendingClaims) -> &mut bool) -> Option<StepKey> {
        let entry = self.awaiting.get_mut(resource_slot)?;
        let step = entry.as_mut()?;
        let flag = flag(&mut step.claims);
        if !*flag {
            return None;
        }
        *flag = false;
        let key = step.key;
        if step.claims.is_empty() {
            *entry = None;
        }
        Some(key)
    }
}

/// Длительность в нс для записи (насыщение вместо паники: запись не должна ронять поток).
fn nanos_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Номер слота кольца для записи (насыщение вместо паники).
pub(super) fn ring_slot_number(slot: StepSlot) -> u32 {
    u32::try_from(slot.index).unwrap_or(u32::MAX)
}

impl RenderJournal {
    /// Шаг видео дошёл до исхода сабмита: запись `video_step`; принятый сабмит (в том числе с отказом ISP: GPU всё
    /// равно отработает шаг) становится ждущим времени GPU.
    pub(in crate::vulkan_backend::camera) fn note_step(&mut self, step: StepJournalFacts, timing: StepTiming) {
        // Новый шаг слота обнуляет прошлого при любом состоянии журнала: ключ прошлого шага чужому кадру не достанется.
        self.steps.forget(step.slot.resource_slot);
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
            let summary = match step.outcome {
                VideoStepOutcome::IspRecordFailed => StepSummaryClaim::Untrustworthy,
                _ => StepSummaryClaim::Expected,
            };
            self.steps.remember(
                step.slot.resource_slot,
                StepKey {
                    sequence: step.identity.sequence,
                    sensor_timestamp_ns: step.identity.sensor_timestamp_nanos,
                    ring_slot: ring_slot_number(step.slot),
                },
                summary,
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
        let Some(step) = self.steps.claim_for_gpu_time(resource_slot) else {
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

    fn key(sequence: u64) -> StepKey {
        StepKey {
            sequence,
            sensor_timestamp_ns: i64::try_from(sequence).unwrap_or(0) * 1_000,
            ring_slot: 0,
        }
    }

    #[test]
    fn a_slot_hands_out_its_step_once_and_other_slots_are_independent() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(3, key(7), StepSummaryClaim::Expected);
        ledger.remember(1, key(8), StepSummaryClaim::Expected);
        assert!(ledger.claim_for_gpu_time(0).is_none(), "слот без шага ничего не отдаёт");
        assert_eq!(ledger.claim_for_gpu_time(3).map(|step| step.sequence), Some(7));
        assert!(
            ledger.claim_for_gpu_time(3).is_none(),
            "время GPU шага отдаётся один раз"
        );
        assert_eq!(ledger.claim_for_gpu_time(1).map(|step| step.sequence), Some(8));
    }

    #[test]
    fn a_new_step_replaces_the_stale_one_of_the_same_slot() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(2, key(1), StepSummaryClaim::Expected);
        ledger.remember(2, key(2), StepSummaryClaim::Expected);
        assert_eq!(ledger.claim_for_gpu_time(2).map(|step| step.sequence), Some(2));
    }

    #[test]
    fn the_gpu_time_and_the_summary_claim_the_same_key_in_any_order() {
        let mut ledger = StepGpuLedger::default();
        // Сначала время GPU, потом сводка: ключ не потерян после первого потребителя.
        ledger.remember(0, key(5), StepSummaryClaim::Expected);
        assert_eq!(ledger.claim_for_gpu_time(0), Some(key(5)));
        assert_eq!(ledger.claim_for_summary(0), Some(key(5)));
        assert!(ledger.awaiting[0].is_some(), "сводка уровней ещё не забрала ключ");
        assert_eq!(ledger.claim_for_front_levels(0), Some(key(5)));
        assert!(ledger.awaiting[0].is_some(), "сводки шумодава ещё не забрали ключ");
        assert_eq!(ledger.claim_for_denoise_summary(0), Some(key(5)));
        assert!(ledger.awaiting[0].is_some(), "вердикт решателя ещё не забрал ключ");
        assert_eq!(ledger.claim_for_denoise_align(0), Some(key(5)));
        assert!(ledger.awaiting[0].is_none(), "все забрали: слот свободен");
        // Сначала сводка, потом время GPU.
        ledger.remember(0, key(6), StepSummaryClaim::Expected);
        assert_eq!(ledger.claim_for_summary(0), Some(key(6)));
        assert_eq!(ledger.claim_for_gpu_time(0), Some(key(6)));
        assert!(ledger.claim_for_summary(0).is_none(), "сводка отдаётся один раз");
        assert_eq!(ledger.claim_for_front_levels(0), Some(key(6)));
    }

    #[test]
    fn the_two_summaries_and_the_gpu_time_claim_one_key_each_in_any_order() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(0, key(11), StepSummaryClaim::Expected);
        assert_eq!(ledger.claim_for_front_levels(0), Some(key(11)));
        assert_eq!(ledger.claim_for_gpu_time(0), Some(key(11)));
        assert!(ledger.claim_for_front_levels(0).is_none(), "уровни отдаются один раз");
        assert!(ledger.awaiting[0].is_some(), "сводка хвоста ещё не забрала ключ");
        assert_eq!(ledger.claim_for_summary(0), Some(key(11)));
        assert_eq!(ledger.claim_for_denoise_summary(0), Some(key(11)));
        assert_eq!(ledger.claim_for_denoise_align(0), Some(key(11)));
        assert!(ledger.awaiting[0].is_none(), "все пятеро забрали: слот свободен");
        assert!(
            ledger.claim_for_denoise_align(0).is_none(),
            "вердикт решателя отдаётся один раз, слот свободен"
        );
    }

    #[test]
    fn an_untrustworthy_step_gives_its_gpu_time_and_its_solver_verdict_but_never_a_summary_key() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(4, key(9), StepSummaryClaim::Untrustworthy);
        assert!(ledger.claim_for_summary(4).is_none());
        assert!(ledger.claim_for_front_levels(4).is_none());
        assert!(
            ledger.claim_for_denoise_summary(4).is_none(),
            "сводкам шумодава сбойного шага верить нельзя"
        );
        assert_eq!(
            ledger.claim_for_denoise_align(4),
            Some(key(9)),
            "вердикт решателя идёт и в счётчики, и в мост движения: журнал называет его у любого принятого шага"
        );
        assert_eq!(ledger.claim_for_gpu_time(4), Some(key(9)));
    }

    #[test]
    fn forgetting_a_slot_drops_the_key_of_the_previous_step() {
        let mut ledger = StepGpuLedger::default();
        ledger.remember(1, key(3), StepSummaryClaim::Expected);
        ledger.forget(1);
        ledger.forget(7); // слота нет вообще: не паника и не рост вектора
        assert!(ledger.claim_for_summary(1).is_none());
        assert!(ledger.claim_for_denoise_summary(1).is_none());
        assert!(ledger.claim_for_gpu_time(1).is_none());
        assert_eq!(ledger.awaiting.len(), 2);
    }

    #[test]
    fn durations_saturate_instead_of_wrapping() {
        assert_eq!(nanos_of(Duration::from_micros(3)), 3_000);
        assert_eq!(nanos_of(Duration::MAX), u64::MAX);
    }
}
