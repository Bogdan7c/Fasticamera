//! Фасад [`VideoEncoderSurfaceTarget`]: многокадровый swapchain на поверхности кодера,
//! неблокирующий acquire, композиция и `VK_GOOGLE_display_timing`.

use ash::vk;
use shell_contract::clock::MonotonicNanos;

use super::direct_write::{DirectWriteInputs, DirectWriteSupport, EncoderDirectImage};
use super::plan::{
    VideoEncoderSwapchainPlan, compose_layout_for_encoder, plan_video_encoder_swapchain_for_direct_write,
};
use super::{VideoEncoderColorMode, VideoEncoderError, VideoEncoderTargetConfig};
use crate::compositor::{BackgroundColor, CompositeRequest, CompositeViewOptions, ImageCompositor, LogicalRect};
use crate::context::GpuContext;
use crate::error::{GpuError, run_step};
use crate::live_objects::{OwnedImageView, OwnedSemaphore, OwnedSurface, OwnedSwapchain};
use crate::pip_compositor::{PipCardStyle, PipCompositeRequest, PipCompositor, PipLayerSource};
use crate::source_window::SourceWindow;
use crate::storage_image::SampledImageView;
use crate::swapchain::display_timing;
use crate::swapchain::present_fences::{PresentTracking, PresentsDone};
use crate::swapchain::surface::{PresentationSurface, query_surface};
use crate::swapchain::{SurfaceSupport, SwapchainError, swapchain_step};
use crate::test_pattern::PatternTarget;

/// Снимок параметров созданного swapchain видеокодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncoderInfo {
    pub format: vk::Format,
    pub color_space: vk::ColorSpaceKHR,
    pub extent: vk::Extent2D,
    pub usage: vk::ImageUsageFlags,
    pub image_count: usize,
    pub display_timing_supported: bool,
    /// Что поверхность кодера сообщила о себе до выбора числа картинок (для журнала и статуса измерителя).
    pub surface: VideoEncoderSurfaceFacts,
}

/// Факты о поверхности кодера, снятые при подключении: границы числа картинок и поддержанные usage-флаги
/// (есть ли помимо `COLOR_ATTACHMENT` ещё `STORAGE` и прочее — от этого зависят пути записи в картинку кодера).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncoderSurfaceFacts {
    /// `minImageCount` поверхности.
    pub min_image_count: u32,
    /// `maxImageCount` поверхности; `0` — без верхней границы.
    pub max_image_count: u32,
    /// `supportedUsageFlags` поверхности.
    pub supported_usage: vk::ImageUsageFlags,
    /// Запрос числа картинок, с которым выбрано `image_count`.
    pub image_count_request: super::VideoEncoderImageCountRequest,
    /// Можно ли писать в картинки кодера из compute (и если нет — почему). `STORAGE` в swapchain запрошен ровно при
    /// [`DirectWriteSupport::Available`].
    pub direct_write: DirectWriteSupport,
}

/// Полученная на кадр картинка swapchain кодера.
#[derive(Debug, Clone, Copy)]
pub struct AcquiredEncoderImage {
    pub image_index: u32,
    pub frame_slot: usize,
    pub acquire_semaphore: vk::Semaphore,
    pub render_finished_semaphore: vk::Semaphore,
}

/// Ответ неблокирующего `acquire_nonblocking`.
#[derive(Debug, Clone, Copy)]
pub enum VideoEncoderAcquire {
    Ready(AcquiredEncoderImage),
    /// Кодер держит все картинки: кадр пропускается без ожидания.
    Busy,
}

/// Сбой подключения swapchain кодера: поверхность возвращается вызывающему.
#[derive(Debug)]
pub struct VideoEncoderAttachError {
    pub error: VideoEncoderError,
    pub surface: PresentationSurface,
}

/// Сбой разбора цели кодера: поверхность возвращается; при нехватке простоя объекты утекают намеренно.
#[derive(Debug, thiserror::Error)]
#[error("ошибка отсоединения цели видеокодера: {error}")]
pub struct VideoEncoderDetachError {
    pub error: GpuError,
    pub surface: PresentationSurface,
}

/// Порядок полей = порядок уничтожения: трекер показов / представления / компоновщик → swapchain → семафоры → surface.
struct Resources {
    present_tracking: PresentTracking,
    compositor: ImageCompositor,
    pip_compositor: Option<PipCompositor>,
    views: Vec<OwnedImageView>,
    swapchain: OwnedSwapchain,
    acquire_semaphores: Vec<OwnedSemaphore>,
    render_finished: Vec<OwnedSemaphore>,
    _surface: OwnedSurface,
    images: Vec<vk::Image>,
}

/// Многокадровая цель на входной `Surface` видеокодера.
pub struct VideoEncoderSurfaceTarget {
    context: GpuContext,
    resources: Option<Resources>,
    presentation: Option<PresentationSurface>,
    info: VideoEncoderInfo,
    config: VideoEncoderTargetConfig,
    tainted: bool,
}

impl VideoEncoderSurfaceTarget {
    /// Подключает swapchain к `surface` с форматом `color_mode` и `frame_slots` слотами дескрипторов.
    pub fn attach(
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
        color_mode: VideoEncoderColorMode,
        frame_slots: usize,
    ) -> Result<Self, VideoEncoderAttachError> {
        Self::attach_with_config(
            context,
            surface,
            extent,
            color_mode,
            frame_slots,
            VideoEncoderTargetConfig::default(),
        )
    }

    pub fn attach_with_config(
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
        color_mode: VideoEncoderColorMode,
        frame_slots: usize,
        config: VideoEncoderTargetConfig,
    ) -> Result<Self, VideoEncoderAttachError> {
        if frame_slots == 0 {
            return Err(VideoEncoderAttachError {
                error: VideoEncoderError::Gpu(GpuError::InvalidArgument {
                    what: "VideoEncoderSurfaceTarget без слотов".to_owned(),
                }),
                surface,
            });
        }
        match build_resources(context, &surface, extent, color_mode, frame_slots, &config) {
            Ok((resources, info)) => Ok(Self {
                context: context.clone(),
                resources: Some(resources),
                presentation: Some(surface),
                info,
                config,
                tainted: false,
            }),
            Err(error) => Err(VideoEncoderAttachError { error, surface }),
        }
    }

    pub fn info(&self) -> VideoEncoderInfo {
        self.info
    }

    /// Неблокирующий `vkAcquireNextImageKHR(timeout = 0)`: при занятости кодера возвращает `Busy`.
    pub fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        if self.tainted {
            return Err(VideoEncoderError::SemaphoreTainted);
        }
        let Some(res) = self.resources.as_ref() else {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            }));
        };
        let Some(acquire_sem) = res.acquire_semaphores.get(frame_slot) else {
            return Err(VideoEncoderError::InvalidFrameSlot {
                slot: frame_slot,
                capacity: res.acquire_semaphores.len(),
            });
        };
        let loader = self.context.swapchain_loader()?;
        // SAFETY: swapchain и семафор живы; fence слота экрана гарантирует завершение прошлого сабмита этого слота.
        let acquired =
            unsafe { loader.acquire_next_image(res.swapchain.handle(), 0, acquire_sem.handle(), vk::Fence::null()) };
        let image_index = match acquired {
            Ok((idx, _suboptimal)) => idx,
            Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => return Ok(VideoEncoderAcquire::Busy),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Err(VideoEncoderError::SurfaceOutOfDate),
            Err(code) => return Err(SwapchainError::from_vulkan(code, "vkAcquireNextImageKHR(video_probe)").into()),
        };
        let Some(render_finished) = res.render_finished.get(image_index as usize) else {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: format!(
                    "индекс картинки видеокодера {image_index} вне 0..{}",
                    res.render_finished.len()
                ),
            }));
        };
        Ok(VideoEncoderAcquire::Ready(AcquiredEncoderImage {
            image_index,
            frame_slot,
            acquire_semaphore: acquire_sem.handle(),
            render_finished_semaphore: render_finished.handle(),
        }))
    }

    /// Отдаёт картинку `acquired` под прямую запись compute ([`EncoderDirectImage`]). Только для цели, у которой
    /// swapchain создан с `STORAGE`; иначе — `InvalidState` (вызывающий обязан спросить [`VideoEncoderInfo::surface`]).
    pub fn direct_write_image(&self, acquired: AcquiredEncoderImage) -> Result<EncoderDirectImage, GpuError> {
        let Some(res) = self.resources.as_ref() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        if !self.info.surface.direct_write.is_available() {
            return Err(GpuError::InvalidState {
                what: format!(
                    "прямая запись в картинки кодера недоступна: {:?}",
                    self.info.surface.direct_write
                ),
            });
        }
        let idx = acquired.image_index as usize;
        let (Some(&image), Some(view)) = (res.images.get(idx), res.views.get(idx)) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        Ok(EncoderDirectImage::new(
            image,
            view.handle(),
            self.info.extent,
            self.info.format,
        ))
    }

    /// Записывает перенос `source` (в `source_window`) в картинку кодера и переходы раскладки.
    pub fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.record_compose_with_view(
            command_buffer,
            acquired,
            source,
            source_window,
            &CompositeViewOptions::PASSTHROUGH,
        )
    }

    /// Записывает перенос `source` в картинку кодера с заданными опциями композитора (например, мягким размытием `A2`).
    pub fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view_options: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let idx = acquired.image_index as usize;
        let Some(&image) = res.images.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        let Some(view) = res.views.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс view видеокодера {idx} вне границ"),
            });
        };
        let (transform, destination) = compose_layout_for_encoder(source_window.content(), self.info.extent);
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::NONE,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        );
        res.compositor.record_windowed_with_view(
            command_buffer,
            PatternTarget {
                view: view.handle(),
                extent: self.info.extent,
            },
            &CompositeRequest {
                source,
                transform,
                destination,
                background: BackgroundColor::BLACK,
                frame_slot: acquired.frame_slot,
            },
            &source_window,
            view_options,
        )?;
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::PipelineStageFlags2::NONE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::PRESENT_SRC_KHR,
        );
        Ok(())
    }

    /// Записывает композицию `Dual-Cam` (основной слой + скруглённое окошко PiP) прямо в swapchain кодера.
    pub fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let idx = acquired.image_index as usize;
        let Some(&image) = res.images.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        let Some(view) = res.views.get(idx) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс view видеокодера {idx} вне границ"),
            });
        };
        if res.pip_compositor.is_none() {
            let slots = res.compositor.frame_slots();
            res.pip_compositor = Some(PipCompositor::new(&self.context, self.info.format, slots)?);
        }
        let pip_compositor = res.pip_compositor.as_mut().ok_or_else(|| GpuError::InvalidState {
            what: "PipCompositor не создан".to_owned(),
        })?;
        let destination = LogicalRect::covering(self.info.extent);
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::NONE,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        );
        pip_compositor.record(
            command_buffer,
            PatternTarget {
                view: view.handle(),
                extent: self.info.extent,
            },
            &PipCompositeRequest {
                transform: crate::test_pattern::SurfaceTransform::Identity,
                destination,
                background: BackgroundColor::BLACK,
                frame_slot: acquired.frame_slot,
                base,
                pip,
                pip_card,
                view: CompositeViewOptions::PASSTHROUGH,
            },
        )?;
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::PipelineStageFlags2::NONE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::PRESENT_SRC_KHR,
        );
        Ok(())
    }

    /// Подтверждает прохождение fence слота для дескрипторов внутреннего компоновщика.
    pub fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        if let Some(res) = self.resources.as_mut() {
            res.compositor.release_slot_after_fence(frame_slot)?;
            if let Some(pip) = res.pip_compositor.as_ref() {
                pip.release_slot_after_fence(frame_slot)?;
            }
        }
        Ok(())
    }

    /// Ставит картинку в очередь показа кодера с меткой времени сенсора (`VK_GOOGLE_display_timing`).
    pub fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            }));
        };
        let loader = self.context.swapchain_loader()?;
        let wait_semaphores = [acquired.render_finished_semaphore];
        let swapchains = [res.swapchain.handle()];
        let image_indices = [acquired.image_index];
        let desired_ns = u64::try_from(sensor_timestamp_ns).unwrap_or(0);
        let present_times = [vk::PresentTimeGOOGLE {
            present_id,
            desired_present_time: desired_ns,
        }];
        let mut times_info = vk::PresentTimesInfoGOOGLE::default().times(&present_times);
        let present_fence = res.present_tracking.begin_present()?;
        let present_fences = present_fence.map(|fence| [fence]);
        let mut fence_info = vk::SwapchainPresentFenceInfoEXT::default();
        if let Some(fences) = &present_fences {
            fence_info = fence_info.fences(fences);
        }
        let mut present_info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait_semaphores)
            .swapchains(&swapchains)
            .image_indices(&image_indices);
        if present_fences.is_some() {
            present_info = present_info.push_next(&mut fence_info);
        }
        if display_timing::is_supported(&self.context) && desired_ns > 0 {
            let _ = MonotonicNanos::from_nanos(sensor_timestamp_ns);
            present_info = present_info.push_next(&mut times_info);
        }
        // SAFETY: очередь под замком контекста; swapchain, семафор и массивы живы до конца вызова.
        let result = self
            .context
            .with_queue(|queue| unsafe { loader.queue_present(queue, &present_info) });
        match result {
            Ok(_) => Ok(()),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                res.present_tracking.present_failed(present_fence);
                Err(VideoEncoderError::SurfaceOutOfDate)
            }
            Err(code) => {
                res.present_tracking.present_failed(present_fence);
                Err(SwapchainError::from_vulkan(code, "vkQueuePresentKHR(video_probe)").into())
            }
        }
    }

    /// Помечает семафор acquire как «висящий» после сбоя сабмита экрана до отправки в очередь.
    pub fn mark_acquire_tainted(&mut self) {
        self.tainted = true;
    }

    /// Дожидается окончания показов/GPU и освобождает swapchain и `VkSurfaceKHR`, возвращая поверхность.
    pub fn detach(mut self) -> Result<PresentationSurface, VideoEncoderDetachError> {
        let Some(mut res) = self.resources.take() else {
            return Ok(self.presentation.take().unwrap_or(PresentationSurface::Headless));
        };
        let presentation = self.presentation.take().unwrap_or(PresentationSurface::Headless);
        let wait_result = if self.tainted {
            self.context.wait_idle()
        } else {
            match res.present_tracking.wait_presents_done(self.config.teardown_timeout) {
                Ok(PresentsDone::Confirmed) => Ok(()),
                Ok(PresentsDone::DeviceWideWaitRequired) => self
                    .context
                    .wait_idle()
                    .and_then(|()| res.present_tracking.settle_after_device_idle()),
                Err(error) => Err(error),
            }
        };
        match wait_result {
            Ok(()) => {
                drop(res);
                Ok(presentation)
            }
            Err(error) => {
                tracing::error!(
                    target: "fasticamera::gpu::video_encoder",
                    %error,
                    "GPU/показ не освободились: swapchain и surface видеокодера намеренно оставлены в утечке"
                );
                std::mem::forget(res);
                Err(VideoEncoderDetachError {
                    error,
                    surface: presentation,
                })
            }
        }
    }
}

impl Drop for VideoEncoderSurfaceTarget {
    fn drop(&mut self) {
        let Some(mut res) = self.resources.take() else { return };
        let wait_result = match res.present_tracking.wait_presents_done(self.config.teardown_timeout) {
            Ok(PresentsDone::Confirmed) if !self.tainted => Ok(()),
            Ok(_) => self.context.wait_idle(),
            Err(error) => Err(error),
        };
        if let Err(error) = wait_result {
            tracing::error!(
                target: "fasticamera::gpu::video_encoder",
                %error,
                "освобождение VideoEncoderSurfaceTarget в Drop не удалось: оставляем ресурсы в утечке"
            );
            std::mem::forget(res);
        }
    }
}

fn build_resources(
    context: &GpuContext,
    presentation: &PresentationSurface,
    extent: vk::Extent2D,
    color_mode: VideoEncoderColorMode,
    frame_slots: usize,
    config: &VideoEncoderTargetConfig,
) -> Result<(Resources, VideoEncoderInfo), VideoEncoderError> {
    let surface = presentation.create_vulkan_surface(context)?;
    let query = query_surface(context, &surface)?;
    let support = SurfaceSupport::from_vk(&query.capabilities);
    // Форматы поверхности, которые умеют `STORAGE_IMAGE`: от них зависит, просить ли `STORAGE` у swapchain.
    let storage_image_formats: Vec<vk::Format> = query
        .formats
        .iter()
        .map(|surface_format| surface_format.format)
        .filter(|&format| {
            context
                .optimal_tiling_features(format)
                .contains(vk::FormatFeatureFlags::STORAGE_IMAGE)
        })
        .collect();
    let direct_write_inputs = DirectWriteInputs {
        request: config.direct_write,
        device_writes_without_format: context.capabilities().storage_image_write_without_format,
        storage_image_formats: &storage_image_formats,
    };
    let plan: VideoEncoderSwapchainPlan = plan_video_encoder_swapchain_for_direct_write(
        &support,
        &query.formats,
        extent,
        color_mode,
        config.image_count_request,
        &direct_write_inputs,
    )?;
    let loader = context.swapchain_loader()?;
    let create_info = vk::SwapchainCreateInfoKHR::default()
        .surface(surface.handle())
        .min_image_count(plan.image_count)
        .image_format(plan.surface_format.format)
        .image_color_space(plan.surface_format.color_space)
        .image_extent(plan.extent)
        .image_array_layers(1)
        .image_usage(plan.usage)
        .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
        .pre_transform(plan.transform)
        .composite_alpha(plan.composite_alpha)
        .present_mode(vk::PresentModeKHR::FIFO)
        .clipped(true);
    // SAFETY: surface жива и принадлежит этому instance; create_info ссылается на локальные данные.
    let raw_swapchain = swapchain_step(
        unsafe { loader.create_swapchain(&create_info, None) },
        "vkCreateSwapchainKHR(video_probe)",
    )?;
    let swapchain = OwnedSwapchain::from_raw(context, raw_swapchain)?;
    // SAFETY: swapchain только что создан.
    let images = swapchain_step(
        unsafe { loader.get_swapchain_images(swapchain.handle()) },
        "vkGetSwapchainImagesKHR(video_probe)",
    )?;
    let mut views = Vec::with_capacity(images.len());
    for &image in &images {
        views.push(create_view(context, image, plan.surface_format.format)?);
    }
    let compositor = ImageCompositor::new(context, plan.surface_format.format, frame_slots)?;
    let mut acquire_semaphores = Vec::with_capacity(frame_slots);
    for _ in 0..frame_slots {
        acquire_semaphores.push(create_semaphore(context, "vkCreateSemaphore(video acquire)")?);
    }
    let mut render_finished = Vec::with_capacity(images.len());
    for _ in 0..images.len() {
        render_finished.push(create_semaphore(context, "vkCreateSemaphore(video render_finished)")?);
    }
    let info = VideoEncoderInfo {
        format: plan.surface_format.format,
        color_space: plan.surface_format.color_space,
        extent: plan.extent,
        usage: plan.usage,
        image_count: images.len(),
        display_timing_supported: display_timing::is_supported(context),
        surface: VideoEncoderSurfaceFacts {
            min_image_count: support.min_image_count,
            max_image_count: support.max_image_count,
            supported_usage: support.supported_usage,
            image_count_request: config.image_count_request,
            direct_write: plan.direct_write,
        },
    };
    tracing::info!(
        target: "fasticamera::gpu::video_encoder",
        min_image_count = support.min_image_count,
        max_image_count = support.max_image_count,
        granted_image_count = images.len(),
        request = ?config.image_count_request,
        supported_usage = ?support.supported_usage,
        requested_usage = ?plan.usage,
        format = ?plan.surface_format.format,
        direct_write = ?plan.direct_write,
        direct_write_blocker = plan.direct_write.blocker().map_or("none", |blocker| blocker.label()),
        "поверхность видеокодера: границы числа картинок, поддержанные usage и решение о прямой записи ISP"
    );
    let resources = Resources {
        present_tracking: PresentTracking::for_context(context, config.present_fence_capacity),
        compositor,
        pip_compositor: None,
        views,
        swapchain,
        acquire_semaphores,
        render_finished,
        _surface: surface,
        images,
    };
    Ok((resources, info))
}

fn create_view(context: &GpuContext, image: vk::Image, format: vk::Format) -> Result<OwnedImageView, GpuError> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        );
    // SAFETY: image принадлежит живому swapchain.
    let handle = run_step(
        unsafe { context.device().create_image_view(&info, None) },
        "vkCreateImageView(video_probe)",
    )?;
    Ok(OwnedImageView::from_raw(context, handle))
}

fn create_semaphore(context: &GpuContext, step: &'static str) -> Result<OwnedSemaphore, GpuError> {
    // SAFETY: устройство валидно.
    let handle = run_step(
        unsafe {
            context
                .device()
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        },
        step,
    )?;
    Ok(OwnedSemaphore::from_raw(context, handle))
}

#[expect(clippy::too_many_arguments, reason = "все поля vk::ImageMemoryBarrier2")]
pub(super) fn record_image_barrier(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    src_stage: vk::PipelineStageFlags2,
    src_access: vk::AccessFlags2,
    dst_stage: vk::PipelineStageFlags2,
    dst_access: vk::AccessFlags2,
    old_layout: vk::ImageLayout,
    new_layout: vk::ImageLayout,
) {
    let barrier = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })];
    let dep = vk::DependencyInfo::default().image_memory_barriers(&barrier);
    // SAFETY: командный буфер открыт для записи, image принадлежит swapchain устройства.
    unsafe { device.cmd_pipeline_barrier2(command_buffer, &dep) };
}
