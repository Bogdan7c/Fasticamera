//! «Неподвижная камера» для сводки варпа (flight-recorder, сессия 03): куда сетка выбирала бы кадр без поворотов и без
//! смещения ограничителя, но с тем же кропом и зумом, — и перевод этого отображения в координаты мозаики плоскости.
//!
//! Стабилизатор (`video_stabilization::WarpGrid::still_reference`) отдаёт осевое аффинное отображение выхода в `uv`
//! источника: `uv = out_uv · scale + offset`, доли настоящей полезной области сенсора. Шейдер сводки сравнивает с ним
//! позиции выборки, а они лежат в индексах пикселей мозаики (как узлы сетки), поэтому отображение надо перевести в
//! те же координаты ТЕМИ ЖЕ формулами, что и узлы ([`super::warp::plane_position_of_node`]).
//!
//! # Точность перевода
//! Отображение узла в мозаику — по каждой оси аффинное: `m = gain · uv + bias`, где у плоскости `1:1` `gain = W`,
//! `bias = −origin − ½`, а у уменьшенной `gain = W_сенсора / шаг`, `bias = −origin / шаг − ½`. Композиция двух
//! аффинных отображений аффинна, поэтому перевод ТОЧЕН и для `Native`, и для `Reduced` (без допущений о малости шага):
//! `m_still(out) = (gain · scale) · out + (gain · offset + bias)`. Считается в `f64`; в заголовок сводки уходят `f32`
//! (ошибка порядка 5·10⁻⁴ пикселя при позициях около 4000 — на три порядка меньше четверти пикселя, единицы поля).

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::shader_summary::SummaryStageWords;

use crate::plane_mapping::PlaneMapping;

/// «Неподвижная камера» в долях полезной области сенсора: `uv_источника = out_uv · scale + offset`
/// (то же, что `video_stabilization::StillReference`; isp-vulkan от стабилизатора не зависит).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WarpStillReference {
    /// Размер окна выхода в долях полезной области по `(u, v)`.
    pub scale: [f32; 2],
    /// `uv` источника, в который отображается левый верхний угол выхода `(0, 0)`.
    pub offset: [f32; 2],
}

/// То же отображение в координатах мозаики плоскости: `m = scale · out_uv + offset`, индексы пикселей мозаики.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StillInPlane {
    pub scale: [f64; 2],
    pub offset: [f64; 2],
}

/// Аффинное отображение `uv → индекс пикселя мозаики` одной оси: `(gain, bias)`.
fn axis_affine(
    plane: PlaneMapping,
    axis: Axis,
    valid_area_size: PixelSize,
    cell_origin_in_valid: vk::Offset2D,
) -> (f64, f64) {
    match plane {
        PlaneMapping::Native => {
            let (length, origin) = match axis {
                Axis::X => (valid_area_size.width, cell_origin_in_valid.x),
                Axis::Y => (valid_area_size.height, cell_origin_in_valid.y),
            };
            (f64::from(length), -f64::from(origin) - 0.5)
        }
        PlaneMapping::Reduced(reduced) => {
            let (length, origin, step) = match axis {
                Axis::X => (
                    reduced.sensor_valid_size.width,
                    reduced.origin_px.0,
                    reduced.sensor_px_per_plane_px.0,
                ),
                Axis::Y => (
                    reduced.sensor_valid_size.height,
                    reduced.origin_px.1,
                    reduced.sensor_px_per_plane_px.1,
                ),
            };
            (
                f64::from(length) / f64::from(step),
                -f64::from(origin) / f64::from(step) - 0.5,
            )
        }
    }
}

#[derive(Clone, Copy)]
enum Axis {
    X,
    Y,
}

/// Переводит «неподвижную камеру» в координаты мозаики плоскости (формулы — в шапке модуля).
pub(crate) fn still_in_plane_coordinates(
    still: WarpStillReference,
    plane: PlaneMapping,
    valid_area_size: PixelSize,
    cell_origin_in_valid: vk::Offset2D,
) -> StillInPlane {
    let per_axis = |axis: Axis, index: usize| {
        let (gain, bias) = axis_affine(plane, axis, valid_area_size, cell_origin_in_valid);
        (
            gain * f64::from(still.scale[index]),
            gain * f64::from(still.offset[index]) + bias,
        )
    };
    let (scale_x, offset_x) = per_axis(Axis::X, 0);
    let (scale_y, offset_y) = per_axis(Axis::Y, 1);
    StillInPlane {
        scale: [scale_x, scale_y],
        offset: [offset_x, offset_y],
    }
}

/// Слова стадии заголовка сводки для шейдера: `[scale.x, scale.y, offset.x, offset.y]` битами `f32` и признак «передано»
/// (`1`). Не конечные числа (порча входа) — слова «нет отображения» ([`SummaryStageWords::NONE`]): шейдер тогда не
/// считает сдвиг, а не считает его от мусора.
pub(crate) fn still_stage_words(still: StillInPlane) -> SummaryStageWords {
    let as_f32 = [still.scale[0], still.scale[1], still.offset[0], still.offset[1]].map(|value| value as f32);
    if !as_f32.iter().all(|value| value.is_finite()) {
        return SummaryStageWords::NONE;
    }
    let [scale_x, scale_y, offset_x, offset_y] = as_f32.map(f32::to_bits);
    SummaryStageWords::from_words(&[scale_x, scale_y, offset_x, offset_y, 1]).unwrap_or(SummaryStageWords::NONE)
}

#[cfg(test)]
#[path = "warp_still_tests.rs"]
mod tests;
