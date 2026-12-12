//! Записи экрана: тик и реальное время показа.

use serde::Serialize;

/// Чем кончился тик экрана.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenTickOutcome {
    Presented,
    Deferred,
    SkippedUnchanged,
    SkippedScreenBusy,
    SkippedPreviousPresentPending,
    Suppressed,
    NeedsRecreate,
    SurfaceLost,
    Failed,
}

/// Каждый тик экрана (отдаёт `render-loop`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ScreenTickRecord {
    pub tick: u64,
    pub outcome: ScreenTickOutcome,
    /// Поколение swapchain: меняется при пересоздании.
    pub swapchain_gen: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub present_id: Option<u64>,
    /// Номер кадра камеры, показанного на тике.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shown_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shown_sensor_ns: Option<i64>,
}

/// Система сообщила реальное время показа (`VK_GOOGLE_display_timing`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ScreenPresentedRecord {
    pub swapchain_gen: u64,
    pub present_id: u64,
    /// Реальный момент показа, нс.
    pub actual_ns: i64,
    /// Желаемый момент показа, нс.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desired_ns: Option<i64>,
}
