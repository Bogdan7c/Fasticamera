//! Запись слоя `exposure` со стороны потока камеры: `exposure_frame` — что вернулось с результатом кадра.

use serde::{Deserialize, Serialize};

use super::super::vocab::{AeStateReading, ResultOrigin, SceneFlickerReading};
use super::vocab::AeStampEcho;

/// `exposure_frame`: результат кадра с точки зрения экспозиции. Пишется рядом с `camera_frame` на каждый
/// опубликованный кадр с результатом. По `ticket` кадр связывается с `ae_request`, по `stamp` видно, вернулась ли
/// метка экспозиции (E21: тот же факт считают старые счётчики потерянных меток).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExposureFrameRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Какой запрос породил результат.
    pub origin: ResultOrigin,
    /// Номер повторяющегося запроса, вернувшийся с результатом (FR40); нет — номер не вернулся.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<u64>,
    /// Метка экспозиции запроса: вернулась или потеряна.
    pub stamp: AeStampEcho,
    /// Состояние AE HAL; нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ae_state: Option<AeStateReading>,
    /// Показание детектора мерцания HAL; нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_flicker: Option<SceneFlickerReading>,
}
