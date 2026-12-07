use ash::vk;

use super::VideoEncoderError;
use super::plan::{VideoEncoderColorMode, compose_layout_for_encoder, plan_video_encoder_swapchain};
use crate::compositor::LogicalRect;
use crate::swapchain::SurfaceSupport;
use crate::test_pattern::SurfaceTransform;

fn support_ok() -> SurfaceSupport {
    SurfaceSupport {
        min_image_count: 2,
        max_image_count: 18,
        current_extent: None,
        min_image_extent: vk::Extent2D { width: 16, height: 16 },
        max_image_extent: vk::Extent2D {
            width: 4096,
            height: 4096,
        },
        current_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
        supported_composite_alpha: vk::CompositeAlphaFlagsKHR::OPAQUE | vk::CompositeAlphaFlagsKHR::INHERIT,
        supported_usage: vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST,
    }
}

#[test]
fn ten_bit_hlg_prefers_hlg_color_space_and_falls_back_to_srgb() {
    let formats = [
        vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        },
        vk::SurfaceFormatKHR {
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        },
        vk::SurfaceFormatKHR {
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            color_space: vk::ColorSpaceKHR::HDR10_HLG_EXT,
        },
    ];
    let plan = plan_video_encoder_swapchain(
        &support_ok(),
        &formats,
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        VideoEncoderColorMode::TenBitHlg,
    )
    .expect("hlg plan");
    assert_eq!(plan.surface_format.format, vk::Format::A2B10G10R10_UNORM_PACK32);
    assert_eq!(plan.surface_format.color_space, vk::ColorSpaceKHR::HDR10_HLG_EXT);
    assert_eq!(plan.image_count, 5);
}

#[test]
fn ten_bit_pq_and_log_select_appropriate_formats_and_color_spaces() {
    let formats = [
        vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        },
        vk::SurfaceFormatKHR {
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        },
        vk::SurfaceFormatKHR {
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            color_space: vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        },
    ];
    let extent = vk::Extent2D {
        width: 3840,
        height: 2160,
    };
    let pq =
        plan_video_encoder_swapchain(&support_ok(), &formats, extent, VideoEncoderColorMode::TenBitPq).expect("pq");
    assert_eq!(pq.surface_format.format, vk::Format::A2B10G10R10_UNORM_PACK32);
    assert_eq!(pq.surface_format.color_space, vk::ColorSpaceKHR::HDR10_ST2084_EXT);

    let log =
        plan_video_encoder_swapchain(&support_ok(), &formats, extent, VideoEncoderColorMode::TenBitLog).expect("log");
    assert_eq!(log.surface_format.format, vk::Format::A2B10G10R10_UNORM_PACK32);
    assert_eq!(log.surface_format.color_space, vk::ColorSpaceKHR::SRGB_NONLINEAR);

    let eight_bit_only = [formats[0]];
    assert!(matches!(
        plan_video_encoder_swapchain(&support_ok(), &eight_bit_only, extent, VideoEncoderColorMode::TenBitPq),
        Err(VideoEncoderError::NoSuitableFormat { .. })
    ));
    assert!(matches!(
        plan_video_encoder_swapchain(&support_ok(), &eight_bit_only, extent, VideoEncoderColorMode::TenBitLog),
        Err(VideoEncoderError::NoSuitableFormat { .. })
    ));
}

#[test]
fn eight_bit_sdr_selects_rgba8_srgb() {
    let formats = [
        vk::SurfaceFormatKHR {
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            color_space: vk::ColorSpaceKHR::HDR10_HLG_EXT,
        },
        vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        },
    ];
    let plan = plan_video_encoder_swapchain(
        &support_ok(),
        &formats,
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        VideoEncoderColorMode::EightBitSdr,
    )
    .expect("sdr plan");
    assert_eq!(plan.surface_format.format, vk::Format::R8G8B8A8_UNORM);
    assert_eq!(plan.surface_format.color_space, vk::ColorSpaceKHR::SRGB_NONLINEAR);
}

#[test]
fn missing_color_attachment_or_format_is_explicit_error() {
    let mut no_attach = support_ok();
    no_attach.supported_usage = vk::ImageUsageFlags::TRANSFER_DST;
    let formats = [vk::SurfaceFormatKHR {
        format: vk::Format::R8G8B8A8_UNORM,
        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
    }];
    assert!(matches!(
        plan_video_encoder_swapchain(
            &no_attach,
            &formats,
            vk::Extent2D {
                width: 1920,
                height: 1080
            },
            VideoEncoderColorMode::EightBitSdr
        ),
        Err(VideoEncoderError::ColorAttachmentUnsupported { .. })
    ));
    assert!(matches!(
        plan_video_encoder_swapchain(
            &support_ok(),
            &formats,
            vk::Extent2D {
                width: 1920,
                height: 1080
            },
            VideoEncoderColorMode::TenBitHlg
        ),
        Err(VideoEncoderError::NoSuitableFormat { .. })
    ));
}

#[test]
fn portrait_source_to_landscape_encoder_uses_rotate90_and_swapped_logical_rect() {
    let (transform, rect) = compose_layout_for_encoder(
        vk::Extent2D {
            width: 1152,
            height: 2048,
        },
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
    );
    assert_eq!(transform, SurfaceTransform::Rotate90);
    assert_eq!(
        rect,
        LogicalRect {
            x: 0,
            y: 0,
            width: 2160,
            height: 3840,
        }
    );

    let (id_transform, id_rect) = compose_layout_for_encoder(
        vk::Extent2D {
            width: 2048,
            height: 1152,
        },
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
    );
    assert_eq!(id_transform, SurfaceTransform::Identity);
    assert_eq!(
        id_rect,
        LogicalRect {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
        }
    );
}
