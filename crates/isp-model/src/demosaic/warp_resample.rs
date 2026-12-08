//! Билинейный 4-фазный ресемплер очищенной мозаики CFA 2×2 по сетке варпа (`WarpGrid`).
//!
//! Является точным CPU-эталоном для compute-шейдера `video_fused_warp_*` (`isp-vulkan`, сессия `07`):
//! каждая из четырёх фаз Bayer (`(0,0)`, `(1,0)`, `(0,1)`, `(1,1)`) интерполируется билинейно
//! внутри активной области `[0..cell_w - 1] × [0..cell_h - 1]` с зажимом к краю (`CLAMP_TO_EDGE`),
//! а две зелёные фазы смешиваются с quincunx-весом (0 размытия в целых узлах G).

use crate::cfa::{BayerPattern, CfaCell, RgbChannel};

#[inline]
fn clamp_bilinear_phase(cells: &[[f32; 4]], cell_w: u32, cell_h: u32, phase: usize, fx: f32, fy: f32) -> f32 {
    let max_x = cell_w.saturating_sub(1) as f32;
    let max_y = cell_h.saturating_sub(1) as f32;
    let cx = fx.clamp(0.0, max_x);
    let cy = fy.clamp(0.0, max_y);

    let x0 = cx.floor() as u32;
    let y0 = cy.floor() as u32;
    let x1 = (x0 + 1).min(cell_w - 1);
    let y1 = (y0 + 1).min(cell_h - 1);
    let tx = cx - (x0 as f32);
    let ty = cy - (y0 as f32);

    let w = cell_w as usize;
    let v00 = cells[(y0 as usize) * w + (x0 as usize)][phase].max(0.0);
    let v10 = cells[(y0 as usize) * w + (x1 as usize)][phase].max(0.0);
    let v01 = cells[(y1 as usize) * w + (x0 as usize)][phase].max(0.0);
    let v11 = cells[(y1 as usize) * w + (x1 as usize)][phase].max(0.0);

    let top = v00 + tx * (v10 - v00);
    let bot = v01 + tx * (v11 - v01);
    top + ty * (bot - top)
}

#[inline]
fn parity_triangle(coord: f32) -> f32 {
    let shifted = (coord + 1.0) * 0.5;
    let frac = shifted - shifted.floor();
    1.0 - 4.0 * (frac - 0.5).abs()
}

/// Читает `[R, G, B]` в непрерывной координате мозаики `(mx, my)` внутри активного массива ячеек
/// `cells` (`cell_w × cell_h`, значения уже в линейных единицах `≥ 0`, например `cell_dn / 1024.0`).
pub fn sample_warped_bayer_cell_rgb(
    cells: &[[f32; 4]],
    cell_w: u32,
    cell_h: u32,
    pattern: BayerPattern,
    mx: f32,
    my: f32,
) -> [f32; 3] {
    if cell_w == 0 || cell_h == 0 || cells.len() < (cell_w as usize) * (cell_h as usize) {
        return [0.0, 0.0, 0.0];
    }

    let s00 = clamp_bilinear_phase(cells, cell_w, cell_h, 0, mx * 0.5, my * 0.5);
    let s10 = clamp_bilinear_phase(cells, cell_w, cell_h, 1, (mx - 1.0) * 0.5, my * 0.5);
    let s01 = clamp_bilinear_phase(cells, cell_w, cell_h, 2, mx * 0.5, (my - 1.0) * 0.5);
    let s11 = clamp_bilinear_phase(cells, cell_w, cell_h, 3, (mx - 1.0) * 0.5, (my - 1.0) * 0.5);

    let dx = parity_triangle(mx);
    let dy = parity_triangle(my);

    let c00 = pattern.channel_of_cell(CfaCell::of_pixel(0, 0));
    let c10 = pattern.channel_of_cell(CfaCell::of_pixel(1, 0));

    match (c00, c10) {
        // RGGB
        (RgbChannel::Red, RgbChannel::Green) => {
            let w_gb = (0.5 + 0.25 * (dy - dx)).clamp(0.0, 1.0);
            let g = s01 + w_gb * (s10 - s01);
            [s00, g, s11]
        }
        // BGGR
        (RgbChannel::Blue, RgbChannel::Green) => {
            let w_gb = (0.5 + 0.25 * (dy - dx)).clamp(0.0, 1.0);
            let g = s01 + w_gb * (s10 - s01);
            [s11, g, s00]
        }
        // GRBG
        (RgbChannel::Green, RgbChannel::Red) => {
            let w_gr = (0.5 + 0.25 * (dx + dy)).clamp(0.0, 1.0);
            let g = s11 + w_gr * (s00 - s11);
            [s10, g, s01]
        }
        // GBRG
        (RgbChannel::Green, RgbChannel::Blue) => {
            let w_gr = (0.5 + 0.25 * (dx + dy)).clamp(0.0, 1.0);
            let g = s11 + w_gr * (s00 - s11);
            [s01, g, s10]
        }
        _ => [s00, 0.5 * (s10 + s01), s11],
    }
}

/// Билинейная выборка 2D-координаты из сетки узлов `cols × rows` по `(u_out, v_out) ∈ [0..1]²`.
pub fn warp_grid_sample_bilinear(cols: u32, rows: u32, nodes: &[[f32; 2]], u_out: f32, v_out: f32) -> [f32; 2] {
    if cols < 2 || rows < 2 || nodes.len() < (cols as usize) * (rows as usize) {
        return [0.0, 0.0];
    }
    let max_x = cols - 2;
    let max_y = rows - 2;
    let gu = u_out.clamp(0.0, 1.0) * ((cols - 1) as f32);
    let gv = v_out.clamp(0.0, 1.0) * ((rows - 1) as f32);
    let x0 = (gu.floor() as u32).min(max_x);
    let y0 = (gv.floor() as u32).min(max_y);
    let fx = gu - (x0 as f32);
    let fy = gv - (y0 as f32);

    let stride = cols as usize;
    let i00 = (y0 as usize) * stride + (x0 as usize);
    let p00 = nodes[i00];
    let p10 = nodes[i00 + 1];
    let p01 = nodes[i00 + stride];
    let p11 = nodes[i00 + stride + 1];

    let top_x = p00[0] + fx * (p10[0] - p00[0]);
    let bot_x = p01[0] + fx * (p11[0] - p01[0]);
    let top_y = p00[1] + fx * (p10[1] - p00[1]);
    let bot_y = p01[1] + fx * (p11[1] - p01[1]);

    [top_x + fy * (bot_x - top_x), top_y + fy * (bot_y - top_y)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_integer_bayer_positions_preserve_green_without_blur_across_all_patterns() {
        // 4×4 ячейки = 8×8 пикселей: разные значения во всех фазах.
        let mut cells = vec![[0.0_f32; 4]; 16];
        for (idx, cell) in cells.iter_mut().enumerate() {
            let base = (idx as f32) * 0.05 + 0.1;
            *cell = [base, base + 0.01, base + 0.02, base + 0.03];
        }

        for pattern in [
            BayerPattern::RGGB,
            BayerPattern::GRBG,
            BayerPattern::GBRG,
            BayerPattern::BGGR,
        ] {
            for my in 2..=5_u32 {
                for mx in 2..=5_u32 {
                    let cx = (mx / 2) as usize;
                    let cy = (my / 2) as usize;
                    let phase = (((my % 2) * 2) + (mx % 2)) as usize;
                    let raw_val = cells[cy * 4 + cx][phase];
                    let rgb = sample_warped_bayer_cell_rgb(&cells, 4, 4, pattern, mx as f32, my as f32);
                    let ch = pattern.channel_at(mx, my);
                    let got = rgb[ch.index()];
                    assert!(
                        (got - raw_val).abs() < 1e-6,
                        "{pattern:?} at ({mx}, {my}): expected {raw_val}, got {got}"
                    );
                }
            }
        }
    }

    #[test]
    fn bilinear_warp_grid_matches_corners_and_midpoint() {
        let nodes = [[10.0, 20.0], [110.0, 20.0], [10.0, 70.0], [110.0, 70.0]];
        assert_eq!(warp_grid_sample_bilinear(2, 2, &nodes, 0.0, 0.0), [10.0, 20.0]);
        assert_eq!(warp_grid_sample_bilinear(2, 2, &nodes, 1.0, 1.0), [110.0, 70.0]);
        assert_eq!(warp_grid_sample_bilinear(2, 2, &nodes, 0.5, 0.5), [60.0, 45.0]);
    }
}
