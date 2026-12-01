//! [`VideoEncoderSurfaceTarget`] — многокадровый приёмник на входной `Surface` видеокодера (проба 06a).
//!
//! В отличие от одноразового [`crate::encoder_input::EncoderInputTarget`] (снимок HEIF) и
//! compute-приёмника [`crate::frame_sink::OffscreenFrameSink`] (стенд V4), этот модуль:
//! * держит многокадровый swapchain (`FIFO`, `COLOR_ATTACHMENT`, 10-бит HLG или 8-бит SDR);
//! * не блокирует поток рендера (`vkAcquireNextImageKHR` с `timeout = 0` → `Busy` при обратном давлении);
//! * переносит кадр видоискателя через [`crate::compositor::ImageCompositor`] в том же командном буфере;
//! * передаёт `SENSOR_TIMESTAMP` (`CLOCK_BOOTTIME`) в `vkQueuePresentKHR` через `VK_GOOGLE_display_timing`.

mod plan;
mod target;

#[cfg(test)]
mod tests;

use std::time::Duration;

use ash::vk;

use crate::error::GpuError;
use crate::swapchain::SwapchainError;

pub use self::plan::{
    VideoEncoderColorMode, VideoEncoderSwapchainPlan, compose_layout_for_encoder, plan_video_encoder_swapchain,
};
pub use self::target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderAttachError, VideoEncoderDetachError, VideoEncoderInfo,
    VideoEncoderSurfaceTarget,
};

/// Настройки многокадровой цели видеокодера.
#[derive(Debug, Clone)]
pub struct VideoEncoderTargetConfig {
    /// Таймаут ожидания окончания показов при разборе (`detach`).
    pub teardown_timeout: Duration,
    /// Сколько fence'ов показа держит пул (`VK_EXT_swapchain_maintenance1`).
    pub present_fence_capacity: usize,
}

impl VideoEncoderTargetConfig {
    pub const DEFAULT_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);
    /// 8 fence'ов покрывают очередь кодера при 60 к/с с запасом.
    pub const DEFAULT_PRESENT_FENCE_CAPACITY: usize = 8;
}

impl Default for VideoEncoderTargetConfig {
    fn default() -> Self {
        Self {
            teardown_timeout: Self::DEFAULT_TEARDOWN_TIMEOUT,
            present_fence_capacity: Self::DEFAULT_PRESENT_FENCE_CAPACITY,
        }
    }
}

/// Ошибки при работе с многокадровой целью видеокодера.
#[derive(Debug, thiserror::Error)]
pub enum VideoEncoderError {
    #[error("нулевой размер цели видеокодера")]
    ZeroExtent,
    #[error("surface видеокодера требует размер {required:?}, а запрошен {requested:?}")]
    ExtentRejectedBySurface {
        requested: vk::Extent2D,
        required: vk::Extent2D,
    },
    #[error("размер видеокодера {requested:?} вне диапазона surface {min:?}..={max:?}")]
    ExtentOutOfRange {
        requested: vk::Extent2D,
        min: vk::Extent2D,
        max: vk::Extent2D,
    },
    #[error("surface видеокодера не поддерживает COLOR_ATTACHMENT (есть {supported:?})")]
    ColorAttachmentUnsupported { supported: vk::ImageUsageFlags },
    #[error("surface видеокодера не предлагает подходящий формат для {mode:?} (есть {available:?})")]
    NoSuitableFormat {
        mode: VideoEncoderColorMode,
        available: Vec<vk::SurfaceFormatKHR>,
    },
    #[error("ни один режим composite alpha не поддержан ({supported:?})")]
    NoCompositeAlpha { supported: vk::CompositeAlphaFlagsKHR },
    #[error("swapchain видеокодера устарел (VK_ERROR_OUT_OF_DATE_KHR)")]
    SurfaceOutOfDate,
    #[error("семафор acquire видеокодера остался сигнальным после сорванного сабмита")]
    SemaphoreTainted,
    #[error("слот кольца кадров {slot} вне 0..{capacity}")]
    InvalidFrameSlot { slot: usize, capacity: usize },
    #[error(transparent)]
    Swapchain(#[from] SwapchainError),
    #[error(transparent)]
    Gpu(#[from] GpuError),
}
