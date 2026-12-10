use ash::vk;

use super::VideoEncoderError;
use super::direct_write::{DirectWriteBlocker, DirectWriteInputs, DirectWriteRequest, DirectWriteSupport};
use super::plan::{
    VideoEncoderColorMode, VideoEncoderImageCountRequest, compose_layout_for_encoder, plan_video_encoder_swapchain,
    plan_video_encoder_swapchain_for_direct_write, plan_video_encoder_swapchain_with,
};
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

/// Число картинок плана при запросе `request` на поверхности с границами `min`/`max`.
fn planned_image_count(request: VideoEncoderImageCountRequest, min: u32, max: u32) -> u32 {
    let mut support = support_ok();
    support.min_image_count = min;
    support.max_image_count = max;
    let formats = [vk::SurfaceFormatKHR {
        format: vk::Format::R8G8B8A8_UNORM,
        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
    }];
    plan_video_encoder_swapchain_with(
        &support,
        &formats,
        vk::Extent2D {
            width: 1920,
            height: 1080,
        },
        VideoEncoderColorMode::EightBitSdr,
        request,
    )
    .expect("план")
    .image_count
}

#[test]
fn default_image_count_request_keeps_the_old_at_least_five_rule() {
    // Умолчание обязано совпадать с прежним `max(min, 5)` с ограничением сверху: иначе A/B меняет продукт.
    for (min, max, expected) in [(2, 18, 5), (3, 0, 5), (7, 0, 7), (2, 4, 4), (6, 6, 6)] {
        assert_eq!(
            planned_image_count(VideoEncoderImageCountRequest::default(), min, max),
            expected,
            "min {min}, max {max}"
        );
    }
}

#[test]
fn image_count_requests_resolve_against_the_surface_bounds() {
    let at_least = |count| VideoEncoderImageCountRequest::AtLeast { count };
    let plus = |extra| VideoEncoderImageCountRequest::SurfaceMinimumPlus { extra };
    // «Не меньше N»: меньше минимума поверхности не бывает, больше максимума — тоже.
    assert_eq!(planned_image_count(at_least(8), 2, 18), 8);
    assert_eq!(planned_image_count(at_least(1), 3, 18), 3);
    assert_eq!(planned_image_count(at_least(8), 2, 6), 6);
    assert_eq!(
        planned_image_count(at_least(8), 2, 0),
        8,
        "max = 0 — без верхней границы"
    );
    // «Минимум поверхности + запас».
    assert_eq!(planned_image_count(plus(0), 3, 18), 3);
    assert_eq!(planned_image_count(plus(2), 3, 18), 5);
    assert_eq!(planned_image_count(plus(10), 3, 8), 8);
    assert_eq!(
        planned_image_count(plus(u32::MAX), 3, 0),
        u32::MAX,
        "насыщение, не переполнение"
    );
}

/// Поверхность Adreno 740 из дампа телефона: `STORAGE` перечислен среди поддержанных usage.
fn support_with_storage() -> SurfaceSupport {
    SurfaceSupport {
        supported_usage: vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::STORAGE,
        ..support_ok()
    }
}

fn plan_for_direct_write(
    support: &SurfaceSupport,
    surface_formats: &[vk::SurfaceFormatKHR],
    mode: VideoEncoderColorMode,
    inputs: &DirectWriteInputs<'_>,
) -> super::plan::VideoEncoderSwapchainPlan {
    plan_video_encoder_swapchain_for_direct_write(
        support,
        surface_formats,
        vk::Extent2D {
            width: 3840,
            height: 2160,
        },
        mode,
        VideoEncoderImageCountRequest::DEFAULT,
        inputs,
    )
    .expect("план swapchain кодера")
}

fn surface_format(format: vk::Format) -> vk::SurfaceFormatKHR {
    vk::SurfaceFormatKHR {
        format,
        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
    }
}

#[test]
fn storage_usage_is_requested_only_when_surface_format_and_device_all_allow_it() {
    let formats = [
        surface_format(vk::Format::A2B10G10R10_UNORM_PACK32),
        surface_format(vk::Format::R8G8B8A8_UNORM),
    ];
    let storage_formats = [vk::Format::A2B10G10R10_UNORM_PACK32, vk::Format::R8G8B8A8_UNORM];
    let allowed = DirectWriteInputs {
        request: DirectWriteRequest::Wanted,
        device_writes_without_format: true,
        storage_image_formats: &storage_formats,
    };
    for mode in [VideoEncoderColorMode::TenBitLog, VideoEncoderColorMode::EightBitSdr] {
        let plan = plan_for_direct_write(&support_with_storage(), &formats, mode, &allowed);
        assert_eq!(plan.direct_write, DirectWriteSupport::Available, "{mode:?}");
        assert_eq!(
            plan.usage,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::STORAGE,
            "{mode:?}: swapchain обязан запросить STORAGE"
        );
    }
    // Любое одно «нет» оставляет swapchain побитово прежним (только COLOR_ATTACHMENT).
    let no_device_feature = DirectWriteInputs {
        device_writes_without_format: false,
        ..allowed
    };
    let not_wanted = DirectWriteInputs {
        request: DirectWriteRequest::NotWanted,
        ..allowed
    };
    for (support, inputs, blocker) in [
        (support_ok(), allowed, DirectWriteBlocker::SurfaceLacksStorageUsage),
        (
            support_with_storage(),
            no_device_feature,
            DirectWriteBlocker::DeviceLacksWriteWithoutFormat,
        ),
        (support_with_storage(), not_wanted, DirectWriteBlocker::NotRequested),
    ] {
        let plan = plan_for_direct_write(&support, &formats, VideoEncoderColorMode::TenBitLog, &inputs);
        assert_eq!(plan.direct_write.blocker(), Some(blocker));
        assert_eq!(plan.usage, vk::ImageUsageFlags::COLOR_ATTACHMENT, "{blocker:?}");
    }
}

#[test]
fn the_bgra_fallback_format_never_gets_a_storage_swapchain() {
    // На телефоне у B8G8R8A8_UNORM нет STORAGE_IMAGE: если поверхность выдала только его, остаётся путь с копией.
    let bgra_only = [surface_format(vk::Format::B8G8R8A8_UNORM)];
    let inputs = DirectWriteInputs {
        request: DirectWriteRequest::Wanted,
        device_writes_without_format: true,
        storage_image_formats: &[vk::Format::R8G8B8A8_UNORM, vk::Format::A2B10G10R10_UNORM_PACK32],
    };
    let plan = plan_for_direct_write(
        &support_with_storage(),
        &bgra_only,
        VideoEncoderColorMode::EightBitSdr,
        &inputs,
    );
    assert_eq!(plan.surface_format.format, vk::Format::B8G8R8A8_UNORM);
    assert_eq!(
        plan.direct_write.blocker(),
        Some(DirectWriteBlocker::FormatLacksStorageImage(vk::Format::B8G8R8A8_UNORM))
    );
    assert_eq!(plan.usage, vk::ImageUsageFlags::COLOR_ATTACHMENT);
}

#[test]
fn the_old_planner_entry_points_keep_the_color_attachment_only_swapchain() {
    let formats = [surface_format(vk::Format::R8G8B8A8_UNORM)];
    let plan = plan_video_encoder_swapchain(
        &support_with_storage(),
        &formats,
        vk::Extent2D {
            width: 1920,
            height: 1080,
        },
        VideoEncoderColorMode::EightBitSdr,
    )
    .expect("план без прямой записи");
    assert_eq!(plan.usage, vk::ImageUsageFlags::COLOR_ATTACHMENT);
    assert_eq!(plan.direct_write.blocker(), Some(DirectWriteBlocker::NotRequested));
}
