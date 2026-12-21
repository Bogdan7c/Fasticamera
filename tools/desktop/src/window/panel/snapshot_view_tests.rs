//! Проверки уменьшения снимка для панели.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use gpu_vulkan::swapchain::DisplayColorSpace;

use super::*;

fn image(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> ScreenImage {
    let mut rgba8 = Vec::new();
    for y in 0..height {
        for x in 0..width {
            rgba8.extend(pixel(x, y));
        }
    }
    ScreenImage {
        width,
        height,
        color_space: DisplayColorSpace::Srgb,
        rgba8,
    }
}

#[test]
fn blocks_are_averaged_per_channel() {
    // Блок 2×2: красный пиксель 200 и три чёрных → красный канал 50; альфа везде 255.
    let source = image(4, 2, |x, y| {
        if (x, y) == (0, 0) {
            [200, 0, 0, 255]
        } else {
            [0, 0, 0, 255]
        }
    });

    let preview = downscale_to_color_image(&source, 2);

    assert_eq!(preview.size, [2, 1]);
    assert_eq!(preview.pixels[0].r(), 50);
    assert_eq!(preview.pixels[0].a(), 255);
    assert_eq!(preview.pixels[1].r(), 0);
}

#[test]
fn phone_frame_shrinks_to_the_documented_preview_size() {
    let source = image(1080, 2412, |_, _| [10, 20, 30, 255]);

    let preview = downscale_to_color_image(&source, PREVIEW_DOWNSCALE);

    assert_eq!(preview.size, [270, 603]);
    assert_eq!(preview.pixels[0].g(), 20);
}

#[test]
fn ragged_edges_are_dropped_and_zero_factor_is_one() {
    let source = image(5, 3, |x, _| [x as u8 * 10, 0, 0, 255]);
    assert_eq!(downscale_to_color_image(&source, 2).size, [2, 1]);
    assert_eq!(downscale_to_color_image(&source, 0).size, [5, 3]);
}
