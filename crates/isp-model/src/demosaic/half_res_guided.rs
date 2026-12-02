//! Демозаик «половинное разрешение цветности + направляемое увеличение» (`HalfResGuided`).
//!
//! Идея (постоянно-разностное представление Cok 1987 / Laroche–Prescott 1994, патенты давно
//! истекли): полная яркость (зелёный `G_full`) восстанавливается по 5×5 окну методом
//! Hamilton–Adams, а цветоразности `dr = R − G_at_R` и `db = B − G_at_B` считаются в точных
//! узлах красного и синего каждой ячейки 2×2 (разрешение `W/2 × H/2`, без фазового сдвига к
//! центру ячейки!) и билинейно увеличиваются со своих сдвинутых решёток:
//! `R = G_full + dr_up`, `B = G_full + db_up`.

use crate::cfa::{BayerPattern, CfaCell, RgbChannel};
use crate::image::{LinearCameraRgb, WhiteBalancedMosaic, space};

use super::hamilton_adams::{directional_green_at, sample_mirrored};

/// Смещение `(dx, dy)` внутри квадрата 2×2 для заданного канала (`Red` или `Blue`).
fn channel_offset_in_cell(pattern: BayerPattern, target: RgbChannel) -> (i32, i32) {
    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        if pattern.channel_of_cell(CfaCell::of_pixel(dx, dy)) == target {
            return (dx as i32, dy as i32);
        }
    }
    (0, 0)
}

/// Цветоразность `C(x, y) − G_cross(x, y)` в узле красного/синего ячейки `(cx, cy)` без фазового сдвига.
#[inline]
fn cell_channel_chroma_diff(mosaic: &WhiteBalancedMosaic, offset: (i32, i32), cx: i32, cy: i32) -> f32 {
    let cells_w = (mosaic.size().width / 2) as i32;
    let cells_h = (mosaic.size().height / 2) as i32;
    let cx = cx.clamp(0, cells_w - 1);
    let cy = cy.clamp(0, cells_h - 1);
    let px = cx * 2 + offset.0;
    let py = cy * 2 + offset.1;
    let sample = sample_mirrored(mosaic, px, py);
    let green_at_node = 0.25
        * (sample_mirrored(mosaic, px - 1, py)
            + sample_mirrored(mosaic, px + 1, py)
            + sample_mirrored(mosaic, px, py - 1)
            + sample_mirrored(mosaic, px, py + 1));
    sample - green_at_node
}

/// Билинейно увеличенная цветоразность одного канала по его точной решётке центров `2·cx + offset`.
fn upsample_channel_diff(mosaic: &WhiteBalancedMosaic, offset: (i32, i32), x: i32, y: i32) -> f32 {
    let cells_w = (mosaic.size().width / 2) as i32;
    let cells_h = (mosaic.size().height / 2) as i32;

    let fx = ((x - offset.0) as f32 * 0.5).clamp(0.0, (cells_w - 1) as f32);
    let fy = ((y - offset.1) as f32 * 0.5).clamp(0.0, (cells_h - 1) as f32);

    let cx0 = fx.floor() as i32;
    let cy0 = fy.floor() as i32;
    let cx1 = (cx0 + 1).min(cells_w - 1);
    let cy1 = (cy0 + 1).min(cells_h - 1);
    let tx = fx - cx0 as f32;
    let ty = fy - cy0 as f32;

    let d00 = cell_channel_chroma_diff(mosaic, offset, cx0, cy0);
    let d10 = cell_channel_chroma_diff(mosaic, offset, cx1, cy0);
    let d01 = cell_channel_chroma_diff(mosaic, offset, cx0, cy1);
    let d11 = cell_channel_chroma_diff(mosaic, offset, cx1, cy1);

    let d0 = d00 + (d10 - d00) * tx;
    let d1 = d01 + (d11 - d01) * tx;
    d0 + (d1 - d0) * ty
}

/// Однопроходный демозаик «полная направленная яркость + половинный цвет».
pub(super) fn demosaic_half_res_guided(mosaic: &WhiteBalancedMosaic) -> LinearCameraRgb {
    let size = mosaic.size();
    let pattern = mosaic.pattern();
    let r_offset = channel_offset_in_cell(pattern, RgbChannel::Red);
    let b_offset = channel_offset_in_cell(pattern, RgbChannel::Blue);

    let mut pixels = Vec::with_capacity(size.pixel_count() as usize);
    for y in 0..size.height as i32 {
        for x in 0..size.width as i32 {
            let g_full = directional_green_at(mosaic, pattern, x, y);
            let dr = upsample_channel_diff(mosaic, r_offset, x, y);
            let db = upsample_channel_diff(mosaic, b_offset, x, y);
            pixels.push([g_full + dr, g_full, g_full + db]);
        }
    }
    LinearCameraRgb::from_stage_output(size, pixels, space::CameraRgb)
}
