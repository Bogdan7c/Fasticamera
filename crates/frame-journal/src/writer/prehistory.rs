//! Предыстория в памяти (E6): последние `prehistory_ms` записей, пока запись не идёт.

use std::collections::VecDeque;

use crate::loss::LossTally;
use crate::record::StampedRecord;

/// Кольцо предыстории: ограничено и по возрасту, и по числу записей.
pub(crate) struct Prehistory {
    records: VecDeque<StampedRecord>,
    window_ns: u64,
    max_records: usize,
    /// Записи, вытесненные по пределу числа, пока они были моложе окна: это настоящая потеря (по возрасту записи уходят
    /// штатно и потерей не считаются). Потеря называет себя номерами и кадрами вытесненных записей (E139).
    young_evicted: LossTally,
}

impl Prehistory {
    pub(crate) fn new(window_ns: u64, max_records: usize) -> Self {
        Self {
            records: VecDeque::new(),
            window_ns,
            max_records,
            young_evicted: LossTally::default(),
        }
    }

    /// Добавляет запись; при переполнении вытесняет самую старую.
    pub(crate) fn push(&mut self, record: StampedRecord, now_ns: u64) {
        self.records.push_back(record);
        while self.records.len() > self.max_records {
            if let Some(evicted) = self.records.pop_front()
                && now_ns.saturating_sub(evicted.timestamp_ns) <= self.window_ns
            {
                self.young_evicted
                    .note_lost_record(Some(evicted.ordinal), evicted.record.frame_key());
            }
        }
    }

    /// Выбрасывает записи старше окна.
    pub(crate) fn trim_by_age(&mut self, now_ns: u64) {
        while let Some(oldest) = self.records.front() {
            if now_ns.saturating_sub(oldest.timestamp_ns) > self.window_ns {
                self.records.pop_front();
            } else {
                break;
            }
        }
    }

    /// Отдаёт всё накопленное (в порядке поступления) и учёт записей, потерянных по пределу.
    pub(crate) fn take_all(&mut self) -> (Vec<StampedRecord>, LossTally) {
        let lost = std::mem::take(&mut self.young_evicted);
        (self.records.drain(..).collect(), lost)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.records.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{ActionRecord, BaseRecord};

    fn record_at(timestamp_ns: u64) -> StampedRecord {
        StampedRecord {
            timestamp_ns,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(timestamp_ns),
            record: BaseRecord::Action(ActionRecord::PhotoInRecording).into(),
        }
    }

    #[test]
    fn age_trim_keeps_only_records_inside_the_window() {
        let mut prehistory = Prehistory::new(100, 10);
        for timestamp in [10, 50, 120, 190] {
            prehistory.push(record_at(timestamp), timestamp);
        }
        prehistory.trim_by_age(200);
        let (kept, lost) = prehistory.take_all();
        let timestamps: Vec<u64> = kept.iter().map(|record| record.timestamp_ns).collect();
        assert_eq!(timestamps, vec![120, 190]);
        assert!(lost.is_empty(), "уход по возрасту — не потеря");
    }

    #[test]
    fn limit_eviction_of_young_records_is_counted_as_lost() {
        let mut prehistory = Prehistory::new(1000, 2);
        for timestamp in [1, 2, 3, 4] {
            prehistory.push(record_at(timestamp), timestamp);
        }
        assert_eq!(prehistory.len(), 2);
        let (kept, lost) = prehistory.take_all();
        assert_eq!(
            kept.iter().map(|record| record.timestamp_ns).collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert_eq!(lost.count, 2);
        // Потеря называет себя: вытеснены самые старые записи, номера 1 и 2.
        assert_eq!((lost.detail.first_n, lost.detail.last_n), (Some(1), Some(2)));
        assert_eq!(lost.detail.without_frame_key, 2, "у действия нет ключа кадра");
        assert!(prehistory.take_all().1.is_empty(), "счётчик обнуляется после выдачи");
    }

    #[test]
    fn limit_eviction_of_already_old_records_is_not_a_loss() {
        let mut prehistory = Prehistory::new(10, 1);
        prehistory.push(record_at(0), 0);
        prehistory.push(record_at(1000), 1000);
        assert!(prehistory.take_all().1.is_empty());
    }
}
