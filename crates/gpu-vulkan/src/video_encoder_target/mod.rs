//! [`VideoEncoderSurfaceTarget`] — многокадровый приёмник на входной `Surface` видеокодера (проба 06a).
//!
//! На ПК у той же цели есть второй источник картинок (`sim-12`): свои картинки без поверхности и показа, готовый кадр
//! отдаётся байтами YUV приёмнику ([`VideoEncoderSurfaceTarget::attach_ready_frames`]). Всё, что пишет в картинку, у
//! обоих источников общее.
//!
//! В отличие от одноразового [`crate::encoder_input::EncoderInputTarget`] (снимок HEIF) и
//! compute-приёмника [`crate::frame_sink::OffscreenFrameSink`] (стенд V4), этот модуль:
//! * держит многокадровый swapchain (`FIFO`, `COLOR_ATTACHMENT`, 10-бит HLG или 8-бит SDR);
//! * не блокирует поток рендера (`vkAcquireNextImageKHR` с `timeout = 0` → `Busy` при обратном давлении);
//! * переносит кадр видоискателя через [`crate::compositor::ImageCompositor`] в том же командном буфере;
//! * передаёт `SENSOR_TIMESTAMP` (`CLOCK_BOOTTIME`) в `vkQueuePresentKHR` через `VK_GOOGLE_display_timing`.

mod attach_timing;
#[cfg(not(target_os = "android"))]
mod buffer_pool;
mod direct_write;
mod image_source;
#[cfg(not(target_os = "android"))]
mod own_images;
#[cfg(not(target_os = "android"))]
mod own_resources;
mod plan;
mod resources;
mod target;

#[cfg(test)]
mod tests;

use std::time::Duration;

use ash::vk;

use crate::error::GpuError;
use crate::swapchain::SwapchainError;

pub use self::attach_timing::VideoEncoderAttachTimings;
pub use self::direct_write::{
    DirectWriteBlocker, DirectWriteInputs, DirectWriteRequest, DirectWriteSupport, EncoderDirectImage,
    judge_direct_write,
};
#[cfg(not(target_os = "android"))]
pub use self::own_images::ReadyFrameLease;
pub use self::plan::{
    VideoEncoderColorMode, VideoEncoderImageCountRequest, VideoEncoderSwapchainPlan, compose_layout_for_encoder,
    plan_video_encoder_swapchain, plan_video_encoder_swapchain_for_direct_write, plan_video_encoder_swapchain_with,
};
pub use self::target::{
    AcquiredEncoderImage, EncoderImageSync, VideoEncoderAcquire, VideoEncoderAttachError, VideoEncoderDetachError,
    VideoEncoderInfo, VideoEncoderSurfaceFacts, VideoEncoderSurfaceTarget,
};

/// Настройки многокадровой цели видеокодера.
#[derive(Debug, Clone)]
pub struct VideoEncoderTargetConfig {
    /// Таймаут ожидания окончания показов при разборе (`detach`).
    pub teardown_timeout: Duration,
    /// Сколько fence'ов показа держит пул (`VK_EXT_swapchain_maintenance1`).
    pub present_fence_capacity: usize,
    /// Сколько картинок просить у поверхности кодера (умолчание — прежнее `max(min, 5)`).
    pub image_count_request: VideoEncoderImageCountRequest,
    /// Просить ли у поверхности `STORAGE` для прямой записи ISP в картинки кодера (умолчание — просить, если можно).
    pub direct_write: DirectWriteRequest,
    /// Нужны ли копии картинок в память процессора (только ПК: суммы кадров). Задаётся
    /// [`Self::with_image_readback`].
    #[cfg(not(target_os = "android"))]
    image_readback: bool,
}

impl VideoEncoderTargetConfig {
    pub const DEFAULT_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);
    /// 8 fence'ов покрывают очередь кодера при 60 к/с с запасом.
    pub const DEFAULT_PRESENT_FENCE_CAPACITY: usize = 8;

    /// Та же настройка с другим запросом числа картинок swapchain.
    #[must_use]
    pub fn with_image_count_request(mut self, request: VideoEncoderImageCountRequest) -> Self {
        self.image_count_request = request;
        self
    }

    /// Та же настройка с копиями картинок в память процессора: swapchain просит ещё и `TRANSFER_SRC`, поверхность без
    /// него подключение отвергает.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn with_image_readback(mut self) -> Self {
        self.image_readback = true;
        self
    }

    /// Просили ли копии картинок.
    #[cfg(not(target_os = "android"))]
    pub fn copies_images(&self) -> bool {
        self.image_readback
    }

    /// Та же настройка с другим решением о прямой записи.
    #[must_use]
    pub fn with_direct_write(mut self, request: DirectWriteRequest) -> Self {
        self.direct_write = request;
        self
    }
}

impl Default for VideoEncoderTargetConfig {
    fn default() -> Self {
        Self {
            teardown_timeout: Self::DEFAULT_TEARDOWN_TIMEOUT,
            present_fence_capacity: Self::DEFAULT_PRESENT_FENCE_CAPACITY,
            image_count_request: VideoEncoderImageCountRequest::DEFAULT,
            direct_write: DirectWriteRequest::default(),
            #[cfg(not(target_os = "android"))]
            image_readback: false,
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
    #[cfg(not(target_os = "android"))]
    #[error("surface видеокодера не даёт копировать картинки (TRANSFER_SRC; есть {supported:?})")]
    ImageCopyUnsupported { supported: vk::ImageUsageFlags },
    #[error("surface видеокодера не поддерживает COLOR_ATTACHMENT (есть {supported:?})")]
    ColorAttachmentUnsupported { supported: vk::ImageUsageFlags },
    #[error("surface видеокодера не предлагает подходящий формат для {mode:?} (есть {available:?})")]
    NoSuitableFormat {
        mode: VideoEncoderColorMode,
        available: Vec<vk::SurfaceFormatKHR>,
    },
    #[error("ни один режим composite alpha не поддержан ({supported:?})")]
    NoCompositeAlpha { supported: vk::CompositeAlphaFlagsKHR },
    #[cfg(not(target_os = "android"))]
    #[error("приёмник готовых кадров не вернул ни одного из {buffers} буферов за {waited:?}")]
    ReadyBuffersTimeout { waited: Duration, buffers: usize },
    #[cfg(not(target_os = "android"))]
    #[error("готовый кадр {width}x{height} не переводится в YUV 4:2:0: стороны обязаны быть чётными")]
    ReadyFrameOddExtent { width: u32, height: u32 },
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
