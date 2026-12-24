//! Создание ресурсов цели со своими картинками (только ПК): картинки кодера, переводчик в YUV, буферы готовых кадров
//! и те же компоновщики, что у swapchain.

use ash::vk;
use shell_contract::ready_frame::ReadyFrameRequest;

use super::attach_timing::{StageClock, VideoEncoderAttachTimings};
use super::direct_write::{DirectWriteInputs, judge_direct_write};
use super::image_source::ImageSource;
use super::own_images::{OwnImage, OwnImages};
use super::resources::{Resources, create_view};
use super::target::{VideoEncoderInfo, VideoEncoderSurfaceFacts};
use super::{VideoEncoderColorMode, VideoEncoderError, VideoEncoderTargetConfig};
use crate::compositor::ImageCompositor;
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::pip_compositor::PipCompositor;
use crate::yuv_convert::YuvConverter;

/// Формат своей картинки: тот же, что выбирают политики swapchain на телефоне.
fn own_format(color_mode: VideoEncoderColorMode) -> vk::Format {
    match color_mode {
        VideoEncoderColorMode::EightBitSdr => vk::Format::R8G8B8A8_UNORM,
        VideoEncoderColorMode::TenBitHlg | VideoEncoderColorMode::TenBitPq | VideoEncoderColorMode::TenBitLog => {
            vk::Format::A2B10G10R10_UNORM_PACK32
        }
    }
}

pub(super) fn build_own_resources(
    context: &GpuContext,
    extent: vk::Extent2D,
    color_mode: VideoEncoderColorMode,
    frame_slots: usize,
    config: &VideoEncoderTargetConfig,
    request: ReadyFrameRequest,
) -> Result<(Resources, VideoEncoderInfo), VideoEncoderError> {
    let mut clock = StageClock::start();
    check_extent(context, extent)?;
    if request.pixels.frame_bytes(extent.width, extent.height).is_none() {
        return Err(VideoEncoderError::ReadyFrameOddExtent {
            width: extent.width,
            height: extent.height,
        });
    }
    let format = own_format(color_mode);
    // Что цель делает с картинкой: рисует в неё, читает шейдером перевода и копирует (суммы кадров); `STORAGE` — для
    // прямой записи ISP, если его допускают формат и устройство (правила те же, что у swapchain).
    let mut supported_usage =
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
    let storage_formats: &[vk::Format] = if context
        .optimal_tiling_features(format)
        .contains(vk::FormatFeatureFlags::STORAGE_IMAGE)
    {
        supported_usage |= vk::ImageUsageFlags::STORAGE;
        &[format]
    } else {
        &[]
    };
    let direct_write = judge_direct_write(
        &DirectWriteInputs {
            request: config.direct_write,
            device_writes_without_format: context.capabilities().storage_image_write_without_format,
            storage_image_formats: storage_formats,
        },
        supported_usage,
        format,
    );
    let mut usage = supported_usage;
    if !direct_write.is_available() {
        usage &= !vk::ImageUsageFlags::STORAGE;
    }
    // Картинок не больше буферов: полученный кадр всегда держит по одному из того и другого.
    let image_count = config
        .image_count_request
        .resolve(1, 0)
        .min(request.buffers.get())
        .max(1) as usize;
    let surface_query = clock.lap();
    let images = (0..image_count)
        .map(|_| OwnImage::new(context, extent, format, usage))
        .collect::<Result<Vec<_>, _>>()?;
    let converter = YuvConverter::new(context, extent, request.pixels, request.matrix, image_count)?;
    let own = OwnImages::new(context, converter, images, frame_slots, request)?;
    let images = own.image_handles();
    let mut views = Vec::with_capacity(images.len());
    for &image in &images {
        views.push(create_view(context, image, format)?);
    }
    let images_and_views = clock.lap();
    let compositor = ImageCompositor::new(context, format, frame_slots)?;
    let compositor_time = clock.lap();
    let pip_compositor = if direct_write.is_available() {
        Some(PipCompositor::new(context, format, frame_slots)?)
    } else {
        None
    };
    let pip_compositor_time = clock.lap();
    let info = VideoEncoderInfo {
        format,
        // У своей картинки нет поверхности, а значит и цветового пространства показа; поле — только для отчётов.
        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        extent,
        usage,
        image_count,
        display_timing_supported: false,
        surface: VideoEncoderSurfaceFacts {
            min_image_count: 1,
            max_image_count: 0,
            supported_usage,
            image_count_request: config.image_count_request,
            direct_write,
        },
        attach_timings: VideoEncoderAttachTimings {
            surface_query,
            images_and_views,
            compositor: compositor_time,
            pip_compositor: pip_compositor_time,
            total: clock.total(),
            ..VideoEncoderAttachTimings::default()
        },
    };
    tracing::info!(
        target: "fasticamera::gpu::video_encoder",
        ?format,
        image_count,
        buffers = request.buffers.get(),
        pixels = ?request.pixels,
        matrix = ?request.matrix,
        direct_write = ?direct_write,
        "цель кодера со своими картинками: готовый кадр отдаётся байтами"
    );
    let readbacks = std::iter::repeat_with(Default::default).take(image_count).collect();
    let resources = Resources {
        compositor,
        pip_compositor,
        views,
        images,
        readbacks,
        source: ImageSource::Own(Box::new(own)),
    };
    Ok((resources, info))
}

fn check_extent(context: &GpuContext, extent: vk::Extent2D) -> Result<(), VideoEncoderError> {
    let vk::Extent2D { width, height } = extent;
    if width == 0 || height == 0 {
        return Err(VideoEncoderError::ZeroExtent);
    }
    let limit = context.max_image_dimension_2d();
    if width > limit || height > limit {
        return Err(VideoEncoderError::Gpu(GpuError::InvalidArgument {
            what: format!("картинка кодера {width}x{height} больше лимита устройства {limit}"),
        }));
    }
    Ok(())
}
