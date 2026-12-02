//! Простейший однопроходный демозаик: билинейная интерполяция 3×3 по мозаике Bayer.
//!
//! Нижняя граница цены и качества для развилки `denoise 07` (`16b`): без оценки направления края,
//! поэтому на мелкой фактуре и резких границах ожидаются «молния» и цветная кайма.

use super::super::planes::mirror_index;
use crate::cfa::{BayerPattern, RgbChannel};
use crate::image::{LinearCameraRgb, WhiteBalancedMosaic, space};

/// Читает отсчёт мозаики с зеркальным отражением координат (без повтора края, сохраняет CFA-чётность).
#[inline]
fn sample_mirrored(mosaic: &WhiteBalancedMosaic, x: i32, y: i32) -> f32 {
    let size = mosaic.size();
    let cx = mirror_index(x as isize, size.width as usize) as u32;
    let cy = mirror_index(y as isize, size.height as usize) as u32;
    mosaic.sample(cx, cy)
}

/// Восстанавливает `[R, G, B]` в пикселе `(x, y)` билинейной интерполяцией 3×3.
fn bilinear_at(mosaic: &WhiteBalancedMosaic, pattern: BayerPattern, x: i32, y: i32) -> [f32; 3] {
    let centre = sample_mirrored(mosaic, x, y);
    let left = sample_mirrored(mosaic, x - 1, y);
    let right = sample_mirrored(mosaic, x + 1, y);
    let up = sample_mirrored(mosaic, x, y - 1);
    let down = sample_mirrored(mosaic, x, y + 1);

    let channel = pattern.channel_at(x as u32, y as u32);
    match channel {
        RgbChannel::Red => {
            let green = 0.25 * (left + right + up + down);
            let diag = 0.25
                * (sample_mirrored(mosaic, x - 1, y - 1)
                    + sample_mirrored(mosaic, x + 1, y - 1)
                    + sample_mirrored(mosaic, x - 1, y + 1)
                    + sample_mirrored(mosaic, x + 1, y + 1));
            [centre, green, diag]
        }
        RgbChannel::Blue => {
            let green = 0.25 * (left + right + up + down);
            let diag = 0.25
                * (sample_mirrored(mosaic, x - 1, y - 1)
                    + sample_mirrored(mosaic, x + 1, y - 1)
                    + sample_mirrored(mosaic, x - 1, y + 1)
                    + sample_mirrored(mosaic, x + 1, y + 1));
            [diag, green, centre]
        }
        RgbChannel::Green => {
            let horizontal = 0.5 * (left + right);
            let vertical = 0.5 * (up + down);
            // Строка с красными пикселями даёт R по горизонтали и B по вертикали; иначе наоборот.
            if pattern.row_has_red(y as u32) {
                [horizontal, centre, vertical]
            } else {
                [vertical, centre, horizontal]
            }
        }
    }
}

/// Билинейный демозаик полного разрешения (3×3).
pub(super) fn demosaic_bilinear(mosaic: &WhiteBalancedMosaic) -> LinearCameraRgb {
    let size = mosaic.size();
    let pattern = mosaic.pattern();
    let mut pixels = Vec::with_capacity(size.pixel_count() as usize);
    for y in 0..size.height as i32 {
        for x in 0..size.width as i32 {
            pixels.push(bilinear_at(mosaic, pattern, x, y));
        }
    }
    LinearCameraRgb::from_stage_output(size, pixels, space::CameraRgb)
}
