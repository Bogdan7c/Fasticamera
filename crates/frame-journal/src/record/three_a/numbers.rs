//! Правило чисел для записей слоёв 3A: то же, что у слоя `stabilization` («не число → `null`»), в одном месте.
//!
//! Модули нужны для атрибута `#[serde(with = "…")]`:
//! - [`number`] — одно обязательное число (`f32`/`f64`/`i64`);
//! - [`number_option`] — необязательное число (с `default` и `skip_serializing_if = "Option::is_none"`);
//! - [`array`] — массив фиксированной длины из обязательных чисел;
//! - [`array_option`] — необязательный массив фиксированной длины (с `default` и `skip_serializing_if`).
//!
//! Нечисло (`NaN`, `±Inf`) пишется как `null` и читается как `NaN` (обязательное число) или как «нет значения»
//! (необязательное). Запись при этом остаётся целиком: самые нужные записи — те, где что-то пошло не так.

use crate::record::stabilization::scalar::{ReadScalar, RecordScalar, WriteScalar};
pub(crate) use crate::record::stabilization::scalar::{number, number_array as array, number_option};

/// `#[serde(with = ".../array_option")]` — необязательный массив из `N` чисел. `None` не пишется (см.
/// `skip_serializing_if`); при чтении `null` и отсутствие поля дают `None`, а длина не `N` — ошибку.
pub(crate) mod array_option {
    use serde::de::Error as DeError;
    use serde::{Deserialize, Deserializer, Serializer};

    use super::{ReadScalar, RecordScalar, WriteScalar};

    pub(crate) fn serialize<T: RecordScalar, S: Serializer, const N: usize>(
        values: &Option<[T; N]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match values {
            Some(values) => serializer.collect_seq(values.iter().map(|value| WriteScalar(*value))),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, T: RecordScalar, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<Option<[T; N]>, D::Error> {
        // Чтение — не горячий путь (инструмент и тесты), поэтому промежуточный `Vec` допустим.
        let Some(items) = Option::<Vec<ReadScalar<T>>>::deserialize(deserializer)? else {
            return Ok(None);
        };
        if items.len() != N {
            return Err(D::Error::invalid_length(
                items.len(),
                &"an array of the expected length",
            ));
        }
        let mut values = [T::default(); N];
        for (slot, ReadScalar(value)) in values.iter_mut().zip(items) {
            *slot = value;
        }
        Ok(Some(values))
    }
}
