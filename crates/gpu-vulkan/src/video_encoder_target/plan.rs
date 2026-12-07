//! Чистый выбор параметров swapchain и компоновки для входной поверхности видеокодера.

use ash::vk;

use super::VideoEncoderError;
use crate::compositor::LogicalRect;
use crate::swapchain::SurfaceSupport;
use crate::test_pattern::SurfaceTransform;

/// Цветовой режим входной поверхности видеокодера (DN74).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoderColorMode {
    /// 10 бит HLG (`A2B10G10R10`/`A2R10G10B10` + `HDR10_HLG_EXT`, запасной `SRGB_NONLINEAR`).
    TenBitHlg,
    /// 10 бит HDR10 PQ (`A2B10G10R10`/`A2R10G10B10` + `HDR10_ST2084_EXT`, запасной `SRGB_NONLINEAR`).
    TenBitPq,
    /// 10 бит LOG ACEScct (`A2B10G10R10`/`A2R10G10B10` + `SRGB_NONLINEAR`, без HDR-флагов).
    TenBitLog,
    /// 8 бит SDR (`R8G8B8A8_UNORM`/`B8G8R8A8_UNORM` + `SRGB_NONLINEAR`).
    EightBitSdr,
}

/// Итог выбора параметров swapchain кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncoderSwapchainPlan {
    pub surface_format: vk::SurfaceFormatKHR,
    pub image_count: u32,
    pub extent: vk::Extent2D,
    pub transform: vk::SurfaceTransformFlagsKHR,
    pub composite_alpha: vk::CompositeAlphaFlagsKHR,
    pub usage: vk::ImageUsageFlags,
}

const TEN_BIT_FORMATS: [vk::Format; 2] = [
    vk::Format::A2B10G10R10_UNORM_PACK32,
    vk::Format::A2R10G10B10_UNORM_PACK32,
];

const EIGHT_BIT_FORMATS: [vk::Format; 2] = [vk::Format::R8G8B8A8_UNORM, vk::Format::B8G8R8A8_UNORM];

const ALPHA_PREFERENCE: [vk::CompositeAlphaFlagsKHR; 4] = [
    vk::CompositeAlphaFlagsKHR::OPAQUE,
    vk::CompositeAlphaFlagsKHR::INHERIT,
    vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
    vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
];

/// Выбирает формат, цветовое пространство и число картинок swapchain для видеокодера.
pub fn plan_video_encoder_swapchain(
    support: &SurfaceSupport,
    formats: &[vk::SurfaceFormatKHR],
    extent: vk::Extent2D,
    mode: VideoEncoderColorMode,
) -> Result<VideoEncoderSwapchainPlan, VideoEncoderError> {
    if extent.width == 0 || extent.height == 0 {
        return Err(VideoEncoderError::ZeroExtent);
    }
    if !support.supported_usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
        return Err(VideoEncoderError::ColorAttachmentUnsupported {
            supported: support.supported_usage,
        });
    }
    check_extent(support, extent)?;

    let surface_format = select_surface_format(formats, mode).ok_or_else(|| VideoEncoderError::NoSuitableFormat {
        mode,
        available: formats.to_vec(),
    })?;

    let composite_alpha = ALPHA_PREFERENCE
        .into_iter()
        .find(|flag| support.supported_composite_alpha.contains(*flag))
        .ok_or(VideoEncoderError::NoCompositeAlpha {
            supported: support.supported_composite_alpha,
        })?;

    // Не меньше 5 картинок в swapchain кодера: поглощает всплески I-кадров и хвостовые пики ISP
    // без блокировки конвейера видоискателя (`EncoderBusy`).
    let wanted = support.min_image_count.max(5);
    let image_count = if support.max_image_count == 0 {
        wanted
    } else {
        wanted.min(support.max_image_count)
    };

    Ok(VideoEncoderSwapchainPlan {
        surface_format,
        image_count,
        extent,
        transform: support.current_transform,
        composite_alpha,
        usage: vk::ImageUsageFlags::COLOR_ATTACHMENT,
    })
}

/// Вычисляет поворот и логический прямоугольник назначения для компоновки кадра видоискателя
/// (`source_extent`) на поверхность кодера (`encoder_extent`).
///
/// Портретное `ViewfinderImage` (высота > ширины) при записи в альбомный буфер кодера (ширина > высоты)
/// поворачивается на 90° против часовой (`SurfaceTransform::Rotate90` для `ImageCompositor` с
/// логическим размером `height × width`), а контейнер MP4 получает `orientationHint = 90`.
pub fn compose_layout_for_encoder(
    source_extent: vk::Extent2D,
    encoder_extent: vk::Extent2D,
) -> (SurfaceTransform, LogicalRect) {
    let source_portrait = source_extent.height > source_extent.width;
    let target_landscape = encoder_extent.width > encoder_extent.height;
    if source_portrait && target_landscape {
        let logical = vk::Extent2D {
            width: encoder_extent.height,
            height: encoder_extent.width,
        };
        (SurfaceTransform::Rotate90, LogicalRect::covering(logical))
    } else {
        (SurfaceTransform::Identity, LogicalRect::covering(encoder_extent))
    }
}

fn select_surface_format(
    formats: &[vk::SurfaceFormatKHR],
    mode: VideoEncoderColorMode,
) -> Option<vk::SurfaceFormatKHR> {
    match mode {
        VideoEncoderColorMode::TenBitHlg => select_ten_bit(
            formats,
            &[vk::ColorSpaceKHR::HDR10_HLG_EXT, vk::ColorSpaceKHR::SRGB_NONLINEAR],
        ),
        VideoEncoderColorMode::TenBitPq => select_ten_bit(
            formats,
            &[vk::ColorSpaceKHR::HDR10_ST2084_EXT, vk::ColorSpaceKHR::SRGB_NONLINEAR],
        ),
        VideoEncoderColorMode::TenBitLog => select_ten_bit(formats, &[vk::ColorSpaceKHR::SRGB_NONLINEAR]),
        VideoEncoderColorMode::EightBitSdr => {
            for fmt in EIGHT_BIT_FORMATS {
                if let Some(found) = formats
                    .iter()
                    .copied()
                    .find(|f| f.format == fmt && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
                {
                    return Some(found);
                }
            }
            None
        }
    }
}

fn select_ten_bit(
    formats: &[vk::SurfaceFormatKHR],
    color_spaces: &[vk::ColorSpaceKHR],
) -> Option<vk::SurfaceFormatKHR> {
    for &cs in color_spaces {
        for fmt in TEN_BIT_FORMATS {
            if let Some(found) = formats.iter().copied().find(|f| f.format == fmt && f.color_space == cs) {
                return Some(found);
            }
        }
    }
    None
}

fn check_extent(support: &SurfaceSupport, extent: vk::Extent2D) -> Result<(), VideoEncoderError> {
    if let Some(current) = support.current_extent {
        if current.width != extent.width || current.height != extent.height {
            return Err(VideoEncoderError::ExtentRejectedBySurface {
                requested: extent,
                required: current,
            });
        }
        return Ok(());
    }
    let (min, max) = (support.min_image_extent, support.max_image_extent);
    let inside = extent.width >= min.width
        && extent.height >= min.height
        && extent.width <= max.width
        && extent.height <= max.height;
    if inside {
        Ok(())
    } else {
        Err(VideoEncoderError::ExtentOutOfRange {
            requested: extent,
            min,
            max,
        })
    }
}
