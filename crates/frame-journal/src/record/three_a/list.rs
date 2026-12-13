//! Короткий список записей фиксированной ёмкости без кучи (поправки ручных значений в запросе экспозиции).
//!
//! Нужен там, где в записи лежит несколько СТРУКТУР (числовые массивы покрывает `BoundedSeq` слоя `stabilization`).
//! Ёмкость задана типом: переполнение — ошибка сборки записи ([`CapacityExceeded`]), а не молчаливая обрезка.

use std::fmt;

use serde::de::Error as DeError;
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::record::CapacityExceeded;

/// Список из не более чем `CAPACITY` элементов. Пишется как JSON-массив только занятых элементов.
#[derive(Clone, Copy, PartialEq)]
pub struct InlineList<T: Copy, const CAPACITY: usize> {
    len: u8,
    items: [Option<T>; CAPACITY],
}

impl<T: Copy, const CAPACITY: usize> InlineList<T, CAPACITY> {
    /// Пустой список.
    pub const fn new() -> Self {
        // Длина — один байт, поэтому ёмкость не может превышать 255; проверяется при сборке.
        const { assert!(CAPACITY <= u8::MAX as usize) };
        Self {
            len: 0,
            items: [None; CAPACITY],
        }
    }

    /// Список из элементов; больше ёмкости — [`CapacityExceeded`] (обрезки нет).
    pub fn from_items(items: &[T]) -> Result<Self, CapacityExceeded> {
        let mut list = Self::new();
        for item in items {
            list.push(*item)?;
        }
        Ok(list)
    }

    /// Добавляет элемент в конец; список полон — [`CapacityExceeded`] (список не меняется).
    pub fn push(&mut self, item: T) -> Result<(), CapacityExceeded> {
        let slot = usize::from(self.len);
        if slot >= CAPACITY {
            return Err(CapacityExceeded {
                capacity: CAPACITY,
                requested: slot + 1,
            });
        }
        self.items[slot] = Some(item);
        // Не больше `CAPACITY <= 255`, проверено выше.
        self.len += 1;
        Ok(())
    }

    /// Сколько элементов в списке.
    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    /// Пуст ли список.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Элементы по порядку добавления.
    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        self.items[..usize::from(self.len)].iter().filter_map(|item| *item)
    }
}

impl<T: Copy, const CAPACITY: usize> Default for InlineList<T, CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + fmt::Debug, const CAPACITY: usize> fmt::Debug for InlineList<T, CAPACITY> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

impl<T: Copy + Serialize, const CAPACITY: usize> Serialize for InlineList<T, CAPACITY> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.len()))?;
        for item in self.iter() {
            sequence.serialize_element(&item)?;
        }
        sequence.end()
    }
}

impl<'de, T: Copy + Deserialize<'de>, const CAPACITY: usize> Deserialize<'de> for InlineList<T, CAPACITY> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Чтение — не горячий путь: промежуточный `Vec` допустим.
        let items = Vec::<T>::deserialize(deserializer)?;
        Self::from_items(&items).map_err(D::Error::custom)
    }
}
