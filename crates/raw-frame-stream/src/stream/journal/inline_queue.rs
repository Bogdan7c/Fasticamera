//! Короткая очередь без кучи: первые `CAPACITY` значений лежат в массиве на стеке, остальные уходят в `Vec`.
//!
//! Нужна копилке записей журнала ([`super::DeferredJournal`]): обычный кадр даёт пару записей, и куча на горячем
//! пути потока камеры недопустима. Куча требуется, только если один вызов хаба публикует пачку кадров — тогда
//! запись не теряется, а уходит в `overflow` (редкий путь).

/// Очередь значений: стек сначала, потом куча; порядок вставки сохраняется.
///
/// `Copy` не требуется: с схемы 3 запись основы журнала может держать данные за указателем (`Box` у входов
/// настроек и вида картинки), а очередь значения только перекладывает (`Option::take`), не копируя.
pub(super) struct InlineQueue<T, const CAPACITY: usize> {
    /// Первые значения; занято `inline_len` ячеек.
    inline: [Option<T>; CAPACITY],
    inline_len: usize,
    /// Значения сверх `CAPACITY`: память нужна только на пути пачки публикаций.
    overflow: Vec<T>,
}

impl<T, const CAPACITY: usize> Default for InlineQueue<T, CAPACITY> {
    fn default() -> Self {
        Self {
            // `[None; CAPACITY]` требует `Copy` у `T`; `from_fn` строит те же пустые ячейки без этого требования.
            inline: std::array::from_fn(|_| None),
            inline_len: 0,
            overflow: Vec::new(),
        }
    }
}

impl<T, const CAPACITY: usize> InlineQueue<T, CAPACITY> {
    /// Кладёт значение в конец: в массив, пока есть место, иначе в кучу.
    pub(super) fn push(&mut self, value: T) {
        match self.inline.get_mut(self.inline_len) {
            Some(slot) => {
                *slot = Some(value);
                self.inline_len += 1;
            }
            None => self.overflow.push(value),
        }
    }

    /// Отдаёт накопленное в порядке вставки и опустошает очередь (повторный вызов — no-op).
    pub(super) fn drain(&mut self, mut visit: impl FnMut(T)) {
        for slot in self.inline.iter_mut().take(self.inline_len) {
            if let Some(value) = slot.take() {
                visit(value);
            }
        }
        self.inline_len = 0;
        for value in self.overflow.drain(..) {
            visit(value);
        }
    }

    /// Сколько значений ждёт отдачи.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inline_len + self.overflow.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drained(queue: &mut InlineQueue<u32, 2>) -> Vec<u32> {
        let mut values = Vec::new();
        queue.drain(|value| values.push(value));
        values
    }

    #[test]
    fn values_come_back_in_insertion_order_across_the_stack_and_heap_boundary() {
        let mut queue = InlineQueue::<u32, 2>::default();
        for value in 1..=5 {
            queue.push(value);
        }
        assert_eq!(queue.len(), 5);
        assert_eq!(drained(&mut queue), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_drained_queue_is_empty_and_reusable() {
        let mut queue = InlineQueue::<u32, 2>::default();
        queue.push(7);
        assert_eq!(drained(&mut queue), [7]);
        assert_eq!(queue.len(), 0);
        assert!(drained(&mut queue).is_empty(), "повторная отдача ничего не отдаёт");
        queue.push(8);
        assert_eq!(drained(&mut queue), [8]);
    }

    #[test]
    fn staying_within_the_capacity_never_touches_the_heap() {
        let mut queue = InlineQueue::<u32, 2>::default();
        queue.push(1);
        queue.push(2);
        assert_eq!(queue.overflow.capacity(), 0, "в пределах ёмкости куча не выделяется");
    }
}
