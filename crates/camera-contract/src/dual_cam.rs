//! Контракт вторичной камеры в режиме `Dual-Cam` (`VD17`: одновременный поток задней и фронтальной).

use serde::Serialize;

use crate::geometry::PixelSize;
use crate::ids::CameraId;

/// Запрос движку камеры на одновременную работу фронтальной камеры рядом с основной.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum DualCamCommandRequest {
    /// Обычный режим одной основной камеры.
    #[default]
    Off,
    /// Одновременный поток основной (задней) и вторичной (фронтальной) камер.
    Active {
        /// Предпочтительный размер буфера фронталки (`2304×1728` на `CPH2447`); `None` — максимальный 4:3 RAW10.
        preferred_front_size: Option<PixelSize>,
        /// Верхний потолок частоты кадров вторичной камеры (на `CPH2447` = `30`).
        max_fps: u32,
    },
}

impl DualCamCommandRequest {
    /// Включён ли запрос Dual-Cam.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

/// Текущая фаза вторичной камеры в `Dual-Cam`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DualCamPhase {
    /// Вторичная камера не запрошена и закрыта.
    #[default]
    Inactive,
    /// Открываем устройство фронтальной камеры.
    Opening,
    /// Сессия сконфигурирована, ставим повторяющийся запрос.
    Configured,
    /// Повторяющийся запрос активен, поток кадров идёт.
    Streaming,
    /// Вторичная камера не поднялась или потеряна (основная продолжает работать).
    Failed,
}

/// Снимок состояния вторичной камеры в [`camera_core::CameraStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct DualCamEngineStatus {
    /// Запрошенный режим (`Off` / `Active`).
    pub requested: bool,
    /// Фактическая фаза вторичной камеры.
    pub phase: DualCamPhase,
    /// ID открытой фронтальной камеры (если определена).
    pub camera: Option<CameraId>,
    /// Сконфигурированный размер RAW-буфера.
    pub configured_size: Option<PixelSize>,
    /// Сконфигурированная частота кадров (к/с).
    pub max_fps: Option<u32>,
    /// Причина отказа в фазе [`DualCamPhase::Failed`].
    pub failure_reason: Option<String>,
    /// Сколько раз вторичная камера открывалась/переоткрывалась (для контроля непрерывности при `0.6× ↔ 1×`).
    pub open_count: u64,
}
