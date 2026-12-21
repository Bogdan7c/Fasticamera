//! Сквозной номер записи журнала `n` (E134): порядок отдачи записей приёмнику, общий для всех полос.
//!
//! Зачем он нужен при том, что у строки уже есть метка времени `t`:
//! - `t` у двух записей может совпасть (часы грубее, чем темп отдачи), а порядок файла — это слияние полос по `t`, а не
//!   порядок отдачи. Номер даёт строгий порядок: читатель входов восстанавливает его по `n`, а не по позиции в файле;
//! - номер выдаётся подряд, поэтому ДЫРА в номерах внутри файла — это потерянная запись (см. [`crate::loss`]);
//! - номер не сбрасывается между файлами: счётчик живёт в общем состоянии приёмника, пока жива служба журнала.
//!
//! Номер получает только запись, которая реально идёт в очередь: запись, отброшенная до очереди (например, лишняя
//! `stab_grid`, когда полная сетка не запрошена), номера не берёт и дыры не оставляет.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

/// Номер записи журнала. Начинается с 1; `0` не выдаётся никогда (в атомарных счётчиках потерь он значит «нет»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct JournalOrdinal(u64);

impl JournalOrdinal {
    /// Номер из числа: только для сборки записей в тестах (продюсеры номеров не задают).
    #[cfg(test)]
    pub(crate) const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Номер числом (поле `n` строки).
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Счётчик номеров: одна атомарная прибавка, без замка и без памяти.
#[derive(Debug)]
pub(crate) struct OrdinalCounter {
    /// Номер, который получит следующая запись.
    next: AtomicU64,
}

impl OrdinalCounter {
    pub(crate) const fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }

    /// Выдаёт следующий номер. `Relaxed` достаточно: порядок между потоками задаёт сама прибавка (она атомарна), а
    /// содержимое записи другие потоки читают уже через очередь, у которой своя синхронизация.
    pub(crate) fn take_next(&self) -> JournalOrdinal {
        JournalOrdinal(self.next.fetch_add(1, Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn counter_hands_out_consecutive_numbers_starting_from_one() {
        let counter = OrdinalCounter::new();
        let numbers: Vec<u64> = (0..4).map(|_| counter.take_next().get()).collect();
        assert_eq!(numbers, vec![1, 2, 3, 4]);
    }

    /// Номера из разных потоков не повторяются и не оставляют дыр.
    #[test]
    fn counter_never_repeats_a_number_across_threads() {
        let counter = Arc::new(OrdinalCounter::new());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || (0..250).map(|_| counter.take_next().get()).collect::<Vec<_>>())
            })
            .collect();
        let mut all: Vec<u64> = handles.into_iter().flat_map(|handle| handle.join().unwrap()).collect();
        all.sort_unstable();
        assert_eq!(all, (1..=1000).collect::<Vec<u64>>());
    }
}
