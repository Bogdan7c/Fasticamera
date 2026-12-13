//! Встроенные (без кучи) контейнеры горячих записей: массив с длиной и короткая строка.
//!
//! Горячая запись обязана быть значением фиксированного размера (`Copy`, без `Vec`/`String`): так отдача записи на
//! полосу — копирование памяти без аллокации. Переменную длину выражаем «ёмкость + занятая длина»; в JSON пишется
//! только занятая часть. Превышение ёмкости — явная ошибка, а не молчаливая обрезка.

use std::fmt;
use std::marker::PhantomData;

use serde::Deserialize;
use serde::de::{Deserializer, Error as DeError, SeqAccess, Visitor};
use serde::ser::{Serialize, Serializer};

use super::error::{CapacityExceeded, TextTooLong};
use super::scalar::{ReadScalar, RecordScalar, WriteScalar};

/// Массив чисел ёмкости `CAPACITY` с занятой длиной. Пишется как обычный JSON-массив из занятой части.
#[derive(Clone, Copy)]
pub struct BoundedSeq<T: RecordScalar, const CAPACITY: usize> {
    len: usize,
    items: [T; CAPACITY],
}

impl<T: RecordScalar, const CAPACITY: usize> BoundedSeq<T, CAPACITY> {
    /// Ёмкость: сколько чисел помещается.
    pub const CAPACITY: usize = CAPACITY;

    /// Пустой массив.
    pub fn empty() -> Self {
        Self {
            len: 0,
            items: [T::default(); CAPACITY],
        }
    }

    /// Копирует числа в массив; не помещаются — [`CapacityExceeded`] (обрезки нет).
    pub fn new(values: &[T]) -> Result<Self, CapacityExceeded> {
        if values.len() > CAPACITY {
            return Err(CapacityExceeded {
                capacity: CAPACITY,
                requested: values.len(),
            });
        }
        let mut seq = Self::empty();
        seq.items[..values.len()].copy_from_slice(values);
        seq.len = values.len();
        Ok(seq)
    }

    /// Занятая часть.
    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len]
    }

    /// Сколько чисел занято.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Пуст ли массив.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<T: RecordScalar, const CAPACITY: usize> Default for BoundedSeq<T, CAPACITY> {
    fn default() -> Self {
        Self::empty()
    }
}

/// Равенство по занятой части: хвост за длиной значения не имеет.
impl<T: RecordScalar + PartialEq, const CAPACITY: usize> PartialEq for BoundedSeq<T, CAPACITY> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: RecordScalar + fmt::Debug, const CAPACITY: usize> fmt::Debug for BoundedSeq<T, CAPACITY> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_list().entries(self.as_slice()).finish()
    }
}

impl<T: RecordScalar, const CAPACITY: usize> Serialize for BoundedSeq<T, CAPACITY> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.as_slice().iter().map(|value| WriteScalar(*value)))
    }
}

impl<'de, T: RecordScalar, const CAPACITY: usize> Deserialize<'de> for BoundedSeq<T, CAPACITY> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(BoundedSeqVisitor::<T, CAPACITY>(PhantomData))
    }
}

/// Посетитель «до `CAPACITY` чисел»; больше — ошибка, а не обрезка.
struct BoundedSeqVisitor<T, const CAPACITY: usize>(PhantomData<T>);

impl<'de, T: RecordScalar, const CAPACITY: usize> Visitor<'de> for BoundedSeqVisitor<T, CAPACITY> {
    type Value = BoundedSeq<T, CAPACITY>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "an array of at most {CAPACITY} numbers")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Self::Value, A::Error> {
        let mut seq = BoundedSeq::<T, CAPACITY>::empty();
        while let Some(ReadScalar(value)) = sequence.next_element::<ReadScalar<T>>()? {
            if seq.len == CAPACITY {
                return Err(A::Error::invalid_length(CAPACITY + 1, &self));
            }
            seq.items[seq.len] = value;
            seq.len += 1;
        }
        Ok(seq)
    }
}

/// Короткая строка фиксированной ёмкости (идентификатор камеры). Пишется как JSON-строка.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct InlineText<const CAPACITY: usize> {
    len: u8,
    bytes: [u8; CAPACITY],
}

impl<const CAPACITY: usize> InlineText<CAPACITY> {
    /// Копирует строку; длиннее ёмкости — [`TextTooLong`] (обрезки нет).
    pub fn new(text: &str) -> Result<Self, TextTooLong> {
        // `len` — один байт, поэтому ёмкость не может превышать 255; это проверяется при сборке.
        const { assert!(CAPACITY <= u8::MAX as usize) };
        let source = text.as_bytes();
        if source.len() > CAPACITY {
            return Err(TextTooLong {
                capacity: CAPACITY,
                requested: source.len(),
            });
        }
        let mut bytes = [0u8; CAPACITY];
        bytes[..source.len()].copy_from_slice(source);
        // Длина не больше `CAPACITY <= 255`, проверено выше.
        Ok(Self {
            len: source.len() as u8,
            bytes,
        })
    }

    /// Текст. Внутри всегда лежат байты целой UTF-8 строки (их туда кладёт только [`Self::new`]).
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl<const CAPACITY: usize> Default for InlineText<CAPACITY> {
    fn default() -> Self {
        Self {
            len: 0,
            bytes: [0u8; CAPACITY],
        }
    }
}

impl<const CAPACITY: usize> fmt::Debug for InlineText<CAPACITY> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), formatter)
    }
}

impl<const CAPACITY: usize> Serialize for InlineText<CAPACITY> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de, const CAPACITY: usize> Deserialize<'de> for InlineText<CAPACITY> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        Self::new(&text).map_err(D::Error::custom)
    }
}
