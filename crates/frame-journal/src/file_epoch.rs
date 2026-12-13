//! Номер файла журнала: дешёвый способ для продюсера заметить, что начался новый файл записи.
//!
//! Файл журнала начинается с предыстории в пару секунд, поэтому состояние, которое продюсер пишет только при изменении
//! (например, параметры обработки), может остаться за пределами файла. Продюсер, увидев новый номер, повторяет своё
//! текущее состояние сам (FR36); журнал лишь сообщает «начался новый файл» и не знает, что именно повторять.

use std::sync::atomic::{AtomicU64, Ordering};

/// Номер файла журнала, действующий в приёмнике. Растёт на единицу, когда служба действительно открыла файл записи
/// (отказ `begin_recording` и конец записи номер не меняют). Значение само по себе ничего не значит — важно лишь, что
/// оно ДРУГОЕ, чем то, что продюсер видел раньше: сравнивать на равенство.
///
/// # Порядок относительно записей
/// Номер растёт уже ПОСЛЕ того, как поток записи отрезал предысторию и открыл файл. Поэтому запись, отданная
/// продюсером после того, как он увидел новый номер, встаёт в очередь позже среза предыстории и попадает именно в этот
/// файл, а не в предысторию прошлого.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JournalFileEpoch(u64);

/// Счётчик файлов, общий для службы и приёмников (лежит в `SinkShared`).
#[derive(Debug, Default)]
pub(crate) struct FileEpochCounter {
    started_files: AtomicU64,
}

impl FileEpochCounter {
    /// Файл открыт: следующее чтение вернёт другой номер. `Release` — чтобы всё, что служба сделала до открытия файла,
    /// было видно продюсеру, прочитавшему новый номер.
    pub(crate) fn note_file_started(&self) {
        self.started_files.fetch_add(1, Ordering::Release);
    }

    /// Одна атомарная загрузка, без замка и без выделения памяти.
    pub(crate) fn current(&self) -> JournalFileEpoch {
        JournalFileEpoch(self.started_files.load(Ordering::Acquire))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_started_file_gives_a_different_epoch_and_reading_changes_nothing() {
        let counter = FileEpochCounter::default();
        let before = counter.current();
        assert_eq!(counter.current(), before, "чтение номер не меняет");
        counter.note_file_started();
        let first = counter.current();
        assert_ne!(first, before);
        counter.note_file_started();
        assert_ne!(counter.current(), first);
    }
}
