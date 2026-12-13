//! `stab_config`: настройки стабилизатора его собственной формой (E32).
//!
//! Журнал не понимает настройки: стабилизатор отдаёт их уже готовым JSON-объектом (`serde`-форма
//! `StabilizerConfigSpec`), журнал вкладывает его в строку как есть. Повтор на ПК разбирает `spec` тем же типом.
//!
//! Почему `serde_json::Value`, а не `RawValue`: `RawValue` не читается из буфера, который `serde` строит для
//! записей с тегом `k` и `flatten` метки времени, — запись пришлось бы читать вручную. `Value` проверен
//! конструктором (всегда объект, всегда один строкой), переживает чтение теми же типами и не даёт мусору
//! испортить строку журнала. Цена — ключи объекта лежат отсортированными; для разбора по типу это неважно.
//! Запись редкая (при создании стабилизатора и при старте записи), аллокация допустима.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::StabRecordError;
use super::vocab::{StabConfigReason, StabMode};

/// Настройки стабилизатора как JSON-объект.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value")]
pub struct StabSpecJson(Value);

impl StabSpecJson {
    /// Готовый JSON-объект. Не объект (число, строка, `null`, массив) — [`StabRecordError::SpecNotObject`].
    pub fn from_value(value: Value) -> Result<Self, StabRecordError> {
        if value.is_object() {
            Ok(Self(value))
        } else {
            Err(StabRecordError::SpecNotObject)
        }
    }

    /// Собирает объект из сериализуемых настроек (`StabilizerConfigSpec` и подобные).
    pub fn from_serializable<T: Serialize + ?Sized>(spec: &T) -> Result<Self, StabRecordError> {
        let value =
            serde_json::to_value(spec).map_err(|error| StabRecordError::SpecNotSerializable(error.to_string()))?;
        Self::from_value(value)
    }

    /// Объект настроек: из него `serde_json::from_value` строит тип настроек стабилизатора.
    pub fn as_value(&self) -> &Value {
        &self.0
    }
}

impl TryFrom<Value> for StabSpecJson {
    type Error = StabRecordError;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        Self::from_value(value)
    }
}

/// Запись `stab_config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StabConfigRecord {
    /// Номер экземпляра стабилизатора за жизнь потока рендера.
    pub instance: u32,
    pub reason: StabConfigReason,
    /// Версия алгоритма стабилизатора (константа его crate-а).
    pub algorithm_version: u32,
    pub mode: StabMode,
    /// Сколько кадров будущего разрешено держать.
    pub look_ahead_frames: u32,
    /// Бюджет задержки look-ahead, нс.
    pub latency_budget_ns: i64,
    /// Собственная форма настроек стабилизатора.
    pub spec: StabSpecJson,
}
