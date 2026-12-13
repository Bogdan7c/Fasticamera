//! Числа записей слоя `stabilization`: правило «не число» и три `serde`-модуля для полей записей.
//!
//! Правило (выбор сессии 03, закреплён тестами): число, которое не конечно (`NaN`, `±Inf`), в журнал НЕ попадает.
//! На его месте пишется JSON `null` — «нет значения». При чтении `null` в обязательном числе даёт `NaN` (запись
//! читается целиком, а ПК-повтор видит ту же «не число»: стабилизатор отвергает и `NaN`, и `Inf` одинаково), а в
//! необязательном числе — `None`. Знак бесконечности при этом теряется: журнал — наблюдатель, а не архив
//! арифметики.
//!
//! Почему не отказ в записи: самые нужные записи — именно те, где что-то пошло не так (`coverage: non_finite`,
//! деградировавший кадр). Отказ стёр бы их, оставив лишь счётчик потери; `null` оставляет запись и показывает,
//! какое число испорчено.
//!
//! Конечные числа читаются теми же битами, что записаны (`serde_json` с `float_roundtrip`, печать `ryu`).

use std::fmt;
use std::marker::PhantomData;

use serde::Deserialize;
use serde::de::{Deserializer, Error as DeError, SeqAccess, Visitor};
use serde::ser::{Serialize, Serializer};

/// Число записи журнала: умеет писаться по правилу «не число → `null`» и читаться обратно.
///
/// Реализовано для `f32`, `f64` и `i64`. Трейт открыт, потому что его требуют публичные ёмкостные массивы
/// ([`super::BoundedSeq`]); своих реализаций вне crate не предполагается.
pub trait RecordScalar: Copy + Default + 'static {
    /// Пишет значение; нечисло — `null`.
    fn write<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error>;
    /// Читает значение; `null` — «не число» (для целых `null` — ошибка).
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error>;
}

impl RecordScalar for f64 {
    fn write<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.is_finite() {
            serializer.serialize_f64(self)
        } else {
            serializer.serialize_none()
        }
    }

    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<f64>::deserialize(deserializer)?.unwrap_or(f64::NAN))
    }
}

impl RecordScalar for f32 {
    fn write<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.is_finite() {
            serializer.serialize_f32(self)
        } else {
            serializer.serialize_none()
        }
    }

    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<f32>::deserialize(deserializer)?.unwrap_or(f32::NAN))
    }
}

impl RecordScalar for i64 {
    fn write<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self)
    }

    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        i64::deserialize(deserializer)
    }
}

/// Обёртка «записать число по правилу» для элементов последовательностей.
pub(crate) struct WriteScalar<T>(pub T);

impl<T: RecordScalar> Serialize for WriteScalar<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.write(serializer)
    }
}

/// Обёртка «прочитать число по правилу» для элементов последовательностей.
pub(crate) struct ReadScalar<T>(pub T);

impl<'de, T: RecordScalar> Deserialize<'de> for ReadScalar<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::read(deserializer).map(Self)
    }
}

/// `#[serde(with = ".../number")]` — одно обязательное число.
pub(crate) mod number {
    use super::{Deserializer, RecordScalar, Serializer};

    pub(crate) fn serialize<T: RecordScalar, S: Serializer>(value: &T, serializer: S) -> Result<S::Ok, S::Error> {
        value.write(serializer)
    }

    pub(crate) fn deserialize<'de, T: RecordScalar, D: Deserializer<'de>>(deserializer: D) -> Result<T, D::Error> {
        T::read(deserializer)
    }
}

/// `#[serde(with = ".../number_option")]` — необязательное число (вместе с `default` и `skip_serializing_if`).
/// `Some(нечисло)` пишется как `null` и читается как `None`.
pub(crate) mod number_option {
    use super::{Deserialize, Deserializer, RecordScalar, Serializer};

    pub(crate) fn serialize<T: RecordScalar, S: Serializer>(
        value: &Option<T>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(number) => number.write(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        T: RecordScalar + Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Option::<T>::deserialize(deserializer)
    }
}

/// `#[serde(with = ".../number_array")]` — массив фиксированной длины из обязательных чисел.
///
/// Встроенный `serde` умеет массивы только до 32 элементов, а нечисло в элементе ему не по правилу. При чтении
/// ровно `N` элементов: меньше или больше — ошибка длины.
pub(crate) mod number_array {
    use super::{ArrayVisitor, Deserializer, RecordScalar, Serializer, WriteScalar};

    pub(crate) fn serialize<T: RecordScalar, S: Serializer, const N: usize>(
        values: &[T; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(values.iter().map(|value| WriteScalar(*value)))
    }

    pub(crate) fn deserialize<'de, T: RecordScalar, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<[T; N], D::Error> {
        deserializer.deserialize_seq(ArrayVisitor::<T, N>(std::marker::PhantomData))
    }
}

/// Посетитель «ровно `N` чисел».
pub(super) struct ArrayVisitor<T, const N: usize>(pub PhantomData<T>);

impl<'de, T: RecordScalar, const N: usize> Visitor<'de> for ArrayVisitor<T, N> {
    type Value = [T; N];

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "an array of exactly {N} numbers")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<[T; N], A::Error> {
        let mut values = [T::default(); N];
        for (index, slot) in values.iter_mut().enumerate() {
            match sequence.next_element::<ReadScalar<T>>()? {
                Some(ReadScalar(value)) => *slot = value,
                None => return Err(A::Error::invalid_length(index, &self)),
            }
        }
        if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
            return Err(A::Error::invalid_length(N + 1, &self));
        }
        Ok(values)
    }
}
