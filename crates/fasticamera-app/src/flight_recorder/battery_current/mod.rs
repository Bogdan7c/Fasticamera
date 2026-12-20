//! Ток и напряжение батареи в журнале (`battery_current`, доприёмка `sim-04`): раз в секунду, пока журнал включён.
//!
//! Зачем: сравнить расход батареи у RAW-сцены и обычного видео (1080p60, 4K60). `dumpsys battery` на OnePlus обновляет
//! ток раз в 10–20 с и для окон до 19 с негоден, поэтому приложение читает `BatteryManager.CURRENT_NOW` само.
//!
//! # Кто чем владеет
//! * [`BatteryCurrentSampler`] — владелец чтения: держит источник показаний, свой поток чтения и счётчики. Журнал
//!   включился — поток запускается, журнал выключился — поток сам выходит. Больше этим никто не занимается.
//! * [`mapping`] — единственное место, где показание оболочки становится записью журнала.
//! * [`config`] — период чтения (`flight_recorder.battery_current.period_ms`, умолчание 1 с).
//! * Единица и знак тока — свойство устройства, их задаёт секция `camera.scenarios.power`
//!   ([`DeviceCurrentConvention`]); второй копии правил нет.
//!
//! # Инварианты
//! * Журнал выключен — ни потока, ни вызовов платформы: ноль работы. Включился — первое чтение сразу, дальше по
//!   сетке периода. Выключился — поток выходит не позже чем через один период и до этого читает не больше раза.
//! * Читает СВОЙ поток `fasticamera-journal-current`: поток маршрутизатора, камеры и рендера не блокируется ни на
//!   чтении (binder), ни на замках.
//! * Датчик батареи НЕ занимается: источник — [`BatterySampleSource`] (одно чтение «сейчас»), а не подписка
//!   [`PowerSource`](shell_contract::power::PowerSource) с эксклюзивной заявкой. Сценарии замера тока
//!   (`viewfinder-endurance`, `video-probe` и другие) берут свою подписку независимо от журнала и не получают
//!   `AlreadySampling`, в каком бы порядке ни стартовали.
//! * Знак тока приложение не угадывает: ток пишется как отдала платформа, соглашение — только если оно задано
//!   конфигом (см. `frame_journal::record::BatteryCurrentRecord`).
//! * Неизвестное поле — «нет значения», не ноль. Сбой чтения записи не даёт: он считается, пишется в лог (не на
//!   каждый повтор) и виден в журнале как дыра в отсчётах.

mod config;
mod mapping;
mod sampler;
mod worker;

pub use config::{BatteryCurrentConfig, BatteryCurrentConfigError, BatteryCurrentSection};
pub use sampler::{BatteryCurrentCounters, BatteryCurrentSampler, BatteryCurrentSettings};

use shell_contract::power::{CurrentNowUnit, DischargeSign};

use crate::power_measurement::config::PowerMeasurementConfig;

/// Как это устройство отдаёт ток: единица `CURRENT_NOW` и (если известен) знак разряда.
///
/// Берётся из секции `camera.scenarios.power` — той же, по которой сценарии замера тока переводят единицы и знак.
/// `declared_sign = None` — конфиг велит определять знак по показаниям (`discharge_sign = detect`): запись тогда знак не
/// объявляет, и его определяет инструмент на ПК.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceCurrentConvention {
    /// В каких единицах платформа отдаёт `CURRENT_NOW` (OnePlus 11 — миллиамперы).
    pub unit: CurrentNowUnit,
    /// Заданное конфигом соглашение о знаке; `None` — не задано.
    pub declared_sign: Option<DischargeSign>,
}

impl DeviceCurrentConvention {
    /// Правила устройства из секции замера тока.
    pub fn from_power_config(config: &PowerMeasurementConfig) -> Self {
        Self {
            unit: config.current_now_unit,
            declared_sign: config.discharge_sign.fixed(),
        }
    }
}

#[cfg(test)]
mod convention_tests;
#[cfg(test)]
pub(crate) mod tests;
