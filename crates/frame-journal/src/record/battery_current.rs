//! Ток и напряжение батареи раз в секунду: запись основы `battery_current`.
//!
//! Нужна, чтобы сравнивать расход батареи при разных записях (RAW-сцена против обычного видео, 1080p60 против 4K60).
//! `dumpsys battery` на OnePlus обновляет ток раз в 10–20 с и для окон до 19 с негоден, поэтому приложение читает
//! `BatteryManager.CURRENT_NOW` само раз в секунду, пока журнал включён (`flight_recorder::battery_current` приложения).
//!
//! Это отдельный ВИД записи, а не поля в [`super::PowerSampleRecord`]: `power_sample` пишется раз в ~2 с по показанию
//! монитора нагрева, у него обязательный `thermal_status`, и его читает инструмент на ПК (`flight_recorder_power.py`).
//! Новый вид версию схемы журнала не растит (схема остаётся 2): инструмент на ПК неизвестные виды и так принимает.
//!
//! # Знак тока — главная ловушка
//! Знак `CURRENT_NOW` зависит от производителя: по документации Android разряд отрицательный, но многие инвертируют.
//! Поэтому запись хранит ток КАК ОТДАЛА ПЛАТФОРМА (в микроамперах, знак вендора) и, если соглашение о знаке известно
//! (задано конфигом `camera.scenarios.power.discharge_sign`), называет его полем `discharge_sign`. Нет поля — знак не
//! объявлен, и инструмент на ПК определяет его по показаниям на батарее тем же правилом большинства, что и приложение
//! (`detect_discharge_sign`), и называет в выводе, каким способом получил знак. Угадывать знак в самой записи нельзя:
//! 20 ненулевых показаний на батарее при 1 Гц — это 20 с, дольше окна записи.
//!
//! «Нет значения» — отсутствие поля, а не ноль: 0 мкА и 0 мВ — настоящие значения, а `Long.MIN_VALUE` платформы
//! (свойство не поддержано) в записи поля не оставляет.

use serde::{Deserialize, Serialize};

use super::power::{ChargingState, PowerSource};

/// Соглашение о знаке `CURRENT_NOW` (как у `shell_contract::power::DischargeSign`, но свой тип: crate журнала не знает
/// оболочку). Слова — часть формата записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrentSignConvention {
    /// Как в документации Android: ток в батарею положительный, разряд — отрицательный.
    NegativeWhenDischarging,
    /// Инвертировано производителем: разряд — положительный.
    PositiveWhenDischarging,
}

/// Показание тока и напряжения батареи (раз в секунду, пока журнал включён).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BatteryCurrentRecord {
    /// Ток батареи, мкА, со знаком производителя ([`CurrentSignConvention`]); нет поля — платформа ток не дала.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_ua: Option<i64>,
    /// Соглашение о знаке тока, если оно известно приложению; нет поля — знак не объявлен (определяет инструмент).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discharge_sign: Option<CurrentSignConvention>,
    /// Напряжение батареи, мВ; нет поля — платформа не дала.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voltage_mv: Option<u32>,
    /// Температура батареи, десятые доли °C; нет поля — платформа не дала.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_temp_dc: Option<i16>,
    /// Идёт ли заряд.
    pub charging: ChargingState,
    /// Откуда питание (на внешнем питании ток батареи — разность зарядки и потребления, сравнивать нельзя).
    pub power_source: PowerSource,
}
