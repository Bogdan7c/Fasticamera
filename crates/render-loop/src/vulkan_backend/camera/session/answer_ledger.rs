//! Учёт ответов видеокарты по слотам кольца для записи `answers_taken` («время железа», sim-11).
//!
//! Владелец — сессия камеры. Слот кольца помнит, чей кадр в нём считался; когда слот собран после fence, его ответы
//! УЖЕ отданы потребителям, но изменить решения могут только у следующего подготовленного кадра. Текущего кадра
//! сбор слота не знает, поэтому собранные источники ждут здесь и называются на ближайшем кадре, дошедшем до
//! подготовки, — в порядке сбора (в живом режиме он идёт по номеру слота, а не по порядку отправки, и порту нужен
//! именно фактический).
//!
//! # Инварианты
//! * Учёт только наблюдает: ни одно решение камеры от него не зависит.
//! * Без выделений на кадр: очередь не длиннее числа слотов кольца (слот, не отправлявший новой работы, источника не
//!   имеет), и память под неё переиспользуется.
//! * Ответ принадлежит поколению потока, в котором кадр отправлен: кадрам другого потока он не достаётся.

use frame_journal::record::FrameKey;
use isp_vulkan::quality::StreamGeneration;
#[cfg(not(target_os = "android"))]
use shell_contract::answer_schedule::SharedAnswerSchedule;

/// Чья работа идёт в слоте: кадр и поколение его потока.
#[derive(Debug, Clone, Copy)]
pub(super) struct AnswerSource {
    pub(super) frame: FrameKey,
    pub(super) generation: StreamGeneration,
}

/// Источники ответов: по слотам и в ожидании кадра-получателя.
#[derive(Debug, Default)]
pub(super) struct AnswerLedger {
    in_slots: Vec<Option<AnswerSource>>,
    /// Собранные и ещё не названные, в порядке сбора.
    waiting: Vec<AnswerSource>,
    /// Темп «как на телефоне» (только ПК, см. `answer_pace.rs`); `None` — ответы учитываются, как только готовы.
    #[cfg(not(target_os = "android"))]
    pub(super) schedule: Option<SharedAnswerSchedule>,
}

impl AnswerLedger {
    /// Нужны ли источники помимо журнала: расписание темпа ведёт учёт и без него.
    pub(super) fn follows_schedule(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        return self.schedule.is_some();
        #[cfg(target_os = "android")]
        return false;
    }

    /// Чья работа идёт в слоте `slot` и ещё не собрана.
    #[cfg(not(target_os = "android"))]
    pub(super) fn slot_source(&self, slot: usize) -> Option<AnswerSource> {
        self.in_slots.get(slot).copied().flatten()
    }

    /// Слот `slot` отправил работу кадра `source`; `None` — новой работы кадра в этой отправке нет (или называть
    /// ответы некому).
    pub(super) fn note_submitted(&mut self, slot: usize, source: Option<AnswerSource>) {
        if self.in_slots.len() <= slot {
            self.in_slots.resize(slot + 1, None);
        }
        self.in_slots[slot] = source;
    }

    /// Слот `slot` собран после fence: его источник встаёт в очередь на название. Возвращает кадр-источник (нужен
    /// записи о судьбе ответов); `None` — отвечать слоту было нечем.
    pub(super) fn note_collected(&mut self, slot: usize) -> Option<FrameKey> {
        let source = self.in_slots.get_mut(slot).and_then(Option::take)?;
        self.waiting.push(source);
        Some(source.frame)
    }

    /// Кадр `taken_on` поколения `generation` дошёл до подготовки: называет ему все ждущие источники по порядку сбора
    /// и очищает очередь. Ответы другого поколения молча отбрасываются — это не ошибка: поток, для которого их
    /// считали, ушёл, и решения нового потока они не меняют.
    pub(super) fn deliver(&mut self, generation: StreamGeneration, taken_on: FrameKey, mut name: impl FnMut(FrameKey)) {
        // Получатель нужен только расписанию темпа, которого на телефоне нет.
        #[cfg(target_os = "android")]
        let _ = taken_on;
        for source in self.waiting.drain(..) {
            if source.generation == generation {
                #[cfg(not(target_os = "android"))]
                if let Some(schedule) = &self.schedule {
                    schedule.note_taken(source.frame.sensor_ns, taken_on.sensor_ns);
                }
                name(source.frame);
            }
        }
    }

    /// Поток сменился или видеопуть снят с взвода: ждущим ответам получателя не будет. Это не ошибка — кадра, решения
    /// которого они могли бы изменить, в этом потоке (пути) уже нет. Источники слотов остаются: их сбор ещё назовёт
    /// судьбу ответов.
    pub(super) fn forget_waiting(&mut self) {
        self.waiting.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(seq: u64, generation: u64) -> Option<AnswerSource> {
        Some(AnswerSource {
            frame: FrameKey {
                seq,
                sensor_ns: i64::try_from(seq).unwrap_or(0) * 1_000,
            },
            generation: StreamGeneration(generation),
        })
    }

    fn delivered(ledger: &mut AnswerLedger, generation: u64) -> Vec<u64> {
        let mut names = Vec::new();
        let taken_on = FrameKey { seq: 0, sensor_ns: 0 };
        ledger.deliver(StreamGeneration(generation), taken_on, |frame| names.push(frame.seq));
        names
    }

    #[test]
    fn answers_are_named_in_collection_order_and_only_once() {
        let mut ledger = AnswerLedger::default();
        ledger.note_submitted(0, source(10, 1));
        ledger.note_submitted(2, source(12, 1));
        // Сбор идёт по номеру слота, а не по отправке: порядок названия — фактический.
        assert_eq!(ledger.note_collected(2).map(|frame| frame.seq), Some(12));
        assert_eq!(ledger.note_collected(0).map(|frame| frame.seq), Some(10));
        assert_eq!(ledger.note_collected(1), None, "в слоте работы не было");
        assert_eq!(ledger.note_collected(2), None, "итоги слота выдаются один раз");

        assert_eq!(delivered(&mut ledger, 1), [12, 10]);
        assert_eq!(delivered(&mut ledger, 1), [0_u64; 0], "названное не повторяется");
    }

    #[test]
    fn a_later_submission_without_frame_work_replaces_the_old_source() {
        let mut ledger = AnswerLedger::default();
        ledger.note_submitted(0, source(10, 1));
        ledger.note_submitted(0, None);

        assert_eq!(ledger.note_collected(0), None);
        assert_eq!(delivered(&mut ledger, 1), [0_u64; 0]);
    }

    #[test]
    fn answers_of_a_gone_stream_are_not_given_to_frames_of_the_next_one() {
        let mut ledger = AnswerLedger::default();
        ledger.note_submitted(0, source(10, 1));
        ledger.note_submitted(1, source(11, 2));
        let _ = ledger.note_collected(0);
        let _ = ledger.note_collected(1);

        assert_eq!(delivered(&mut ledger, 2), [11]);
    }

    #[test]
    fn forgetting_drops_the_waiting_answers_but_keeps_the_slot_sources() {
        let mut ledger = AnswerLedger::default();
        ledger.note_submitted(0, source(10, 1));
        ledger.note_submitted(1, source(11, 1));
        let _ = ledger.note_collected(0);
        ledger.forget_waiting();

        assert_eq!(delivered(&mut ledger, 1), [0_u64; 0]);
        assert_eq!(
            ledger.note_collected(1).map(|frame| frame.seq),
            Some(11),
            "слот в полёте свой источник не потерял"
        );
    }
}
