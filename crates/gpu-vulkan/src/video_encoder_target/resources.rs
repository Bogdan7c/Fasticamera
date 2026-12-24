//! Создание ресурсов цели кодера: картинки (swapchain поверхности или свои), представления, семафоры, компоновщики.
//!
//! Вынесено из `target.rs` по смыслу: цель владеет жизнью ресурсов и их уничтожением, а здесь они только строятся.
//! Порядок полей [`Resources`] задаёт порядок уничтожения.

use ash::vk;

use super::attach_timing::{StageClock, VideoEncoderAttachTimings};
use super::direct_write::DirectWriteInputs;
use super::image_source::{ImageSource, SwapchainImages};
use super::plan::{VideoEncoderSwapchainPlan, plan_video_encoder_swapchain_for_direct_write};
use super::target::{VideoEncoderInfo, VideoEncoderSurfaceFacts};
use super::{VideoEncoderColorMode, VideoEncoderError, VideoEncoderTargetConfig};
use crate::compositor::ImageCompositor;
use crate::context::GpuContext;
use crate::error::{GpuError, run_step};
use crate::live_objects::{OwnedImageView, OwnedSemaphore, OwnedSwapchain};
use crate::pip_compositor::PipCompositor;
use crate::swapchain::display_timing;
use crate::swapchain::present_fences::PresentTracking;
use crate::swapchain::surface::{PresentationSurface, query_surface};
use crate::swapchain::{SurfaceSupport, swapchain_step};

/// Порядок полей = порядок уничтожения: компоновщики → представления → источник картинок (свои картинки и swapchain
/// уничтожаются после представлений на них).
pub(super) struct Resources {
    pub(super) compositor: ImageCompositor,
    pub(super) pip_compositor: Option<PipCompositor>,
    pub(super) views: Vec<OwnedImageView>,
    pub(super) images: Vec<vk::Image>,
    /// Буфер копии на каждую картинку (только ПК; пуст, пока копии не просили).
    #[cfg(not(target_os = "android"))]
    pub(super) readbacks: Vec<crate::image_readback::ImageReadback>,
    pub(super) source: ImageSource,
}

pub(super) fn build_resources(
    context: &GpuContext,
    presentation: &PresentationSurface,
    extent: vk::Extent2D,
    color_mode: VideoEncoderColorMode,
    frame_slots: usize,
    config: &VideoEncoderTargetConfig,
) -> Result<(Resources, VideoEncoderInfo), VideoEncoderError> {
    let mut clock = StageClock::start();
    let surface = presentation.create_vulkan_surface(context)?;
    let surface_create = clock.lap();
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
    #[cfg(not(target_os = "android"))]
    let plan = with_copy_usage(plan, &support, config)?;
    let surface_query = clock.lap();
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
    let swapchain_create = clock.lap();
    // SAFETY: swapchain только что создан.
    let images = swapchain_step(
        unsafe { loader.get_swapchain_images(swapchain.handle()) },
        "vkGetSwapchainImagesKHR(video_probe)",
    )?;
    let mut views = Vec::with_capacity(images.len());
    for &image in &images {
        views.push(create_view(context, image, plan.surface_format.format)?);
    }
    let images_and_views = clock.lap();
    let compositor = ImageCompositor::new(context, plan.surface_format.format, frame_slots)?;
    let compositor_time = clock.lap();
    let mut acquire_semaphores = Vec::with_capacity(frame_slots);
    for _ in 0..frame_slots {
        acquire_semaphores.push(create_semaphore(context, "vkCreateSemaphore(video acquire)")?);
    }
    let mut render_finished = Vec::with_capacity(images.len());
    for _ in 0..images.len() {
        render_finished.push(create_semaphore(context, "vkCreateSemaphore(video render_finished)")?);
    }
    let present_tracking = PresentTracking::for_context(context, config.present_fence_capacity);
    let sync_objects = clock.lap();
    let mut info = VideoEncoderInfo {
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
        attach_timings: VideoEncoderAttachTimings::default(),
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
    // Карточка `Dual-Cam` рисуется поверх кадра прямой записи: её пайплайны собираются сразу, при прямой записи, чтобы
    // на пути кадра (включение `Dual-Cam` посреди записи) ничего не компилировалось. Без прямой записи компоновщик
    // PiP создаётся лениво на первом двухслойном кадре, как раньше.
    clock.lap();
    let pip_compositor = if plan.direct_write.is_available() {
        Some(PipCompositor::new(context, plan.surface_format.format, frame_slots)?)
    } else {
        None
    };
    let pip_compositor_time = clock.lap();
    info.attach_timings = VideoEncoderAttachTimings {
        surface_create,
        surface_query,
        swapchain_create,
        images_and_views,
        compositor: compositor_time,
        sync_objects,
        pip_compositor: pip_compositor_time,
        total: clock.total(),
    };
    #[cfg(not(target_os = "android"))]
    let readbacks = std::iter::repeat_with(Default::default).take(images.len()).collect();
    let resources = Resources {
        #[cfg(not(target_os = "android"))]
        readbacks,
        compositor,
        pip_compositor,
        views,
        images,
        source: ImageSource::Swapchain(SwapchainImages {
            present_tracking,
            swapchain,
            acquire_semaphores,
            render_finished,
            _surface: surface,
        }),
    };
    Ok((resources, info))
}

/// Добавляет право копии, если цель подключают с копиями картинок (суммы кадров на ПК).
#[cfg(not(target_os = "android"))]
fn with_copy_usage(
    mut plan: VideoEncoderSwapchainPlan,
    support: &SurfaceSupport,
    config: &VideoEncoderTargetConfig,
) -> Result<VideoEncoderSwapchainPlan, VideoEncoderError> {
    if config.copies_images() {
        if !support.supported_usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
            return Err(VideoEncoderError::ImageCopyUnsupported {
                supported: support.supported_usage,
            });
        }
        plan.usage |= vk::ImageUsageFlags::TRANSFER_SRC;
    }
    Ok(plan)
}

pub(super) fn create_view(
    context: &GpuContext,
    image: vk::Image,
    format: vk::Format,
) -> Result<OwnedImageView, GpuError> {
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
    // SAFETY: image жива (картинка swapchain или своя картинка цели) и имеет этот формат.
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
