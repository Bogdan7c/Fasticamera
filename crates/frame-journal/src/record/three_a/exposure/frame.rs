//! Записи слоя `exposure` со стороны потока рендера: `ae_frame` (кадр обработки) и `ae_metering` (замер).
//!
//! Обе — значения фиксированного размера без кучи (`Copy`). Ключ кадра — пара `seq` + `sensor_ns` (E2, FR40):
//! связи с остальными записями журнала делаются явными ключами, а не арифметикой.

use serde::{Deserialize, Serialize};

use super::super::numbers::{self, number_option};
use super::super::vocab::LockState;
use super::vocab::{
    AeArea, AeAuthority, AeConvergence, AeMeasurement, AeMeteringVerdict, AeProposalNote, AeQuality, AeStats,
    AeTracking,
};

/// `ae_frame`: решение AE на кадре обработки — расписание статистики, указание движка и то, что рендер знает о
/// цели. Пишется на каждый кадр, где идёт `plan_frame`, даже если статистика на нём не считалась.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeFrameRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Расписание статистики: вердикт и период.
    pub stats: AeStats,
    /// Кто ведёт экспозицию по указанию движка.
    pub authority: AeAuthority,
    /// Идёт ли слежение или пауза.
    pub tracking: AeTracking,
    /// Область замера по указанию движка.
    pub area: AeArea,
    /// Замок экспозиции по указанию движка.
    pub lock: LockState,
    /// Компенсация экспозиции, EV.
    #[serde(with = "numbers::number")]
    pub bias_ev: f32,
    /// Сглаженная цель замера, `log2` с·ISO; нет — оценки сцены ещё нет.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "number_option")]
    pub target_log2_s_iso: Option<f64>,
    /// Сходимость последнего предложения; нет — предложений ещё не было.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convergence: Option<AeConvergence>,
    /// Надёжность замера последнего предложения.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<AeQuality>,
    /// Остаточная цифровая подтяжка ISP на этом кадре, EV (0 — без подтяжки); нет — кадр без спаренной экспозиции.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "number_option")]
    pub display_gain_ev: Option<f32>,
    /// Поколение указания движка, применённого на кадре; нет — движок ещё ничего не публиковал.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive_generation: Option<u64>,
    /// Предложение, опубликованное движку именно на этом кадре (если было).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<AeProposalNote>,
}

/// `ae_metering`: замер сцены по статистике кадра и что с ним сделал контроллер AE. Ключ — ИЗМЕРЕННЫЙ кадр, а не
/// кадр, на котором ответ получен (замеры запаздывают на несколько кадров).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeMeteringRecord {
    /// Номер измеренного кадра.
    pub seq: u64,
    /// Время сенсора измеренного кадра, нс.
    pub sensor_ns: i64,
    /// Область замера.
    pub area: AeArea,
    /// Исход замера в контроллере (или причина пропуска кадра).
    pub verdict: AeMeteringVerdict,
    /// Числа замера; нет — замера нет (кадр пропущен, исполнитель не ответил).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measurement: Option<AeMeasurement>,
}
