//! Опознание потока камеры НА ПРИЁМЕ кадра в стабилизатор (sim-04d, пункт 1).
//!
//! # Зачем отдельный счётчик
//! Сессия растит номер поколения потока (`stream_generation`) на ВЫДАЧЕ кадра из очереди «взгляда вперёд»: по нему
//! работают шумодав, мозаика и кодер. Стабилизатор же берёт кадры на ПРИЁМЕ, на глубину окна раньше. Если ключ потока
//! стабилизатора строить из номера сессии, первые кадры новой камеры входят под старым номером, а через глубину
//! очереди номер меняется уже посреди потока: ключ (камера, эпоха) меняется ДВАЖДЫ, и сброс оптической части и
//! памяти выдержки делается дважды (подтверждено журналом с телефона 19.12.2026).
//!
//! # Правило
//! Поток опознаётся по паспорту потока, который кадр несёт с собой: тот же `Arc` — тот же поток, другой `Arc` (или
//! забытый после ухода потока) — новый. Счётчик монотонный на всю жизнь экземпляра стабилизатора: после возврата на
//! ту же камеру ключ `(камера, эпоха)` не повторяет прежний. Забывание ([`IngestStreamTracker::forget_stream`]) стирает
//! только запомненный паспорт, но НЕ обнуляет номер.

use std::sync::Arc;

use camera_contract::frame_passport::StreamPassport;

/// Эпоха потока на приёме стабилизатора: растёт на каждый новый поток, никогда не возвращается назад. Это не
/// `StreamGeneration` сессии (то поколение выдачи).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(in crate::vulkan_backend::camera) struct IngestEpoch(pub u64);

/// Опознаёт смену потока по паспорту принятого кадра и ведёт номер эпохи приёма.
#[derive(Debug, Default)]
pub(super) struct IngestStreamTracker {
    /// Паспорт потока последнего принятого кадра; `None` — потока не было или он ушёл.
    last_stream: Option<Arc<StreamPassport>>,
    /// Номер эпохи последнего принятого кадра; монотонный.
    epoch: IngestEpoch,
}

impl IngestStreamTracker {
    /// Принят кадр потока `stream`: эпоха этого кадра. Новый (по `Arc`) или забытый поток начинает новую эпоху.
    pub(super) fn observe(&mut self, stream: &Arc<StreamPassport>) -> IngestEpoch {
        let same_stream = self
            .last_stream
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, stream));
        if !same_stream {
            self.epoch = IngestEpoch(self.epoch.0.wrapping_add(1));
            self.last_stream = Some(Arc::clone(stream));
        }
        self.epoch
    }

    /// Поток ушёл (сброс очереди «взгляда вперёд»): следующий кадр любого потока начинает новую эпоху. Номер не
    /// обнуляется, иначе после переворота «туда и обратно» ключ повторился бы.
    pub(super) fn forget_stream(&mut self) {
        self.last_stream = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::new_test_stream as new_stream;
    use super::*;

    #[test]
    fn frames_of_one_stream_share_an_epoch_and_a_new_stream_starts_the_next() {
        let mut tracker = IngestStreamTracker::default();
        let (first, second) = (new_stream(), new_stream());
        let epochs = [&first, &first, &first, &second, &second].map(|stream| tracker.observe(stream));
        assert_eq!(
            epochs,
            [
                IngestEpoch(1),
                IngestEpoch(1),
                IngestEpoch(1),
                IngestEpoch(2),
                IngestEpoch(2)
            ]
        );
    }

    #[test]
    fn forgetting_the_stream_starts_a_new_epoch_without_resetting_the_number() {
        let mut tracker = IngestStreamTracker::default();
        let stream = new_stream();
        assert_eq!(tracker.observe(&stream), IngestEpoch(1));
        tracker.forget_stream();
        // Тот же `Arc` после забывания — новая эпоха, а не возврат к единице: ключ не повторяется.
        assert_eq!(tracker.observe(&stream), IngestEpoch(2));
        tracker.forget_stream();
        tracker.forget_stream();
        assert_eq!(tracker.observe(&new_stream()), IngestEpoch(3));
    }
}
