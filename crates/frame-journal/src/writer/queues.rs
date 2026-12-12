//! Принимающие концы обеих полос приёмника и слияние их содержимого в порядке времени.

use std::sync::mpsc::Receiver;

use crate::config::JournalConfig;
use crate::record::{QueuedRecord, StampedRecord};
use crate::summary::StampedSummary;

/// Получатели основной очереди и полосы сводок. Живут у потока записи; между его запусками лежат в `QueueSlot`.
pub(crate) struct WriterQueues {
    pub records: Receiver<StampedRecord>,
    pub summaries: Receiver<StampedSummary>,
}

impl WriterQueues {
    /// Вычерпывает обе полосы, не блокируясь, и отдаёт записи в порядке меток времени.
    ///
    /// За такт берётся не больше ёмкости каждой полосы, чтобы нагруженный продюсер не запер цикл потока.
    /// Порядок внутри каждой полосы сохраняется; при равных метках основа идёт раньше сводки. Сводка
    /// упаковывается здесь, на потоке записи: аллокация не касается горячего пути.
    pub(crate) fn drain_in_time_order(&self, config: &JournalConfig) -> Vec<StampedRecord> {
        let base: Vec<StampedRecord> = std::iter::from_fn(|| self.records.try_recv().ok())
            .take(config.queue_capacity)
            .collect();
        let summaries = std::iter::from_fn(|| self.summaries.try_recv().ok())
            .take(config.summary_queue_capacity)
            .map(|stamped| StampedRecord {
                timestamp_ns: stamped.timestamp_ns,
                record: QueuedRecord::Summary(Box::new(stamped.record.pack_for_writer())),
            });
        merge_by_timestamp(base, summaries)
    }
}

/// Сливает две последовательности, каждая из которых уже идёт в своём порядке, по меткам времени.
fn merge_by_timestamp(base: Vec<StampedRecord>, summaries: impl Iterator<Item = StampedRecord>) -> Vec<StampedRecord> {
    let mut summaries = summaries.peekable();
    if summaries.peek().is_none() {
        return base;
    }
    let mut merged = Vec::with_capacity(base.len());
    let mut base = base.into_iter().peekable();
    loop {
        let take_summary = match (base.peek(), summaries.peek()) {
            (Some(base_next), Some(summary_next)) => summary_next.timestamp_ns < base_next.timestamp_ns,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        let next = if take_summary { summaries.next() } else { base.next() };
        match next {
            Some(record) => merged.push(record),
            None => return merged,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{ActionRecord, BaseRecord};

    fn stamped(timestamp_ns: u64, summary: bool) -> StampedRecord {
        let record = if summary {
            // Метка сводки в тесте различается по виду записи; содержимое сводки здесь неважно.
            QueuedRecord::journal_event(crate::record::JournalOwnEvent::JournalRecordsLost {
                count: 1,
                lane: crate::record::LossLane::Summary,
            })
        } else {
            BaseRecord::Action(ActionRecord::PhotoInRecording).into()
        };
        StampedRecord { timestamp_ns, record }
    }

    fn order(records: &[StampedRecord]) -> Vec<(u64, bool)> {
        records
            .iter()
            .map(|record| (record.timestamp_ns, record.event_summary_marker()))
            .collect()
    }

    impl StampedRecord {
        fn event_summary_marker(&self) -> bool {
            self.record.event_name().is_some()
        }
    }

    #[test]
    fn merge_keeps_each_lane_order_and_puts_base_first_on_equal_stamps() {
        let base = vec![
            stamped(1, false),
            stamped(5, false),
            stamped(5, false),
            stamped(9, false),
        ];
        let summaries = vec![stamped(2, true), stamped(5, true), stamped(10, true)];
        let merged = merge_by_timestamp(base, summaries.into_iter());
        assert_eq!(
            order(&merged),
            vec![
                (1, false),
                (2, true),
                (5, false),
                (5, false),
                (5, true),
                (9, false),
                (10, true)
            ]
        );
    }

    #[test]
    fn merge_without_summaries_returns_the_base_untouched() {
        let base = vec![stamped(3, false), stamped(1, false)]; // порядок очереди не пересортировывается
        let merged = merge_by_timestamp(base, std::iter::empty());
        assert_eq!(order(&merged), vec![(3, false), (1, false)]);
    }

    #[test]
    fn merge_of_only_summaries_keeps_them_all() {
        let merged = merge_by_timestamp(Vec::new(), vec![stamped(4, true), stamped(6, true)].into_iter());
        assert_eq!(order(&merged), vec![(4, true), (6, true)]);
    }
}
