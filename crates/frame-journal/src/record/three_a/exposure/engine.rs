//! Записи слоя `exposure` со стороны движка камеры: `ae_proposal_review`, `ae_request`, `ae_point_released`.

use serde::{Deserialize, Serialize};

use super::super::numbers::number_option;
use super::super::vocab::{FlickerProtectionMode, StreamIntent};
use super::vocab::{
    AeRequestCause, AeRequestExposure, AeRequestLine, AeSplit, AeStampRecord, ProposalVerdict, ResultAnchor,
};

/// `ae_proposal_review`: вердикт ворот движка на предложение рендера. Ключ — измеренный кадр предложения.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeProposalReviewRecord {
    /// Время сенсора кадра, по которому предложение измерено, нс.
    pub measured_sensor_ns: i64,
    /// Исход проверки.
    pub verdict: ProposalVerdict,
    /// Цель предложения, `log2` с·ISO.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "number_option")]
    pub target_log2_s_iso: Option<f64>,
    /// Сдвиг цели против действующей, EV (у принятых предложений).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "number_option")]
    pub shift_ev: Option<f32>,
}

/// `ae_request`: повторяющийся запрос экспозиции, РЕАЛЬНО принятый бэкендом (E24: факт, а не намерение), либо повтор
/// действующего запроса на первом результате после нового файла журнала или включения слоя (FR36).
///
/// Связь с кадрами — `ticket` (FR40): тот же номер вернётся в `exposure_frame.ticket` каждого кадра запроса.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeRequestRecord {
    /// Номер запроса (`RequestTicket`).
    pub ticket: u64,
    /// Отправка или повтор состояния.
    pub cause: AeRequestCause,
    /// Чей запрос: основной сессии, тёплой камеры или вторичной.
    pub line: AeRequestLine,
    /// Последний результат, который видел движок, когда отправлял запрос; нет — результатов потока ещё не было.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<ResultAnchor>,
    /// Экспозиция запроса: сенсорная (выдержка, ISO, откуда взяты) или вендорский AE. Пишется плоско, с признаком `plan`.
    #[serde(flatten)]
    pub exposure: AeRequestExposure,
    /// Длительность кадра в запросе, нс; нет — не задана.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_duration_ns: Option<i64>,
    /// Метка экспозиции запроса.
    pub stamp: AeStampRecord,
    /// Разбивка: что закреплено, достижимые пределы, поправки.
    pub split: AeSplit,
    /// Защита от мерцания в запросе.
    pub flicker: FlickerProtectionMode,
    /// Для чего поток.
    pub intent: StreamIntent,
    /// Поколение потока камеры, если движок его знает.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_generation: Option<u64>,
}

/// Почему AE снимает точку тапа (`ae_point_released.cause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointReleaseReason {
    /// Рендер увидел, что сцена под точкой сменилась.
    SceneChanged,
    /// Регион точки ушёл за край кадра.
    RegionOutsideFrame,
    /// Приложение вернулось из фона.
    ReturnedToApp,
    /// Камера сменилась.
    CameraSwitch,
}

/// Чем кончилась попытка снять точку (`ae_point_released.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointReleaseResult {
    /// Точка снята: замер и фокус по всему кадру.
    Released,
    /// Наблюдение про другой тап: текущая точка не тронута.
    OtherRequest,
    /// Точку держит замок AE/AF.
    HeldByLock,
    /// Правило конфига «точка живёт до нового тапа».
    HoldPolicy,
    /// Точки нет: снимать нечего.
    NoPoint,
    /// Наблюдение сделано на другой камере.
    ForeignCamera,
}

/// `ae_point_released`: попытка автоматики снять точку тапа. Пишется на каждую попытку, в том числе неудачную
/// (`outcome` отличает «снята» от «почему нет»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AePointReleasedRecord {
    /// Номер тапа, про который пришло наблюдение; нет — точки не было (возврат из фона при кадре целиком или при
    /// правиле «точка живёт до нового тапа»).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// Почему пытались снять.
    pub cause: PointReleaseReason,
    /// Чем кончилось.
    pub outcome: PointReleaseResult,
}
