//! Правило размера превью («картинки для показа») прямого шага: чистая логика без GPU.
//!
//! Экран читает не файловый 4K-кадр, а превью, которое хвост ISP пишет тем же проходом. Пока область видоискателя на
//! экране не больше половины файлового кадра (4K на экране 1080 в ширину: видоискатель 1080×1920, половина кадра
//! 1920×1080 «точка в точку»), половинное превью ничего не теряет, а экранное чтение и запись дешевле в четыре раза.
//! Если экран плотнее (1440 в ширину) или файл мелкий (1080p, 720p), половина мельче видоискателя — берётся полное.
//!
//! Размер видоискателя оценивается сверху: «по ширине экрана» (так лежит видоискатель в продукте); меньший
//! прямоугольник экрана только упрощает условие, поэтому оценка безопасна (ошибается в сторону полного превью).

use ash::vk;
use isp_vulkan::video::VideoPreviewScale;

use crate::config::PreviewScalePolicy;

/// Стороны прямоугольника без привязки к ориентации: `(короткая, длинная)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sides {
    short: u64,
    long: u64,
}

impl Sides {
    fn of(extent: vk::Extent2D) -> Self {
        Self {
            short: u64::from(extent.width.min(extent.height)),
            long: u64::from(extent.width.max(extent.height)),
        }
    }
}

/// Размер видоискателя на экране `display` для файлового кадра `file`: ширина (короткая сторона) экрана и длинная
/// сторона по пропорции файла, в пикселях. Пустой экран или файл дают нули.
fn viewfinder_estimate(file: vk::Extent2D, display: vk::Extent2D) -> Sides {
    let file = Sides::of(file);
    let display = Sides::of(display);
    if file.short == 0 {
        return Sides { short: 0, long: 0 };
    }
    Sides {
        short: display.short,
        long: (display.short * file.long + file.short / 2) / file.short,
    }
}

/// Размер превью прямого шага по политике, файловому кадру и окну показа (логический размер экрана).
pub(in crate::vulkan_backend::camera) fn choose_preview_scale(
    policy: PreviewScalePolicy,
    file: vk::Extent2D,
    display: vk::Extent2D,
) -> VideoPreviewScale {
    match policy {
        PreviewScalePolicy::AlwaysFull => VideoPreviewScale::Full,
        PreviewScalePolicy::AlwaysHalf => VideoPreviewScale::Half,
        PreviewScalePolicy::FitScreen => {
            let half = Sides::of(vk::Extent2D {
                width: file.width / 2,
                height: file.height / 2,
            });
            let viewfinder = viewfinder_estimate(file, display);
            let screen_known = viewfinder.short > 0;
            if screen_known && half.short >= viewfinder.short && half.long >= viewfinder.long {
                VideoPreviewScale::Half
            } else {
                VideoPreviewScale::Full
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(width: u32, height: u32) -> vk::Extent2D {
        vk::Extent2D { width, height }
    }

    #[test]
    fn fit_screen_picks_half_only_when_the_half_frame_still_covers_the_viewfinder_in_pixels() {
        const PHONE: (u32, u32) = (1080, 2412);
        let table = [
            // (файл, экран, ожидаемое превью, почему)
            (
                (3840, 2160),
                PHONE,
                VideoPreviewScale::Half,
                "4K на экране 1080: половина 1920×1080 = видоискатель",
            ),
            (
                (3840, 2160),
                (1440, 3200),
                VideoPreviewScale::Full,
                "4K на экране 1440: половина мельче видоискателя",
            ),
            (
                (1920, 1080),
                PHONE,
                VideoPreviewScale::Full,
                "1080p: половина 960×540 мельче видоискателя",
            ),
            ((1280, 720), PHONE, VideoPreviewScale::Full, "720p"),
            (
                (3840, 2160),
                (1080, 2412),
                VideoPreviewScale::Half,
                "ориентация экрана не важна: сравниваются стороны",
            ),
            (
                (3840, 2160),
                (2412, 1080),
                VideoPreviewScale::Half,
                "экран боком: короткая сторона та же",
            ),
            (
                (3840, 2160),
                (0, 0),
                VideoPreviewScale::Full,
                "экран неизвестен: безопасное полное превью",
            ),
        ];
        for ((fw, fh), (dw, dh), expected, why) in table {
            assert_eq!(
                choose_preview_scale(PreviewScalePolicy::FitScreen, extent(fw, fh), extent(dw, dh)),
                expected,
                "{why}"
            );
        }
    }

    #[test]
    fn the_forced_policies_ignore_the_screen() {
        for (file, display) in [((3840, 2160), (1080, 2412)), ((1280, 720), (1440, 3200))] {
            let (file, display) = (extent(file.0, file.1), extent(display.0, display.1));
            assert_eq!(
                choose_preview_scale(PreviewScalePolicy::AlwaysFull, file, display),
                VideoPreviewScale::Full
            );
            assert_eq!(
                choose_preview_scale(PreviewScalePolicy::AlwaysHalf, file, display),
                VideoPreviewScale::Half
            );
        }
    }
}
