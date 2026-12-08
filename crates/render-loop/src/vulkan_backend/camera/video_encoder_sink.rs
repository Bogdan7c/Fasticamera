//! Боевой Vulkan swapchain-приёмник для видеопробы и видеозаписи (`VulkanVideoEncoderSink`).

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderAttachError, VideoEncoderDetachError, VideoEncoderError,
    VideoEncoderSurfaceTarget,
};
use shell_contract::surface::NativeSurface;

use super::video_color_view::encoder_color_mode;
use super::video_probe::VideoProbeSinkBackend;
use crate::viewfinder::{VideoProbeColorMode, VideoProbeCommandOutcome, VideoProbeTargetExtent};

const LOG_TARGET: &str = "fasticamera::render::video_probe";

/// Боевой приёмник поверх [`VideoEncoderSurfaceTarget`].
pub(in crate::vulkan_backend) struct VulkanVideoEncoderSink {
    target: VideoEncoderSurfaceTarget,
    color_mode: VideoProbeColorMode,
    target_extent: VideoProbeTargetExtent,
    /// На ПК-стенде (`Headless`) `NativeSurface` удерживается здесь и освобождается только после `detach`.
    _held_surface: Option<NativeSurface>,
}

impl VulkanVideoEncoderSink {
    /// Подключает swapchain видеокодера к `surface`. При ошибке поверхность корректно отпускается.
    pub(in crate::vulkan_backend) fn attach(
        context: &GpuContext,
        presentation: PresentationSurface,
        held_surface: Option<NativeSurface>,
        extent: VideoProbeTargetExtent,
        color_mode: VideoProbeColorMode,
        frame_slots: usize,
    ) -> Result<Box<dyn VideoProbeSinkBackend>, VideoProbeCommandOutcome> {
        let gpu_mode = encoder_color_mode(color_mode);
        let target_extent = vk::Extent2D {
            width: extent.width,
            height: extent.height,
        };
        match VideoEncoderSurfaceTarget::attach(context, presentation, target_extent, gpu_mode, frame_slots) {
            Ok(target) => {
                let info = target.info();
                Ok(Box::new(Self {
                    target,
                    color_mode,
                    target_extent: VideoProbeTargetExtent {
                        width: info.extent.width,
                        height: info.extent.height,
                    },
                    _held_surface: held_surface,
                }))
            }
            Err(VideoEncoderAttachError { error, surface }) => {
                let _ = surface;
                drop(held_surface);
                tracing::warn!(target: LOG_TARGET, %error, "поверхность видеокодера отклонена");
                Err(VideoProbeCommandOutcome::Rejected {
                    reason: error.to_string(),
                })
            }
        }
    }
}

impl VideoProbeSinkBackend for VulkanVideoEncoderSink {
    fn color_mode(&self) -> VideoProbeColorMode {
        self.color_mode
    }

    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.target_extent
    }

    fn display_timing_supported(&self) -> bool {
        self.target.info().display_timing_supported
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        self.target.acquire_nonblocking(frame_slot)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.target
            .record_compose(command_buffer, acquired, source, source_window)
    }

    fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        self.target
            .record_compose_with_view(command_buffer, acquired, source, source_window, view)
    }

    fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        self.target
            .record_compose_pip(command_buffer, acquired, base, pip, pip_card)
    }

    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        self.target.collect_slot(frame_slot)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        self.target.queue_present(acquired, present_id, sensor_timestamp_ns)
    }

    fn mark_acquire_tainted(&mut self) {
        self.target.mark_acquire_tainted();
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        let Self {
            target, _held_surface, ..
        } = *self;
        let result = target.detach();
        drop(_held_surface);
        match result {
            Ok(surface) => {
                let _ = surface;
                Ok(())
            }
            Err(VideoEncoderDetachError { error, surface }) => {
                let _ = surface;
                Err(error.to_string())
            }
        }
    }
}
