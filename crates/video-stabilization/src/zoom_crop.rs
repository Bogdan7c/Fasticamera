//! Расчёт пользовательского цифрового зума и построение сетки кадрирования без стаба (`сессия video 08`).

use camera_contract::geometry::{PixelRect, PixelSize};

use crate::config::GridDimensions;
use crate::still_reference::StillReference;
use crate::warp_grid::WarpGrid;

/// Нормализованный пользовательский цифровой зум относительно вписанного в `valid_area` окна.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ResolvedUserZoom {
    /// Множитель кропа сверх вписанного 1:1 окна (`>= 1.0`).
    pub(crate) scale: f64,
    /// Центр прямоугольника зума в нормированных координатах `valid_area` (`[0..1]²`).
    pub(crate) center_uv: [f64; 2],
}

impl Default for ResolvedUserZoom {
    fn default() -> Self {
        Self {
            scale: 1.0,
            center_uv: [0.5, 0.5],
        }
    }
}

/// Вычисляет масштаб и центр пользовательского цифрового зума из прямоугольника `user_zoom_crop`
/// внутри `valid_area` для выходного кадра `output_extent`.
pub(crate) fn resolve_user_zoom(
    valid_area: PixelRect,
    user_zoom_crop: Option<PixelRect>,
    output_extent: PixelSize,
) -> ResolvedUserZoom {
    let Some(crop) = user_zoom_crop else {
        return ResolvedUserZoom::default();
    };
    let va_w = f64::from(valid_area.size.width.max(1));
    let va_h = f64::from(valid_area.size.height.max(1));
    let out_w = f64::from(output_extent.width.max(2));
    let out_h = f64::from(output_extent.height.max(2));
    let out_aspect = out_w / out_h;
    let sensor_aspect = va_w / va_h;

    let inscribed_w = if sensor_aspect >= out_aspect {
        va_h * out_aspect
    } else {
        va_w
    };

    let cw = f64::from(crop.size.width.max(1));
    let ch = f64::from(crop.size.height.max(1));
    let crop_aspect = cw / ch;
    let fit_w = if crop_aspect >= out_aspect { ch * out_aspect } else { cw };

    let scale = (inscribed_w / fit_w.max(1.0)).max(1.0);
    if scale <= 1.0 + 1e-4 {
        return ResolvedUserZoom::default();
    }

    let center_u = ((f64::from(crop.left) + 0.5 * cw - f64::from(valid_area.left)) / va_w).clamp(0.0, 1.0);
    let center_v = ((f64::from(crop.top) + 0.5 * ch - f64::from(valid_area.top)) / va_h).clamp(0.0, 1.0);
    ResolvedUserZoom {
        scale,
        center_uv: [center_u, center_v],
    }
}

/// Строит чистую билинейную сетку кадрирования без стабилизационного варпа для прямоугольника
/// `crop_rect` внутри `valid_area` (используется при `StabilizationMode::Off` с цифровым зумом
/// и при масштабировании фронтальной камеры `2304×1728 → 4K`).
pub(crate) fn build_crop_rect_grid(
    grid: GridDimensions,
    valid_area: PixelRect,
    crop_rect: PixelRect,
    output_extent: PixelSize,
) -> WarpGrid {
    let cols = grid.cols.max(2);
    let rows = grid.rows.max(2);
    let va_w = f64::from(valid_area.size.width.max(1));
    let va_h = f64::from(valid_area.size.height.max(1));
    let va_left = f64::from(valid_area.left);
    let va_top = f64::from(valid_area.top);

    let out_aspect = f64::from(output_extent.width.max(2)) / f64::from(output_extent.height.max(2));
    let sensor_aspect = va_w / va_h;
    let inscribed_w = if sensor_aspect >= out_aspect {
        va_h * out_aspect
    } else {
        va_w
    };

    let cw = f64::from(crop_rect.size.width.max(1));
    let ch = f64::from(crop_rect.size.height.max(1));
    let crop_aspect = cw / ch;
    let (fit_w, fit_h) = if crop_aspect >= out_aspect {
        (ch * out_aspect, ch)
    } else {
        (cw, cw / out_aspect)
    };

    let cx_px = f64::from(crop_rect.left) + 0.5 * cw;
    let cy_px = f64::from(crop_rect.top) + 0.5 * ch;

    let u0 = ((cx_px - 0.5 * fit_w - va_left) / va_w).clamp(0.0, 1.0);
    let u1 = ((cx_px + 0.5 * fit_w - va_left) / va_w).clamp(0.0, 1.0);
    let v0 = ((cy_px - 0.5 * fit_h - va_top) / va_h).clamp(0.0, 1.0);
    let v1 = ((cy_px + 0.5 * fit_h - va_top) / va_h).clamp(0.0, 1.0);

    let mut sensor_uv = Vec::with_capacity(cols * rows);
    for iy in 0..rows {
        let v_out = (iy as f64) / ((rows - 1) as f64);
        let v = (v0 + (v1 - v0) * v_out).clamp(0.0, 1.0);
        for ix in 0..cols {
            let u_out = (ix as f64) / ((cols - 1) as f64);
            let u = (u0 + (u1 - u0) * u_out).clamp(0.0, 1.0);
            sensor_uv.push([u as f32, v as f32]);
        }
    }

    let effective_crop_scale = (inscribed_w / fit_w.max(1.0)).max(1.0) as f32;
    // Сетка кадрирования — аффинное окно `[u0..u1] × [v0..v1]`: сама себе «неподвижная камера».
    let still = StillReference::from_window([0.5 * (u0 + u1), 0.5 * (v0 + v1)], [u1 - u0, v1 - v0]);
    WarpGrid::from_raw_parts(
        cols,
        rows,
        sensor_uv,
        valid_area,
        output_extent,
        effective_crop_scale,
        still,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_2x_digital_zoom_with_shifted_optical_axis() {
        let valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        };
        let crop_2x = PixelRect {
            left: 992,
            top: 932,
            size: PixelSize::new(2048, 1152),
        };
        let out_4k = PixelSize::new(3840, 2160);
        let resolved = resolve_user_zoom(valid, Some(crop_2x), out_4k);
        assert!((resolved.scale - 2.0).abs() < 1e-4, "scale={}", resolved.scale);
        assert!((resolved.center_uv[0] - (992.0 + 1024.0) / 4096.0).abs() < 1e-4);
        assert!((resolved.center_uv[1] - (932.0 + 576.0) / 3072.0).abs() < 1e-4);
    }

    #[test]
    fn crop_rect_grid_handles_front_upscale_and_digital_zoom() {
        let front_valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(2304, 1728),
        };
        let out_4k = PixelSize::new(3840, 2160);
        let grid = build_crop_rect_grid(GridDimensions::default(), front_valid, front_valid, out_4k);
        assert!(grid.all_vertices_within_unit_bounds());
        let tl = grid.sample_sensor_uv(0.0, 0.0);
        let br = grid.sample_sensor_uv(1.0, 1.0);
        assert!(tl[0].abs() < 1e-5);
        assert!((br[0] - 1.0).abs() < 1e-5);
        assert!((tl[1] - 0.125).abs() < 1e-5);
        assert!((br[1] - 0.875).abs() < 1e-5);
    }
}
