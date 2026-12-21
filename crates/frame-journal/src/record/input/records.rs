//! Новые записи-входы схемы 3: изменения и состояние настроек, рецепт вида, доставка датчиков, действия с привязкой к кадру.
//!
//! Все они пишутся через `JournalSink::emit_base`, то есть при любых слоях (FR108). Записи с произвольной
//! JSON-нагрузкой лежат в основной очереди за `Box`: запись очереди не растёт (тест размера в `record::tests`).

use serde::{Deserialize, Serialize};

use super::anchor::{FrameAnchor, InputCause};
use super::raw_json::RawJsonPayload;
use crate::record::ActionRecord;

/// Одно изменение настройки: путь в дереве настроек и новое значение.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingChangeEntry {
    /// Путь настройки так, как его называет владелец настроек (например, `video.stabilization`).
    pub path: String,
    /// Новое значение: произвольный JSON владельца.
    pub value: RawJsonPayload,
}

/// Изменение настроек приложения (`settings_change`): человек поменял одну или несколько настроек.
///
/// Входом является именно изменение настройки, а не команды, которые из него родились (`flicker_protection`,
/// `metering_period`, `white_resume_rule` — их порождает слой настроек, они не вход).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsChangeRecord {
    pub changes: Vec<SettingChangeEntry>,
}

/// Действующие настройки целиком (`settings_state`): состояние в силе, которое владелец повторяет в начале каждого файла
/// журнала. Снимок несёт настройки с применёнными закрепами запуска и список закрепов (E137), а не копию файла с диска.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsStateRecord {
    /// Дерево действующих настроек: JSON владельца.
    pub settings: RawJsonPayload,
    /// Имена настроек, закреплённых запуском приложения.
    pub pinned: Vec<String>,
    #[serde(skip_serializing_if = "InputCause::is_command")]
    pub cause: InputCause,
}

/// Рецепт вида картинки (`look_recipe`): то, что владелец вида собрал из настроек и пресетов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LookRecipeRecord {
    /// Рецепт: JSON владельца вида.
    pub recipe: RawJsonPayload,
    /// Отпечаток рецепта, если владелец его считает: по нему видно, что рецепт не менялся.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<u64>,
    #[serde(skip_serializing_if = "InputCause::is_command")]
    pub cause: InputCause,
}

/// Потребитель кольца гироскопа, которому доставлены датчики.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorConsumer {
    Stabilizer,
    Denoise,
}

/// Какое окно датчиков получил потребитель на кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorWindow {
    /// Окно целиком: кольцо ничего из него не вытеснило.
    Complete,
    /// Окно урезано: вытеснение кольца съело его начало.
    Truncated,
    /// Окно пусто: ни одного отсчёта.
    Empty,
}

/// Доставка датчиков потребителю на кадре (`sensor_delivery`, E143): до какой метки прочитан гироскоп, какое показание
/// гравитации отдано и было ли окно урезано вытеснением кольца. Без этих меток порт на ПК не знает, какие отсчёты видел
/// потребитель на телефоне в момент кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorDeliveryRecord {
    pub consumer: SensorConsumer,
    /// Кадр, на котором доставлено.
    pub seq: u64,
    pub sensor_ns: i64,
    /// Метка последнего отсчёта гироскопа, отданного потребителю; нет — отсчётов не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gyro_until_ns: Option<i64>,
    /// Метка показания гравитации, которое отдано потребителю; нет — показаний не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gravity_t_ns: Option<i64>,
    pub window: SensorWindow,
}

/// Действие с привязкой к кадру и причиной записи (E135, E136).
///
/// Обёртка вокруг [`ActionRecord`], чтобы прежние места, которые пишут действия без привязки, не менялись: действие с
/// `after = None` и `cause = Command` пишется как раньше простым `BaseRecord::Action`. Поля `after` и `cause` стоят в
/// строке рядом с полями самого действия (`flatten`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AnchoredAction {
    #[serde(flatten)]
    pub action: ActionRecord,
    /// Кадр, который владелец действия последним обработал в момент приёма; нет — владелец кадров не ведёт.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<FrameAnchor>,
    #[serde(skip_serializing_if = "InputCause::is_command")]
    pub cause: InputCause,
}

impl AnchoredAction {
    /// Действие, случившееся сейчас (`cause = Command`), после кадра `after`.
    pub fn after_frame(action: ActionRecord, after: FrameAnchor) -> Self {
        Self {
            action,
            after: Some(after),
            cause: InputCause::Command,
        }
    }

    /// Состояние действия, повторённое в начале файла журнала (`cause = JournalFileStart`).
    pub fn repeated_at_file_start(action: ActionRecord, after: Option<FrameAnchor>) -> Self {
        Self {
            action,
            after,
            cause: InputCause::JournalFileStart,
        }
    }
}
