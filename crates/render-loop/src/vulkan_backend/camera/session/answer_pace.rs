//! Темп «как на телефоне» (E51, только ПК): ответ слота учитывается перед тем кадром, на котором его учёл телефон.
//!
//! Видеокарту прогон ждёт как обычно, ответ к этому моменту готов — здесь решается только, КОГДА его собрать. Сроки
//! даёт порт [`shell_contract::answer_schedule::AnswerSchedule`]; о записи телефона рендер не знает.
//!
//! # Инварианты
//! * Без расписания поведение сессии побитово прежнее.
//! * Придержанный слот не собирается ни на пробуждении, ни перед следующим шагом — только перед подготовкой кадра,
//!   чей срок наступил. Слот, понадобившийся под новую работу раньше, собирается всё равно (перезаписывать его
//!   несобранным нельзя); расписание узнаёт об этом из [`note_taken`] и называет отступление.
//! * Из наступивших сроков слоты собираются в порядке учёта телефона, а не по номеру слота и не по отправке.
//!
//! [`note_taken`]: shell_contract::answer_schedule::AnswerSchedule::note_taken

use crate::viewfinder::white_replay::WhiteReplay;
use isp_vulkan::quality::StreamGeneration;
use shell_contract::answer_schedule::{AnswerTurn, SharedAnswerSchedule};

use super::CameraSession;
use super::answer_ledger::AnswerLedger;
use crate::vulkan_backend::camera::pipelines::CameraPipelines;
use crate::vulkan_backend::camera::video_path::step_ring::StepSlot;

impl AnswerLedger {
    /// Срок ответа слота по расписанию. `None` — расписания нет, в слоте нет работы этого поколения потока или
    /// расписание про неё молчит: такой слот собирается, как только готов.
    fn turn_of_slot(&self, slot: usize, generation: StreamGeneration) -> Option<AnswerTurn> {
        let source = self
            .slot_source(slot)
            .filter(|source| source.generation == generation)?;
        self.schedule.as_ref()?.turn_of(source.frame.sensor_ns)
    }

    /// Слот придержан расписанием: вне подготовки кадра его не собирают.
    pub(super) fn holds(&self, slot: usize, generation: StreamGeneration) -> bool {
        self.turn_of_slot(slot, generation).is_some()
    }

    /// Место слота в порядке учёта телефона, если его срок наступил к подготовке кадра `preparing_sensor_ns`.
    /// Сравнение «не позже»: кадр телефона прогон мог и не подготовить — тогда ответ берёт следующий.
    pub(super) fn due_order(&self, slot: usize, generation: StreamGeneration, preparing_sensor_ns: i64) -> Option<u64> {
        self.turn_of_slot(slot, generation)
            .filter(|turn| turn.taken_on_sensor_ns <= preparing_sensor_ns)
            .map(|turn| turn.order)
    }
}

impl CameraSession {
    /// Расписание ответов этой сессии; `None` — прогон идёт «ровно».
    pub(in crate::vulkan_backend) fn follow_answer_schedule(&mut self, schedule: Option<SharedAnswerSchedule>) {
        self.answers.schedule = schedule;
    }

    /// Сессия играет записанную сцену: белая камеры уже велась (см. [`WhiteReplay`]).
    pub(in crate::vulkan_backend) fn continue_scene(&mut self, replay: WhiteReplay) {
        self.white.continue_scene(replay);
    }

    /// Перед подготовкой кадра `preparing_sensor_ns`: собирает придержанные слоты, чей срок наступил.
    pub(super) fn collect_scheduled_steps(&mut self, pipelines: &mut CameraPipelines, preparing_sensor_ns: i64) {
        let finished = self
            .video_path
            .armed()
            .map(|armed| armed.steps.finished_awaiting_collect())
            .unwrap_or_default();
        let mut due: Vec<(u64, StepSlot)> = finished
            .into_iter()
            .filter_map(|slot| {
                self.answers
                    .due_order(slot.resource_slot, self.stream_generation, preparing_sensor_ns)
                    .map(|order| (order, slot))
            })
            .collect();
        due.sort_by_key(|&(order, _)| order);
        for (_, slot) in due {
            self.collect_step_slot_if_due(pipelines, slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use frame_journal::record::FrameKey;
    use shell_contract::answer_schedule::AnswerSchedule;

    use super::super::answer_ledger::AnswerSource;
    use super::*;

    /// Расписание-таблица: метка источника → срок; помнит, о чём ему сообщили.
    #[derive(Debug, Default)]
    struct Table {
        turns: BTreeMap<i64, AnswerTurn>,
        taken: Mutex<Vec<(i64, i64)>>,
    }

    impl AnswerSchedule for Table {
        fn turn_of(&self, source_sensor_ns: i64) -> Option<AnswerTurn> {
            self.turns.get(&source_sensor_ns).copied()
        }

        fn note_taken(&self, source_sensor_ns: i64, taken_on_sensor_ns: i64) {
            self.taken
                .lock()
                .expect("замок")
                .push((source_sensor_ns, taken_on_sensor_ns));
        }
    }

    fn frame(sensor_ns: i64) -> FrameKey {
        FrameKey { seq: 0, sensor_ns }
    }

    fn ledger(table: &Arc<Table>) -> AnswerLedger {
        let mut ledger = AnswerLedger::default();
        ledger.schedule = Some(Arc::clone(table) as SharedAnswerSchedule);
        for (slot, sensor_ns) in [(3, 100), (4, 200), (5, 300)] {
            ledger.note_submitted(
                slot,
                Some(AnswerSource {
                    frame: frame(sensor_ns),
                    generation: StreamGeneration(1),
                }),
            );
        }
        ledger
    }

    fn table() -> Arc<Table> {
        let turn = |taken_on_sensor_ns, order| AnswerTurn {
            taken_on_sensor_ns,
            order,
        };
        Arc::new(Table {
            turns: BTreeMap::from([(100, turn(400, 8)), (200, turn(400, 7))]),
            taken: Mutex::default(),
        })
    }

    #[test]
    fn a_scheduled_slot_is_held_until_its_frame_and_ordered_as_on_the_phone() {
        let ledger = ledger(&table());
        let generation = StreamGeneration(1);

        assert!(ledger.holds(3, generation));
        assert!(!ledger.holds(5, generation), "расписание про кадр 300 молчит");
        assert!(!ledger.holds(3, StreamGeneration(2)), "чужой поток не ждёт");
        assert_eq!(ledger.due_order(3, generation, 399), None, "срок не наступил");
        assert_eq!(ledger.due_order(3, generation, 400), Some(8));
        assert_eq!(ledger.due_order(4, generation, 500), Some(7), "кадр срока пропущен");
    }

    #[test]
    fn delivered_answers_are_reported_to_the_schedule_with_the_receiving_frame() {
        let table = table();
        let mut ledger = ledger(&table);
        let _ = ledger.note_collected(4);
        let _ = ledger.note_collected(3);
        ledger.deliver(StreamGeneration(1), frame(400), |_| {});

        assert_eq!(*table.taken.lock().expect("замок"), [(200, 400), (100, 400)]);
    }
}
