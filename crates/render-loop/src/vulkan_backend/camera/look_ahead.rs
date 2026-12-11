//! Ограниченная кольцевая очередь `look-ahead` лизингов без копирования пикселей (`Zero-Copy`).
//!
//! Хранит входящие [`raw_frame_stream::RawFrameLease`] на время буферизации стабилизатора (4–6 кадров),
//! гарантируя:
//! * строгую выдачу парного лизинга по `frame_id`;
//! * явный возврат просроченных, вытесненных или неотправленных лизингов через [`ReleasableLease::release_unused`];
//! * нулевую утечку при остановке, ошибке или аварийном сбросе (`Drop`).

use std::collections::VecDeque;

use raw_frame_stream::RawFrameLease;

/// Контракт лизинга, который может быть возвращён производителю без чтения на GPU.
pub(in crate::vulkan_backend::camera) trait ReleasableLease {
    fn release_unused(self);

    /// Метка сенсора кадра, который держит лизинг (нс): по ней очередь отвечает, какой кадр выйдет следующим.
    fn sensor_timestamp_ns(&self) -> i64;
}

impl ReleasableLease for RawFrameLease {
    fn release_unused(self) {
        RawFrameLease::release_unused(self);
    }

    fn sensor_timestamp_ns(&self) -> i64 {
        self.passport().sensor_timestamp.as_nanos()
    }
}

/// Упорядоченная FIFO-очередь удержанных лизингов для скользящего окна `look-ahead`.
pub(in crate::vulkan_backend::camera) struct LookAheadQueue<L: ReleasableLease> {
    capacity: usize,
    entries: VecDeque<(u64, L)>,
    evicted_total: u64,
    orphaned_released_total: u64,
}

impl<L: ReleasableLease> LookAheadQueue<L> {
    /// Создаёт очередь с максимальной ёмкостью `capacity` кадров.
    pub(in crate::vulkan_backend::camera) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::with_capacity(capacity.saturating_add(1)),
            evicted_total: 0,
            orphaned_released_total: 0,
        }
    }

    /// Кладет лизинг в хвост очереди; при переполнении сверх `capacity` вытесняет самый старый
    /// лизинг с явным возвратом камере (`release_unused`).
    pub(in crate::vulkan_backend::camera) fn push(&mut self, frame_id: u64, lease: L) {
        if self.capacity == 0 {
            lease.release_unused();
            self.evicted_total = self.evicted_total.saturating_add(1);
            return;
        }
        while self.entries.len() >= self.capacity {
            if let Some((_, oldest)) = self.entries.pop_front() {
                oldest.release_unused();
                self.evicted_total = self.evicted_total.saturating_add(1);
            }
        }
        self.entries.push_back((frame_id, lease));
    }

    /// Забирает лизинг, соответствующий `frame_id`.
    ///
    /// Все более старые осиротевшие записи перед `frame_id` возвращаются через `release_unused`,
    /// чтобы ни один лизинг не завис в очереди.
    pub(in crate::vulkan_backend::camera) fn pop_by_id(&mut self, frame_id: u64) -> Option<L> {
        let pos = self.entries.iter().position(|(id, _)| *id == frame_id)?;
        for _ in 0..pos {
            if let Some((_, orphan)) = self.entries.pop_front() {
                orphan.release_unused();
                self.orphaned_released_total = self.orphaned_released_total.saturating_add(1);
            }
        }
        self.entries.pop_front().map(|(_, lease)| lease)
    }

    /// Извлекает все оставшиеся записи в порядке FIFO (используется для хвоста `flush`).
    #[allow(dead_code)]
    pub(in crate::vulkan_backend::camera) fn drain_all(&mut self) -> Vec<(u64, L)> {
        self.entries.drain(..).collect()
    }

    /// Возвращает все оставшиеся лизинги через `release_unused` и возвращает число освобождённых.
    pub(in crate::vulkan_backend::camera) fn clear_and_release(&mut self) -> u64 {
        let mut released = 0_u64;
        while let Some((_, lease)) = self.entries.pop_front() {
            lease.release_unused();
            released = released.saturating_add(1);
        }
        released
    }

    /// Метка сенсора (нс) кадра, который очередь выдаст на выход следующим (старейший удержанный); `None` — очередь
    /// пуста. Ничего не забирает и не меняет.
    pub(in crate::vulkan_backend::camera) fn next_output_sensor_timestamp_ns(&self) -> Option<i64> {
        self.entries.front().map(|(_, lease)| lease.sensor_timestamp_ns())
    }

    /// Число удерживаемых лизингов в очереди сейчас.
    pub(in crate::vulkan_backend::camera) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Сколько лизингов было вытеснено переполнением или отпущено как осиротевшие.
    #[allow(dead_code)]
    pub(in crate::vulkan_backend::camera) fn discarded_total(&self) -> u64 {
        self.evicted_total.saturating_add(self.orphaned_released_total)
    }
}

impl<L: ReleasableLease> Drop for LookAheadQueue<L> {
    fn drop(&mut self) {
        let _ = self.clear_and_release();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TestLease {
        id: u64,
        released: Arc<AtomicU64>,
    }

    impl ReleasableLease for TestLease {
        fn release_unused(self) {
            self.released.fetch_add(1, Ordering::Relaxed);
        }

        fn sensor_timestamp_ns(&self) -> i64 {
            i64::try_from(self.id).unwrap_or(i64::MAX) * 1_000
        }
    }

    #[test]
    fn an_empty_window_has_no_next_output() {
        let q: LookAheadQueue<TestLease> = LookAheadQueue::new(3);
        assert_eq!(q.next_output_sensor_timestamp_ns(), None);
    }

    #[test]
    fn fifo_pop_and_orphan_and_overflow_release_all_leases() {
        let released = Arc::new(AtomicU64::new(0));
        let mut q = LookAheadQueue::new(3);
        for id in 1..=4 {
            q.push(
                id,
                TestLease {
                    id,
                    released: Arc::clone(&released),
                },
            );
        }
        // Кадр 1 был вытеснен при переполнении capacity = 3.
        assert_eq!(q.len(), 3);
        assert_eq!(released.load(Ordering::Relaxed), 1);

        // Забираем кадр 3: кадр 2 перед ним считается осиротевшим и возвращается.
        let popped = q.pop_by_id(3).expect("frame 3 present");
        assert_eq!(popped.id, 3);
        assert_eq!(released.load(Ordering::Relaxed), 2);
        assert_eq!(q.discarded_total(), 2);

        // Следующим на выход пойдёт старейший из удержанных.
        assert_eq!(q.next_output_sensor_timestamp_ns(), Some(4_000));
        assert_eq!(q.len(), 1, "вопрос ничего не забирает");

        // Остался кадр 4: drain_all отдаёт его, а clear_and_release при drop не даёт утечки.
        let drained = q.drain_all();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].0, 4);
        drop(drained);
        drop(popped);
        drop(q);
        assert_eq!(released.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn drop_and_clear_release_all_remaining_leases() {
        let released = Arc::new(AtomicU64::new(0));
        {
            let mut q = LookAheadQueue::new(6);
            for id in 0..5 {
                q.push(
                    id,
                    TestLease {
                        id,
                        released: Arc::clone(&released),
                    },
                );
            }
            assert_eq!(q.clear_and_release(), 5);
            assert_eq!(released.load(Ordering::Relaxed), 5);

            for id in 5..8 {
                q.push(
                    id,
                    TestLease {
                        id,
                        released: Arc::clone(&released),
                    },
                );
            }
        }
        assert_eq!(released.load(Ordering::Relaxed), 8);
    }
}
