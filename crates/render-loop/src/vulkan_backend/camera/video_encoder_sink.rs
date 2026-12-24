//! Боевой Vulkan-приёмник для видеопробы и видеозаписи (`VulkanVideoEncoderSink`): swapchain на поверхности кодера, а на
//! ПК с приёмником готовых кадров — свои картинки цели (`video_encoder_ready`).

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, DirectWriteBlocker, DirectWriteRequest, DirectWriteSupport, EncoderDirectImage,
    VideoEncoderAcquire, VideoEncoderAttachError, VideoEncoderDetachError, VideoEncoderError,
    VideoEncoderSurfaceTarget,
};
use shell_contract::surface::NativeSurface;

use gpu_vulkan::video_encoder_target::{VideoEncoderImageCountRequest, VideoEncoderTargetConfig};

use super::video_color_view::encoder_color_mode;
#[cfg(not(target_os = "android"))]
use super::video_encoder_ready::ReadyFrameOutput;
use super::video_probe::VideoProbeSinkBackend;
use crate::config::{EncoderImageCount, EncoderWritePolicy};
use crate::path_timing::{EncoderDirectWriteBlocker, EncoderDirectWriteFacts, EncoderSurfaceFacts};
use crate::viewfinder::{VideoProbeColorMode, VideoProbeCommandOutcome, VideoProbeTargetExtent};
#[cfg(not(target_os = "android"))]
use crate::vulkan_backend::frame_sums::{ReadyPicture, SharedFrameSumSink, VideoFrameSum, picture_sum};

const LOG_TARGET: &str = "fasticamera::render::video_probe";

/// Настройки swapchain кодера из переключателей A/B видеопути (читает точка подключения кодера).
#[derive(Debug, Clone)]
pub(in crate::vulkan_backend) struct EncoderSurfacePolicy {
    /// Сколько картинок просить у поверхности.
    pub image_count: EncoderImageCount,
    /// Просить ли `STORAGE` для прямой записи ISP (см. [`EncoderWritePolicy::requests_storage_usage`]).
    pub encoder_write: EncoderWritePolicy,
    /// Приёмник сумм кадров (только ПК, `sim-10`): есть — картинки кодера копируются в память процессора.
    #[cfg(not(target_os = "android"))]
    pub frame_sums: Option<SharedFrameSumSink>,
}

#[cfg(not(target_os = "android"))]
impl EncoderSurfacePolicy {
    /// Та же настройка с приёмником сумм кадров (`None` — суммы не нужны, копий нет).
    pub(in crate::vulkan_backend) fn with_frame_sums(mut self, frame_sums: Option<SharedFrameSumSink>) -> Self {
        self.frame_sums = frame_sums;
        self
    }
}

/// Боевой приёмник поверх [`VideoEncoderSurfaceTarget`].
pub(in crate::vulkan_backend) struct VulkanVideoEncoderSink {
    target: VideoEncoderSurfaceTarget,
    target_extent: VideoProbeTargetExtent,
    /// На ПК (`Headless`) `NativeSurface` удерживается здесь и освобождается только после `detach`; через неё
    /// платформа узнаёт о кадрах записи. На телефоне окно забирает сама цель, здесь всегда `None`.
    held_surface: Option<NativeSurface>,
    /// Кому отдавать суммы кадров (только ПК).
    #[cfg(not(target_os = "android"))]
    frame_sums: Option<SharedFrameSumSink>,
    /// Кому отдавать готовые кадры байтами (только ПК); есть — у цели свои картинки и показа нет.
    #[cfg(not(target_os = "android"))]
    ready_frames: Option<ReadyFrameOutput>,
}

impl VulkanVideoEncoderSink {
    /// Подключает цель видеокодера к `surface`: swapchain на ней или, если окно поверхности просит готовые кадры (ПК),
    /// свои картинки. При ошибке поверхность корректно отпускается.
    pub(in crate::vulkan_backend) fn attach(
        context: &GpuContext,
        presentation: PresentationSurface,
        held_surface: Option<NativeSurface>,
        extent: VideoProbeTargetExtent,
        color_mode: VideoProbeColorMode,
        frame_slots: usize,
        surface_policy: EncoderSurfacePolicy,
    ) -> Result<Box<dyn VideoProbeSinkBackend>, VideoProbeCommandOutcome> {
        let gpu_mode = encoder_color_mode(color_mode);
        let target_extent = vk::Extent2D {
            width: extent.width,
            height: extent.height,
        };
        // Число картинок swapchain кодера — переключатель A/B `video_path_ab.encoder_image_count` (умолчание «не меньше 5»).
        let EncoderSurfacePolicy {
            image_count,
            encoder_write,
            #[cfg(not(target_os = "android"))]
            frame_sums,
        } = surface_policy;
        let target_config = VideoEncoderTargetConfig::default()
            .with_image_count_request(match image_count {
                EncoderImageCount::AtLeast { count } => VideoEncoderImageCountRequest::AtLeast { count },
                EncoderImageCount::SurfaceMinimumPlus { extra } => {
                    VideoEncoderImageCountRequest::SurfaceMinimumPlus { extra }
                }
            })
            // `STORAGE` у swapchain просим только когда политика прямой записи (или её A/B-двойника) это велит.
            .with_direct_write(if encoder_write.requests_storage_usage() {
                DirectWriteRequest::Wanted
            } else {
                DirectWriteRequest::NotWanted
            });
        #[cfg(not(target_os = "android"))]
        let target_config = if frame_sums.is_some() {
            target_config.with_image_readback()
        } else {
            target_config
        };
        #[cfg(not(target_os = "android"))]
        let ready_frames = ReadyFrameOutput::of(held_surface.as_ref());
        let attach_swapchain = |presentation| {
            VideoEncoderSurfaceTarget::attach_with_config(
                context,
                presentation,
                target_extent,
                gpu_mode,
                frame_slots,
                target_config.clone(),
            )
        };
        #[cfg(not(target_os = "android"))]
        let attached = match &ready_frames {
            Some(output) => output.attach_target(
                context,
                presentation,
                target_extent,
                gpu_mode,
                frame_slots,
                target_config.clone(),
            ),
            None => attach_swapchain(presentation),
        };
        #[cfg(target_os = "android")]
        let attached = attach_swapchain(presentation);
        match attached {
            Ok(target) => {
                let info = target.info();
                Ok(Box::new(Self {
                    target,
                    target_extent: VideoProbeTargetExtent {
                        width: info.extent.width,
                        height: info.extent.height,
                    },
                    held_surface,
                    #[cfg(not(target_os = "android"))]
                    frame_sums,
                    #[cfg(not(target_os = "android"))]
                    ready_frames,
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

    fn record_pip_card_over(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        self.target
            .record_pip_card_over(command_buffer, acquired, pip, pip_card)
    }

    #[cfg(not(target_os = "android"))]
    fn record_frame_sum_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
    ) -> Result<(), GpuError> {
        if self.frame_sums.is_none() {
            return Ok(());
        }
        self.target.record_image_readback(command_buffer, acquired)
    }

    #[cfg(not(target_os = "android"))]
    fn report_frame_sum(&mut self, acquired: AcquiredEncoderImage, sequence: Option<u64>, pts_ns: i64) {
        let Some(sink) = self.frame_sums.as_ref() else {
            return;
        };
        match self.target.take_image_readback(acquired) {
            Some(Ok(image)) => {
                let frame = VideoFrameSum {
                    sequence,
                    pts_ns,
                    picture: picture_sum(&image),
                };
                sink.video(&frame);
                sink.video_picture(&frame, ReadyPicture::from_copy(image));
            }
            Some(Err(error)) => {
                tracing::error!(target: LOG_TARGET, %error, pts_ns, "копия кадра кодера не прочитана: суммы нет");
            }
            None => tracing::error!(target: LOG_TARGET, pts_ns, "копия кадра кодера не записывалась: суммы нет"),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn record_ready_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
    ) -> Result<(), GpuError> {
        if self.ready_frames.is_none() {
            return Ok(());
        }
        self.target.record_ready_frame(command_buffer, acquired)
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
        #[cfg(not(target_os = "android"))]
        match &self.ready_frames {
            // Своя картинка не показывается: на месте показа готовый кадр уходит приёмнику.
            Some(output) => output.deliver(&mut self.target, acquired, present_id, sensor_timestamp_ns)?,
            None => self.target.queue_present(acquired, present_id, sensor_timestamp_ns)?,
        }
        #[cfg(target_os = "android")]
        self.target.queue_present(acquired, present_id, sensor_timestamp_ns)?;
        // ПК: настоящего кодера за поверхностью нет — о каждом поставленном кадре узнаёт владелец поверхности.
        #[cfg(not(target_os = "android"))]
        if let Some(surface) = &self.held_surface {
            surface.frame_presented(shell_contract::surface::PresentedFrame {
                present_id,
                pts_ns: sensor_timestamp_ns,
            });
        }
        Ok(())
    }

    fn mark_acquire_tainted(&mut self) {
        self.target.mark_acquire_tainted();
    }

    fn supports_direct_write(&self) -> bool {
        self.target.info().surface.direct_write.is_available()
    }

    fn direct_write_image(&mut self, acquired: AcquiredEncoderImage) -> Result<EncoderDirectImage, GpuError> {
        self.target.direct_write_image(acquired)
    }

    fn build_stages(&self) -> Option<crate::path_timing::EncoderTargetBuildStages> {
        Some(self.target.info().attach_timings.into())
    }

    fn surface_facts(&self) -> Option<EncoderSurfaceFacts> {
        let info = self.target.info();
        let usage = info.surface.supported_usage;
        Some(EncoderSurfaceFacts {
            min_image_count: info.surface.min_image_count,
            max_image_count: info.surface.max_image_count,
            granted_image_count: u32::try_from(info.image_count).unwrap_or(u32::MAX),
            image_count_request: match info.surface.image_count_request {
                VideoEncoderImageCountRequest::AtLeast { count } => EncoderImageCount::AtLeast { count },
                VideoEncoderImageCountRequest::SurfaceMinimumPlus { extra } => {
                    EncoderImageCount::SurfaceMinimumPlus { extra }
                }
            },
            supports_color_attachment: usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT),
            supports_storage: usage.contains(vk::ImageUsageFlags::STORAGE),
            supports_transfer_dst: usage.contains(vk::ImageUsageFlags::TRANSFER_DST),
            supports_sampled: usage.contains(vk::ImageUsageFlags::SAMPLED),
            supported_usage_bits: usage.as_raw(),
            direct_write: match info.surface.direct_write {
                DirectWriteSupport::Available => EncoderDirectWriteFacts::Available,
                DirectWriteSupport::Unavailable(blocker) => EncoderDirectWriteFacts::Unavailable(match blocker {
                    DirectWriteBlocker::NotRequested => EncoderDirectWriteBlocker::NotRequested,
                    DirectWriteBlocker::DeviceLacksWriteWithoutFormat => {
                        EncoderDirectWriteBlocker::DeviceLacksWriteWithoutFormat
                    }
                    DirectWriteBlocker::SurfaceLacksStorageUsage => EncoderDirectWriteBlocker::SurfaceLacksStorageUsage,
                    DirectWriteBlocker::FormatLacksStorageImage(_) => {
                        EncoderDirectWriteBlocker::FormatLacksStorageImage
                    }
                    DirectWriteBlocker::FormatNotWritableWithoutFormat(_) => {
                        EncoderDirectWriteBlocker::FormatNotWritableWithoutFormat
                    }
                }),
            },
        })
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        let Self {
            target, held_surface, ..
        } = *self;
        let result = target.detach();
        drop(held_surface);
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
