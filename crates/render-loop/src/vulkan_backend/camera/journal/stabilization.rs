//! Номера экземпляров стабилизатора для записей слоя «Stabilization & Gyro».
//!
//! Записи самого слоя отдаёт владелец стабилизатора (`video_stabilization::journal_tape`) в месте рождения
//! состояния. Здесь живут счётчик и курсор сырых отсчётов. Номер экземпляра растёт при каждом создании стабилизатора за жизнь
//! потока рендера и переживает пересборку взвода, поэтому по номеру журнал различает «тот же стабилизатор» и
//! «новый, память с нуля».

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use super::RenderJournal;

/// Номер экземпляра стабилизатора за жизнь потока рендера (с единицы; нуль — «журнала нет»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vulkan_backend::camera) struct StabilizerInstance(u32);

impl StabilizerInstance {
    /// Значение для записи журнала.
    pub(in crate::vulkan_backend::camera) const fn number(self) -> u32 {
        self.0
    }

    /// Номер для тестов и сборок без журнала.
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) const fn numbered(number: u32) -> Self {
        Self(number)
    }
}

/// Курсор сырых отсчётов гироскопа в журнале: время последнего записанного отсчёта.
///
/// Поток `gyro_samples` ОБЩИЙ на журнал (в записи нет номера экземпляра): отсчёт пишется один раз, даже если
/// стабилизатор пересоздали и новый экземпляр читает то же кольцо. Поэтому курсор принадлежит журналу потока рендера
/// ([`RenderJournal::gyro_cursor`]), а не экземпляру стабилизатора; экземпляры лишь делят его.
#[derive(Debug, Clone)]
pub(in crate::vulkan_backend::camera) struct SharedGyroCursor(Arc<AtomicI64>);

impl Default for SharedGyroCursor {
    fn default() -> Self {
        Self(Arc::new(AtomicI64::new(Self::NOTHING_WRITTEN)))
    }
}

impl SharedGyroCursor {
    /// Значение «ничего не записано» (время отсчёта такого не бывает).
    const NOTHING_WRITTEN: i64 = i64::MIN;

    /// Время последнего записанного отсчёта.
    pub(in crate::vulkan_backend::camera) fn last_written_ns(&self) -> Option<i64> {
        let value = self.0.load(Ordering::Relaxed);
        (value != Self::NOTHING_WRITTEN).then_some(value)
    }

    /// Запоминает время только что записанного отсчёта.
    pub(in crate::vulkan_backend::camera) fn note_written(&self, time_ns: i64) {
        self.0.store(time_ns, Ordering::Relaxed);
    }
}

/// Счётчик созданных стабилизаторов. Атомарный: стабилизатор создаётся из `&self` (`build_stabilizer`), а счётчику
/// нужна только монотонность, не порядок относительно других данных.
#[derive(Debug, Default)]
pub(super) struct StabilizerInstanceCounter(AtomicU32);

impl StabilizerInstanceCounter {
    fn next(&self) -> StabilizerInstance {
        StabilizerInstance(self.0.fetch_add(1, Ordering::Relaxed).saturating_add(1))
    }
}

impl RenderJournal {
    /// Курсор сырых отсчётов, общий для всех экземпляров стабилизатора этого журнала.
    pub(in crate::vulkan_backend::camera) fn gyro_cursor(&self) -> SharedGyroCursor {
        self.gyro_cursor.clone()
    }

    /// Выдаёт номер новому стабилизатору. Вызывается ровно один раз на создание экземпляра.
    pub(in crate::vulkan_backend::camera) fn next_stabilizer_instance(&self) -> StabilizerInstance {
        self.stabilizer_instances.next()
    }
}

#[cfg(test)]
mod tests {
    use super::super::RenderJournal;
    use frame_journal::JournalSink;

    #[test]
    fn instance_numbers_grow_by_one_from_one_and_do_not_depend_on_the_sink() {
        let journal = RenderJournal::new(JournalSink::disabled());
        let numbers: Vec<u32> = (0..3).map(|_| journal.next_stabilizer_instance().number()).collect();
        assert_eq!(numbers, vec![1, 2, 3]);
    }
}
