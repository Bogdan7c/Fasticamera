//! Учёт потерь записей (E139): потерянная запись называет себя сама — своим номером `n` и ключом кадра.
//!
//! Два вида учёта с одним смыслом:
//! - [`AtomicLossTally`] — на стороне приёмника, где потеря случается на горячем пути: без замков и памяти, только
//!   атомарные `fetch_add`/`fetch_min`/`fetch_max`;
//! - [`LossTally`] — снимок на стороне потока записи (и накопитель предыстории): обычные числа.
//!
//! Поток записи раз в такт забирает снимок каждой полосы ([`AtomicLossTally::take`]) и пишет событие
//! `journal_records_lost` с границами номеров и кадров.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use crate::ordinal::JournalOrdinal;
use crate::record::{FrameKey, LostRecordsDetail};

/// Значение «границы нет» у наименьших (`min`) счётчиков: любое настоящее значение меньше.
const NO_MIN_U64: u64 = u64::MAX;
/// Значение «границы нет» у наибольшего номера: номера начинаются с 1 ([`JournalOrdinal`]).
const NO_MAX_ORDINAL: u64 = 0;

/// Потери одной полосы, снятые за такт: сколько и что о них известно.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct LossTally {
    pub count: u64,
    pub detail: LostRecordsDetail,
}

impl LossTally {
    /// Потерь нет.
    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Записывает потерю одной записи. `ordinal` — её номер, если он был; `frame` — её ключ кадра, если он есть.
    pub(crate) fn note_lost_record(&mut self, ordinal: Option<JournalOrdinal>, frame: Option<FrameKey>) {
        self.count = self.count.saturating_add(1);
        let detail = &mut self.detail;
        if let Some(ordinal) = ordinal {
            let number = ordinal.get();
            detail.first_n = Some(detail.first_n.map_or(number, |known| known.min(number)));
            detail.last_n = Some(detail.last_n.map_or(number, |known| known.max(number)));
        }
        match frame {
            Some(frame) => {
                let first = detail.first_frame.get_or_insert(frame);
                first.seq = first.seq.min(frame.seq);
                first.sensor_ns = first.sensor_ns.min(frame.sensor_ns);
                let last = detail.last_frame.get_or_insert(frame);
                last.seq = last.seq.max(frame.seq);
                last.sensor_ns = last.sensor_ns.max(frame.sensor_ns);
            }
            None => detail.without_frame_key += 1,
        }
    }
}

/// Потери одной полосы на горячем пути приёмника. Ни замка, ни аллокации.
///
/// Снимок ([`Self::take`]) не атомарен целиком: запись, терявшаяся в тот самый миг, может разложиться между двумя
/// соседними снимками. Границы при этом честные (в них попадают только настоящие потери), а число потерь не теряется:
/// счётчик `count` забирается тем же обменом, что и остальные.
#[derive(Debug)]
pub(crate) struct AtomicLossTally {
    count: AtomicU64,
    without_frame_key: AtomicU64,
    first_n: AtomicU64,
    last_n: AtomicU64,
    first_seq: AtomicU64,
    last_seq: AtomicU64,
    first_sensor_ns: AtomicI64,
    last_sensor_ns: AtomicI64,
    /// Сколько потерянных записей имели ключ кадра: границы кадров читаются, только если он не нулевой.
    framed: AtomicU64,
}

impl AtomicLossTally {
    pub(crate) const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            without_frame_key: AtomicU64::new(0),
            first_n: AtomicU64::new(NO_MIN_U64),
            last_n: AtomicU64::new(NO_MAX_ORDINAL),
            first_seq: AtomicU64::new(NO_MIN_U64),
            last_seq: AtomicU64::new(0),
            first_sensor_ns: AtomicI64::new(i64::MAX),
            last_sensor_ns: AtomicI64::new(i64::MIN),
            framed: AtomicU64::new(0),
        }
    }

    /// Записывает потерю записи с номером `ordinal` и ключом кадра `frame` (если он есть).
    pub(crate) fn note_lost_record(&self, ordinal: JournalOrdinal, frame: Option<FrameKey>) {
        self.first_n.fetch_min(ordinal.get(), Ordering::Relaxed);
        self.last_n.fetch_max(ordinal.get(), Ordering::Relaxed);
        match frame {
            Some(frame) => {
                self.first_seq.fetch_min(frame.seq, Ordering::Relaxed);
                self.last_seq.fetch_max(frame.seq, Ordering::Relaxed);
                self.first_sensor_ns.fetch_min(frame.sensor_ns, Ordering::Relaxed);
                self.last_sensor_ns.fetch_max(frame.sensor_ns, Ordering::Relaxed);
                self.framed.fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.without_frame_key.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Счётчик — последним: поток записи, увидевший его, видит и границы этой потери.
        self.count.fetch_add(1, Ordering::Release);
    }

    /// Запись не собралась (ошибка продюсера): потеря без номера и без ключа кадра.
    pub(crate) fn note_unbuilt_record(&self) {
        self.without_frame_key.fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Release);
    }

    /// Забирает накопленное и обнуляет учёт.
    pub(crate) fn take(&self) -> LossTally {
        let count = self.count.swap(0, Ordering::Acquire);
        if count == 0 {
            return LossTally::default();
        }
        let first_n = self.first_n.swap(NO_MIN_U64, Ordering::Relaxed);
        let last_n = self.last_n.swap(NO_MAX_ORDINAL, Ordering::Relaxed);
        let first_seq = self.first_seq.swap(NO_MIN_U64, Ordering::Relaxed);
        let last_seq = self.last_seq.swap(0, Ordering::Relaxed);
        let first_sensor_ns = self.first_sensor_ns.swap(i64::MAX, Ordering::Relaxed);
        let last_sensor_ns = self.last_sensor_ns.swap(i64::MIN, Ordering::Relaxed);
        let framed = self.framed.swap(0, Ordering::Relaxed);
        let without_frame_key = self.without_frame_key.swap(0, Ordering::Relaxed);
        let has_numbers = first_n != NO_MIN_U64 && last_n != NO_MAX_ORDINAL;
        let has_frames = framed > 0 && first_seq != NO_MIN_U64 && first_sensor_ns != i64::MAX;
        LossTally {
            count,
            detail: LostRecordsDetail {
                first_n: has_numbers.then_some(first_n),
                last_n: has_numbers.then_some(last_n),
                first_frame: has_frames.then_some(FrameKey {
                    seq: first_seq,
                    sensor_ns: first_sensor_ns,
                }),
                last_frame: has_frames.then_some(FrameKey {
                    seq: last_seq,
                    sensor_ns: last_sensor_ns,
                }),
                without_frame_key,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seq: u64, sensor_ns: i64) -> Option<FrameKey> {
        Some(FrameKey { seq, sensor_ns })
    }

    #[test]
    fn taking_an_untouched_tally_gives_nothing_and_leaves_it_untouched() {
        let tally = AtomicLossTally::new();
        assert!(tally.take().is_empty());
        assert_eq!(tally.take(), LossTally::default());
    }

    #[test]
    fn atomic_tally_names_the_numbers_and_frames_of_what_was_lost_and_resets() {
        let tally = AtomicLossTally::new();
        tally.note_lost_record(JournalOrdinal::from_raw(9), key(4, 400));
        tally.note_lost_record(JournalOrdinal::from_raw(7), key(2, 200));
        tally.note_lost_record(JournalOrdinal::from_raw(8), None);
        tally.note_unbuilt_record();

        let snapshot = tally.take();
        assert_eq!(snapshot.count, 4);
        assert_eq!(snapshot.detail.first_n, Some(7));
        assert_eq!(snapshot.detail.last_n, Some(9));
        assert_eq!(snapshot.detail.first_frame, key(2, 200));
        assert_eq!(snapshot.detail.last_frame, key(4, 400));
        assert_eq!(
            snapshot.detail.without_frame_key, 2,
            "запись без ключа кадра и несобранная запись"
        );

        assert_eq!(tally.take(), LossTally::default(), "после забора учёт пуст");
    }

    #[test]
    fn a_loss_without_numbers_or_frames_does_not_invent_them() {
        let tally = AtomicLossTally::new();
        tally.note_unbuilt_record();
        let snapshot = tally.take();
        assert_eq!(snapshot.count, 1);
        assert_eq!(snapshot.detail.first_n, None);
        assert_eq!(snapshot.detail.first_frame, None);
        assert_eq!(snapshot.detail.without_frame_key, 1);
    }

    #[test]
    fn plain_tally_collects_the_same_boundaries() {
        let mut tally = LossTally::default();
        tally.note_lost_record(Some(JournalOrdinal::from_raw(5)), key(10, 1000));
        tally.note_lost_record(Some(JournalOrdinal::from_raw(3)), key(8, 800));
        tally.note_lost_record(None, None);
        assert_eq!(tally.count, 3);
        assert_eq!(tally.detail.first_n, Some(3));
        assert_eq!(tally.detail.last_n, Some(5));
        assert_eq!(tally.detail.first_frame, key(8, 800));
        assert_eq!(tally.detail.last_frame, key(10, 1000));
        assert_eq!(tally.detail.without_frame_key, 1);
    }
}
