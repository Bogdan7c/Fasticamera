//! JSON-нагрузка записи, которая идёт в строку журнала как есть (а не строкой с экранированием).

use std::fmt;

use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use thiserror::Error;

/// Текст не является ровно одним значением JSON.
#[derive(Debug, Error)]
#[error("payload is not a single JSON value: {0}")]
pub struct InvalidJsonPayload(#[from] serde_json::Error);

/// Готовый JSON-фрагмент: хранится текстом, в строку журнала попадает без разбора и без перепечатки.
///
/// Почему не `serde_json::Value`: настройки и рецепт вида приходят от владельца уже сериализованными его собственным
/// кодом (числа с плавающей точкой печатаются как у владельца, порядок ключей — как у владельца). `Value` перепечатал бы
/// их по-своему (`f32` расширился бы до `f64`, порядок ключей мог бы смениться), и вход, записанный журналом, отличался бы
/// от входа, который видело приложение. Фрагмент лежит в куче за указателем, поэтому запись очереди не растёт.
#[derive(Clone)]
pub struct RawJsonPayload(Box<RawValue>);

impl RawJsonPayload {
    /// Из готового текста JSON. Пробелы по краям отбрасываются; не-JSON или несколько значений — ошибка.
    pub fn from_json_text(text: &str) -> Result<Self, InvalidJsonPayload> {
        Ok(Self(RawValue::from_string(text.trim().to_owned())?))
    }

    /// Из любого сериализуемого значения (владелец отдаёт свой тип, журнал его не знает).
    pub fn from_serializable<T: Serialize + ?Sized>(value: &T) -> Result<Self, InvalidJsonPayload> {
        Ok(Self(serde_json::value::to_raw_value(value)?))
    }

    /// Текст JSON-фрагмента.
    pub fn as_json_text(&self) -> &str {
        self.0.get()
    }
}

impl PartialEq for RawJsonPayload {
    /// Равенство по тексту: два фрагмента равны, если напечатаны одинаково.
    fn eq(&self, other: &Self) -> bool {
        self.as_json_text() == other.as_json_text()
    }
}

impl Eq for RawJsonPayload {}

impl fmt::Debug for RawJsonPayload {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("RawJsonPayload")
            .field(&self.as_json_text())
            .finish()
    }
}

impl Serialize for RawJsonPayload {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}
