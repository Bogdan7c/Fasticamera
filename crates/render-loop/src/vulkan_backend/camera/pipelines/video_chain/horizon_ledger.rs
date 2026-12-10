//! Журнал горизонта кадров видеоцепочки: что записано в выходную картинку и что из этого подтверждено GPU.
//!
//! Показ читает ПОСЛЕДНИЙ записанный выход цепочки, поэтому поворот показа обязан относиться именно к нему. Угол
//! защёлкивается в момент записи шага (рядом с зеркалом и ориентацией), а если командный буфер не ушёл в очередь,
//! откатывается вместе с признаком «живой кадр есть»: к подтверждённому кадру, как и `has_live_frame`.
//!
//! Слотов столько, сколько слотов у кольца шагов: подтверждение (`collect_slot`) приходит по слоту, а не по кадру.

use gpu_vulkan::display_roll::DisplayRoll;

use crate::viewfinder::VideoHorizonFacts;

/// Что записано про один кадр цепочки: факты стабилизатора и вычисленный из них поворот показа.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct RecordedHorizon {
    /// Факты о горизонте кадра (`None` — стабилизатор кадр не обработал).
    pub facts: Option<VideoHorizonFacts>,
    /// Поворот показа этого кадра (`None` — без поворота).
    pub roll: Option<DisplayRoll>,
}

/// Журнал: записанное по слотам, самое новое и подтверждённое.
#[derive(Debug, Default)]
pub(super) struct HorizonLedger {
    /// Записано в слот и ещё не подтверждено.
    pending: Vec<Option<RecordedHorizon>>,
    /// Последний записанный кадр: то, что сейчас лежит в выходной картинке.
    latest: RecordedHorizon,
    /// Последний кадр, подтверждённый GPU: к нему откатывается `latest`, когда запись не ушла в очередь.
    submitted: RecordedHorizon,
}

impl HorizonLedger {
    /// Шаг записал кадр в слот `slot`.
    pub(super) fn record(&mut self, slot: usize, entry: RecordedHorizon) {
        if self.pending.len() <= slot {
            self.pending.resize(slot + 1, None);
        }
        self.pending[slot] = Some(entry);
        self.latest = entry;
    }

    /// GPU подтвердил слот: его кадр стал подтверждённым.
    pub(super) fn confirm_submitted(&mut self, slot: usize) {
        if let Some(entry) = self.pending.get_mut(slot).and_then(Option::take) {
            self.submitted = entry;
        }
    }

    /// Запись слота `slot` не ушла в очередь: кадр забыт, показ возвращается к подтверждённому.
    pub(super) fn roll_back_unsubmitted(&mut self, slot: usize) {
        if let Some(entry) = self.pending.get_mut(slot) {
            *entry = None;
        }
        self.latest = self.submitted;
    }

    /// Последний записанный кадр.
    pub(super) fn latest(&self) -> RecordedHorizon {
        self.latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewfinder::HorizonLeveling;

    fn entry(counter_rotation_rad: f64) -> RecordedHorizon {
        RecordedHorizon {
            facts: Some(VideoHorizonFacts {
                counter_rotation_rad,
                file_tilt_rad: None,
                leveling: HorizonLeveling::Level,
                missing_reference: false,
            }),
            roll: DisplayRoll::new(counter_rotation_rad as f32).ok(),
        }
    }

    #[test]
    fn latest_follows_the_newest_record_and_starts_empty() {
        let mut ledger = HorizonLedger::default();
        assert_eq!(ledger.latest(), RecordedHorizon::default());
        ledger.record(0, entry(0.1));
        ledger.record(1, entry(0.2));
        assert_eq!(ledger.latest(), entry(0.2));
    }

    #[test]
    fn an_unsubmitted_record_rolls_back_to_the_last_confirmed_frame_not_to_nothing() {
        let mut ledger = HorizonLedger::default();
        ledger.record(0, entry(0.1));
        ledger.confirm_submitted(0);
        ledger.record(1, entry(0.2));
        // Кадр слота 1 в очередь не ушёл: показ возвращается к подтверждённому кадру слота 0.
        ledger.roll_back_unsubmitted(1);
        assert_eq!(ledger.latest(), entry(0.1));
        // Позднее подтверждение откатанного слота ничего не подтверждает (запись забыта).
        ledger.confirm_submitted(1);
        ledger.record(1, entry(0.3));
        ledger.roll_back_unsubmitted(1);
        assert_eq!(ledger.latest(), entry(0.1));
    }

    #[test]
    fn rollback_before_any_confirmation_returns_to_an_empty_horizon() {
        let mut ledger = HorizonLedger::default();
        ledger.record(2, entry(0.4));
        ledger.roll_back_unsubmitted(2);
        assert_eq!(ledger.latest(), RecordedHorizon::default());
    }

    #[test]
    fn confirming_an_old_slot_does_not_disturb_a_newer_latest() {
        let mut ledger = HorizonLedger::default();
        ledger.record(0, entry(0.1));
        ledger.record(1, entry(0.2));
        ledger.confirm_submitted(0);
        assert_eq!(ledger.latest(), entry(0.2));
        // Но откат теперь ведёт к подтверждённому слоту 0.
        ledger.roll_back_unsubmitted(1);
        assert_eq!(ledger.latest(), entry(0.1));
    }
}
