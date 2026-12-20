//! Ограниченная кольцевая очередь `look-ahead` лизингов без копирования пикселей (`Zero-Copy`).
//!
//! Хранит входящие [`raw_frame_stream::RawFrameLease`] на время буферизации стабилизатора (4–6 кадров),
//! гарантируя:
//! * строгую выдачу парного лизинга по `frame_id`;
//! * явный возврат просроченных, вытесненных или неотправленных лизингов через [`ReleasableLease::release_unused`];
//! * нулевую утечку при остановке, ошибке или аварийном сбросе (`Drop`);
//! * **имя каждого отпущенного кадра**: каждый путь, которым очередь отпускает лизинг без выдачи (вытеснение, сирота,
//!   сброс), возвращает ключ кадра [`QueuedFrameKey`] (`seq` и метку сенсора), чтобы вызывающий записал в журнал, какой
//!   именно кадр выброшен. Молча отпускает только `Drop` (очередь умирает, журнал уже не спросить).

use std::collections::VecDeque;

use raw_frame_stream::RawFrameLease;

/// Ключ кадра в журнале: номер кадра потока и метка сенсора. По нему связываются `camera_frame`, `video_step`,
/// `frame_lost` и `frame_discarded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct QueuedFrameKey {
    pub seq: u64,
    pub sensor_ns: i64,
}

/// Контракт лизинга, который может быть возвращён производителю без чтения на GPU.
pub(in crate::vulkan_backend::camera) trait ReleasableLease {
    fn release_unused(self);

    /// Ключ кадра, который держит лизинг: очередь по нему называет отпущенные кадры и отвечает, какой кадр выйдет
    /// следующим (по метке сенсора).
    fn frame_key(&self) -> QueuedFrameKey;
}

impl ReleasableLease for RawFrameLease {
    fn release_unused(self) {
        RawFrameLease::release_unused(self);
    }

    fn frame_key(&self) -> QueuedFrameKey {
        QueuedFrameKey {
            seq: self.passport().sequence.0,
            sensor_ns: self.passport().sensor_timestamp.as_nanos(),
        }
    }
}

/// Выданный лизинг и кадры, которые очередь отпустила, чтобы до него дойти (сироты).
pub(in crate::vulkan_backend::camera) struct PoppedLease<L> {
    pub lease: L,
    /// Более старые записи перед выданной: стабилизатор их не выдал и уже не выдаст.
    pub orphaned: Vec<QueuedFrameKey>,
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
    /// лизинг с явным возвратом камере (`release_unused`). Возвращает ключи вытесненных кадров (пусто — переполнения
    /// не было).
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn push(&mut self, frame_id: u64, lease: L) -> Vec<QueuedFrameKey> {
        let mut evicted = Vec::new();
        if self.capacity == 0 {
            evicted.push(lease.frame_key());
            lease.release_unused();
            self.evicted_total = self.evicted_total.saturating_add(1);
            return evicted;
        }
        while self.entries.len() >= self.capacity {
            if let Some((_, oldest)) = self.entries.pop_front() {
                evicted.push(oldest.frame_key());
                oldest.release_unused();
                self.evicted_total = self.evicted_total.saturating_add(1);
            }
        }
        self.entries.push_back((frame_id, lease));
        evicted
    }

    /// Забирает лизинг, соответствующий `frame_id`.
    ///
    /// Все более старые осиротевшие записи перед `frame_id` возвращаются через `release_unused`,
    /// чтобы ни один лизинг не завис в очереди; их ключи отдаются в [`PoppedLease::orphaned`].
    pub(in crate::vulkan_backend::camera) fn pop_by_id(&mut self, frame_id: u64) -> Option<PoppedLease<L>> {
        let pos = self.entries.iter().position(|(id, _)| *id == frame_id)?;
        let mut orphaned = Vec::with_capacity(pos);
        for _ in 0..pos {
            if let Some((_, orphan)) = self.entries.pop_front() {
                orphaned.push(orphan.frame_key());
                orphan.release_unused();
                self.orphaned_released_total = self.orphaned_released_total.saturating_add(1);
            }
        }
        self.entries
            .pop_front()
            .map(|(_, lease)| PoppedLease { lease, orphaned })
    }

    /// Извлекает все оставшиеся записи в порядке FIFO (используется для хвоста `flush`).
    #[allow(dead_code)]
    pub(in crate::vulkan_backend::camera) fn drain_all(&mut self) -> Vec<(u64, L)> {
        self.entries.drain(..).collect()
    }

    /// Возвращает все оставшиеся лизинги через `release_unused` и отдаёт ключи освобождённых кадров (по порядку).
    pub(in crate::vulkan_backend::camera) fn clear_and_release(&mut self) -> Vec<QueuedFrameKey> {
        let mut released = Vec::with_capacity(self.entries.len());
        while let Some((_, lease)) = self.entries.pop_front() {
            released.push(lease.frame_key());
            lease.release_unused();
        }
        released
    }

    /// Метка сенсора (нс) кадра, который очередь выдаст на выход следующим (старейший удержанный); `None` — очередь
    /// пуста. Ничего не забирает и не меняет.
    pub(in crate::vulkan_backend::camera) fn next_output_sensor_timestamp_ns(&self) -> Option<i64> {
        self.entries.front().map(|(_, lease)| lease.frame_key().sensor_ns)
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
    /// Очередь умирает: лизинги возвращаются камере, а имена кадров уже некому отдать. Живой стабилизатор перед
    /// смертью обязан сбросить очередь через `abort_and_release` (там ключи уходят в журнал).
    fn drop(&mut self) {
        let _unnamed = self.clear_and_release();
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

        fn frame_key(&self) -> QueuedFrameKey {
            QueuedFrameKey {
                seq: self.id,
                sensor_ns: i64::try_from(self.id).unwrap_or(i64::MAX) * 1_000,
            }
        }
    }

    #[test]
    fn an_empty_window_has_no_next_output() {
        let q: LookAheadQueue<TestLease> = LookAheadQueue::new(3);
        assert_eq!(q.next_output_sensor_timestamp_ns(), None);
    }

    fn lease(id: u64, released: &Arc<AtomicU64>) -> TestLease {
        TestLease {
            id,
            released: Arc::clone(released),
        }
    }

    fn key(id: u64) -> QueuedFrameKey {
        QueuedFrameKey {
            seq: id,
            sensor_ns: i64::try_from(id).unwrap_or(i64::MAX) * 1_000,
        }
    }

    #[test]
    fn fifo_pop_and_orphan_and_overflow_release_all_leases_and_name_them() {
        let released = Arc::new(AtomicU64::new(0));
        let mut q = LookAheadQueue::new(3);
        let mut evicted = Vec::new();
        for id in 1..=4 {
            evicted.extend(q.push(id, lease(id, &released)));
        }
        // Кадр 1 был вытеснен при переполнении capacity = 3, и очередь назвала его.
        assert_eq!(evicted, vec![key(1)]);
        assert_eq!(q.len(), 3);
        assert_eq!(released.load(Ordering::Relaxed), 1);

        // Забираем кадр 3: кадр 2 перед ним считается осиротевшим, возвращается и назван.
        let popped = q.pop_by_id(3).expect("frame 3 present");
        assert_eq!(popped.lease.id, 3);
        assert_eq!(popped.orphaned, vec![key(2)]);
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
    fn a_zero_capacity_queue_names_the_frame_it_refuses() {
        let released = Arc::new(AtomicU64::new(0));
        let mut q = LookAheadQueue::new(0);
        assert_eq!(q.push(7, lease(7, &released)), vec![key(7)]);
        assert_eq!(released.load(Ordering::Relaxed), 1);
        assert_eq!(q.len(), 0);
    }

    #[test]
    fn popping_an_absent_id_changes_nothing() {
        let released = Arc::new(AtomicU64::new(0));
        let mut q = LookAheadQueue::new(3);
        let _ = q.push(1, lease(1, &released));
        assert!(q.pop_by_id(99).is_none());
        assert_eq!((q.len(), released.load(Ordering::Relaxed)), (1, 0));
    }

    #[test]
    fn drop_and_clear_release_all_remaining_leases_and_clear_names_them_in_order() {
        let released = Arc::new(AtomicU64::new(0));
        {
            let mut q = LookAheadQueue::new(6);
            for id in 0..5 {
                let _ = q.push(id, lease(id, &released));
            }
            assert_eq!(q.clear_and_release(), (0..5).map(key).collect::<Vec<_>>());
            assert_eq!(released.load(Ordering::Relaxed), 5);

            for id in 5..8 {
                let _ = q.push(id, lease(id, &released));
            }
        }
        assert_eq!(released.load(Ordering::Relaxed), 8);
    }
}
