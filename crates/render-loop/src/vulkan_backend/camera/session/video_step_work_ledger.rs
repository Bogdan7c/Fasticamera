//! Учёт работы шагов видео для подсказки системе (ADPF, пакет P7 сессии video 11a).
//!
//! Владелец: сессия камеры — только она знает, когда шаг принят очередью GPU и когда его слот собран после fence.
//! Журнал склеивает два факта об одном шаге, известных в разное время:
//! 1. при ПРИНЯТОМ сабмите шага — когда он начался, сколько занял CPU, период кадров камеры;
//! 2. при сборе его слота после fence — сколько шаг занял на GPU (метки стадий шага).
//!
//! Склеенная пара ([`VideoStepWork`]) ждёт в ограниченной очереди, пока поток рендера её вычерпает. Что считать
//! единицей работы, какую цель просить и как отчитываться — решает модуль ADPF потока рендера, а не журнал.
//!
//! Журнал привязан к слоту РЕСУРСОВ (как метки и fence), поэтому шаг без меток GPU (заполнитель, сорванный сабмит,
//! ошибка сбора) пары не даёт: отчёт без времени GPU лгал бы системе о длительности кадра.

use std::time::Duration;

use shell_contract::clock::MonotonicNanos;

use crate::backend::{VideoStepFrame, VideoStepWork};

/// Сколько склеенных работ держать до вычерпывания потоком. Поток вычерпывает их на каждом пробуждении шагов
/// (обычно 0–2 штуки), так что 64 — заведомый запас; дальше вытесняются самые старые (со счётчиком).
const MAX_PENDING_STEP_WORKS: usize = 64;

/// Что известно о шаге сразу после принятого сабмита.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SubmittedStepFacts {
    /// Кадр камеры, давший шаг: ключ, который доезжает до подсказки системе и журнала вместе с работой.
    pub frame: VideoStepFrame,
    /// Когда шаг начал работу на потоке рендера (`CLOCK_MONOTONIC`).
    pub started_at: MonotonicNanos,
    /// Сколько CPU занял весь шаг (подготовка, запись, сабмит, показ кодеру).
    pub cpu: Duration,
    /// Период кадров камеры, давшей шаг.
    pub camera_frame_period: Duration,
}

/// Журнал шагов: ждущие GPU по слотам и готовые к вычерпыванию.
#[derive(Debug, Default)]
pub(super) struct VideoStepWorkLedger {
    /// Факты принятого шага по номеру слота ресурсов; `None` — слот шага не несёт.
    awaiting_gpu: Vec<Option<SubmittedStepFacts>>,
    /// Склеенные работы в порядке сбора.
    completed: Vec<VideoStepWork>,
}

impl VideoStepWorkLedger {
    /// Шаг принят очередью GPU: запоминаем его факты до сбора слота. Прежние факты слота (шаг, чей слот ещё не
    /// собирался) затираются: слот не выдаётся новому шагу, пока предыдущий не собран.
    pub(super) fn note_step_submitted(&mut self, resource_slot: usize, facts: SubmittedStepFacts) {
        if self.awaiting_gpu.len() <= resource_slot {
            self.awaiting_gpu.resize(resource_slot + 1, None);
        }
        self.awaiting_gpu[resource_slot] = Some(facts);
    }

    /// Слот собран после fence: забирает факты шага и, если есть время GPU шага, кладёт склеенную работу в очередь.
    /// `step_gpu_total = None` (меток нет) — работа не создаётся, факты слота всё равно освобождаются: следующий
    /// шаг слота не должен унаследовать чужой CPU.
    pub(super) fn note_slot_collected(&mut self, resource_slot: usize, step_gpu_total: Option<Duration>) {
        let facts = self.awaiting_gpu.get_mut(resource_slot).and_then(Option::take);
        let (Some(facts), Some(gpu)) = (facts, step_gpu_total) else {
            return;
        };
        if self.completed.len() >= MAX_PENDING_STEP_WORKS {
            self.completed.remove(0);
            // Не молчим: поток рендера обязан вычерпывать очередь на каждом пробуждении шагов.
            tracing::warn!(
                target: "fasticamera::render::video_step_work",
                limit = MAX_PENDING_STEP_WORKS,
                "очередь работ шагов видео не вычерпывается: самая старая вытеснена"
            );
        }
        self.completed.push(VideoStepWork {
            frame: facts.frame,
            started_at: facts.started_at,
            cpu: facts.cpu,
            gpu,
            camera_frame_period: facts.camera_frame_period,
        });
    }

    /// Вычерпывает готовые работы (по порядку сбора); каждая выдаётся один раз.
    pub(super) fn drain_completed(&mut self) -> Vec<VideoStepWork> {
        std::mem::take(&mut self.completed)
    }

    /// Забывает всё (новый взвод видеопути): работы прежнего взвода нельзя отчитывать с новым периодом.
    pub(super) fn clear(&mut self) {
        self.awaiting_gpu.clear();
        self.completed.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_nanos(16_666_667);

    fn frame_of(start_nanos: i64) -> VideoStepFrame {
        VideoStepFrame {
            sequence: u64::try_from(start_nanos).expect("неотрицательный номер"),
            sensor_timestamp_ns: start_nanos * 3,
        }
    }

    fn facts(start_nanos: i64, cpu_ms: u64) -> SubmittedStepFacts {
        SubmittedStepFacts {
            frame: frame_of(start_nanos),
            started_at: MonotonicNanos::from_nanos(start_nanos),
            cpu: Duration::from_millis(cpu_ms),
            camera_frame_period: PERIOD,
        }
    }

    #[test]
    fn a_collected_step_with_gpu_marks_becomes_one_work_with_both_halves() {
        let mut ledger = VideoStepWorkLedger::default();
        ledger.note_step_submitted(3, facts(1_000, 2));
        assert!(ledger.drain_completed().is_empty(), "до сбора слота работы нет");
        ledger.note_slot_collected(3, Some(Duration::from_millis(12)));
        let works = ledger.drain_completed();
        assert_eq!(
            works,
            vec![VideoStepWork {
                frame: frame_of(1_000),
                started_at: MonotonicNanos::from_nanos(1_000),
                cpu: Duration::from_millis(2),
                gpu: Duration::from_millis(12),
                camera_frame_period: PERIOD,
            }]
        );
        assert!(ledger.drain_completed().is_empty(), "каждая работа выдаётся один раз");
    }

    #[test]
    fn a_step_without_gpu_marks_gives_no_work_and_does_not_leak_its_cpu_into_the_next_step_of_the_slot() {
        let mut ledger = VideoStepWorkLedger::default();
        ledger.note_step_submitted(1, facts(1_000, 9));
        ledger.note_slot_collected(1, None);
        // Следующий шаг того же слота собран без своих фактов (их не записали): чужой CPU подставлять нельзя.
        ledger.note_slot_collected(1, Some(Duration::from_millis(11)));
        assert!(ledger.drain_completed().is_empty());
    }

    #[test]
    fn a_collect_of_a_slot_that_never_carried_a_step_is_a_no_op() {
        let mut ledger = VideoStepWorkLedger::default();
        ledger.note_slot_collected(0, Some(Duration::from_millis(5)));
        ledger.note_slot_collected(17, None);
        assert!(ledger.drain_completed().is_empty());
    }

    #[test]
    fn slots_are_paired_independently_and_come_out_in_collection_order() {
        let mut ledger = VideoStepWorkLedger::default();
        ledger.note_step_submitted(2, facts(2_000, 2));
        ledger.note_step_submitted(5, facts(5_000, 3));
        ledger.note_slot_collected(5, Some(Duration::from_millis(10)));
        ledger.note_slot_collected(2, Some(Duration::from_millis(11)));
        let works = ledger.drain_completed();
        let starts: Vec<i64> = works.iter().map(|work| work.started_at.as_nanos()).collect();
        assert_eq!(starts, vec![5_000, 2_000]);
        assert_eq!(works[0].gpu, Duration::from_millis(10));
        assert_eq!(works[1].cpu, Duration::from_millis(2));
        assert_eq!(
            [works[0].frame, works[1].frame],
            [frame_of(5_000), frame_of(2_000)],
            "ключ кадра остался у своей работы, а не уехал к соседу по порядку сбора"
        );
    }

    #[test]
    fn an_undrained_queue_is_bounded_and_evicts_the_oldest_works() {
        let mut ledger = VideoStepWorkLedger::default();
        let total = MAX_PENDING_STEP_WORKS + 5;
        for index in 0..total {
            let start = i64::try_from(index).expect("индекс") + 1;
            ledger.note_step_submitted(0, facts(start, 1));
            ledger.note_slot_collected(0, Some(Duration::from_millis(8)));
        }
        let works = ledger.drain_completed();
        assert_eq!(works.len(), MAX_PENDING_STEP_WORKS);
        assert_eq!(works[0].started_at.as_nanos(), 6, "вытеснены самые старые пять");
    }

    #[test]
    fn clearing_for_a_new_arming_forgets_waiting_and_completed_works() {
        let mut ledger = VideoStepWorkLedger::default();
        ledger.note_step_submitted(0, facts(1_000, 2));
        ledger.note_slot_collected(0, Some(Duration::from_millis(8)));
        ledger.note_step_submitted(1, facts(2_000, 2));
        ledger.clear();
        assert!(
            ledger.drain_completed().is_empty(),
            "готовая работа прежнего взвода забыта"
        );
        ledger.note_slot_collected(1, Some(Duration::from_millis(8)));
        assert!(ledger.drain_completed().is_empty(), "ждущий шаг прежнего взвода забыт");
    }
}
