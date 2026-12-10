//! Видео-кадрирование [`PreviewResolutionPolicy::VideoField`] (сессия `11a`, пакет `P1`): обрабатывается ровно то
//! поле сенсора, которое нужно режиму, а не весь сенсор с запасом «на всякий случай».
//!
//! Размер поля и ширину окна файла считает владелец стабилизации (`video-stabilization::processing_field`);
//! этот модуль — чистая арифметика сетки ячеек `2×2`, он про стабилизацию ничего не знает:
//! * окно файла почти 1:1 к файлу (`≤ 1.25` пикселя сенсора на пиксель файла, `4K`) — `Native1x1` с полем как есть;
//! * окно заметно крупнее файла (`1080p`/`720p`) — изотропный `AreaBox`: поле уменьшается ДО шумодава в столько
//!   раз, сколько нужно, чтобы окно легло на файл 1:1 (апскейла там, где его не было, не появляется).
//!
//! Поле центрировано в полезной области и не зависит от цифрового зума: зум — это окно внутри поля (варп), поэтому
//! шаги зума не меняют план и не пересоздают шумодав.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};

use super::super::error::ViewfinderError;
use super::super::geometry::{OutputAllocation, ViewfinderGeometry};
use super::{PreviewGridPlan, PreviewSamplingMode, effective_averaging_factor_1d, round_down_even};

/// Окно файла, не крупнее файла больше чем в столько раз, читается 1:1 (`Native1x1`): уменьшать при таком
/// отношении не стоит — потеряется резкость без выигрыша в стоимости (как порог `4K` в `resolve_video_warp`).
const NATIVE_MAX_SENSOR_PX_PER_FILE_PX: f64 = 1.25;

/// Шаг чтения плана: сколько пикселей сенсора приходится на один пиксель файла (`>= 1.0`), в тысячных долях, чтобы
/// политика сетки оставалась сравнимой и хешируемой (`Eq`). `ONE` — чтение 1:1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReadStep(u32);

impl ReadStep {
    /// Чтение 1:1 без уменьшения.
    pub const ONE: Self = Self(1000);

    /// Шаг из числа пикселей сенсора на пиксель файла: не меньше `1.0`, округление до тысячных. `None` для не-числа.
    #[must_use]
    pub fn from_sensor_px_per_file_px(value: f64) -> Option<Self> {
        value
            .is_finite()
            .then(|| Self((value.max(1.0) * 1000.0).round().min(f64::from(u32::MAX)) as u32))
    }

    /// Пикселей сенсора на пиксель файла.
    #[must_use]
    pub fn sensor_px_per_file_px(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

/// План сетки ячеек `2×2` для поля обработки `field_size` (центр — центр `valid_area`), если окно файла имеет
/// ширину `window_width_px` пикселей сенсора, а кадр цепочки — `target_extent`.
pub(super) fn resolve_video_field(
    valid_area: PixelRect,
    sensor_orientation: SensorOrientation,
    target_extent: vk::Extent2D,
    field_size: PixelSize,
    window_width_px: u32,
) -> Result<PreviewGridPlan, ViewfinderError> {
    validate_inputs(valid_area, target_extent, field_size, window_width_px)?;

    // Поле в ячейках и его прямоугольник в буфере: по центру, края по ячейке `2×2`.
    let valid_cells = (valid_area.size.width / 2, valid_area.size.height / 2);
    let field_cells = (field_size.width / 2, field_size.height / 2);
    let offset_cells = ((valid_cells.0 - field_cells.0) / 2, (valid_cells.1 - field_cells.1) / 2);
    let field_rect = PixelRect {
        left: valid_area.left + offset_cells.0 * 2,
        top: valid_area.top + offset_cells.1 * 2,
        size: PixelSize::new(field_cells.0 * 2, field_cells.1 * 2),
    };

    let sensor_px_per_file_px = f64::from(window_width_px) / f64::from(target_extent.width);
    if sensor_px_per_file_px <= NATIVE_MAX_SENSOR_PX_PER_FILE_PX {
        return Ok(native_plan(
            valid_area,
            sensor_orientation,
            field_rect,
            field_cells,
            None,
        ));
    }
    Ok(area_box_plan(
        valid_area,
        sensor_orientation,
        field_rect,
        field_cells,
        sensor_px_per_file_px,
        None,
    ))
}

/// План «чёткого» зума: поле `field_rect` (прямоугольник буфера в полезной области, НЕ обязательно по центру) читается
/// с явным шагом `sensor_px_per_file_px` (`1.0` — `Native1x1`; больше — `AreaBox` ровно с этим шагом, без порога
/// «почти 1:1»), а ёмкость картинок — `capacity_cells` (ёмкость широкого плана): размеры картинок шумодава и
/// переднего прохода при смене плана не меняются, пересоздания буферов нет (как у `ScreenSize` при зуме).
pub(super) fn resolve_video_field_zoomed(
    valid_area: PixelRect,
    sensor_orientation: SensorOrientation,
    target_extent: vk::Extent2D,
    field_rect: PixelRect,
    step: ReadStep,
    capacity_cells: vk::Extent2D,
) -> Result<PreviewGridPlan, ViewfinderError> {
    validate_inputs(valid_area, target_extent, field_rect.size, 1)?;
    let sensor_px_per_file_px = step.sensor_px_per_file_px();
    let inside = field_rect.left >= valid_area.left
        && field_rect.top >= valid_area.top
        && field_rect.left + field_rect.size.width <= valid_area.left + valid_area.size.width
        && field_rect.top + field_rect.size.height <= valid_area.top + valid_area.size.height
        && (field_rect.left - valid_area.left).is_multiple_of(2)
        && (field_rect.top - valid_area.top).is_multiple_of(2);
    if !inside {
        return Err(ViewfinderError::InvalidGeometry {
            what: format!("поле чёткого зума {field_rect:?} не лежит в полезной области {valid_area:?} по ячейкам 2×2"),
        });
    }
    let field_cells = (field_rect.size.width / 2, field_rect.size.height / 2);
    if sensor_px_per_file_px <= 1.0 + 1e-9 {
        if field_cells.0 > capacity_cells.width || field_cells.1 > capacity_cells.height {
            return Err(ViewfinderError::InvalidGeometry {
                what: format!("поле {field_cells:?} ячеек 1:1 не помещается в ёмкость {capacity_cells:?}"),
            });
        }
        return Ok(native_plan(
            valid_area,
            sensor_orientation,
            field_rect,
            field_cells,
            Some(capacity_cells),
        ));
    }
    Ok(area_box_plan(
        valid_area,
        sensor_orientation,
        field_rect,
        field_cells,
        sensor_px_per_file_px,
        Some(capacity_cells),
    ))
}

/// Поле 1:1: ячейки поля читаются как есть.
fn native_plan(
    valid_area: PixelRect,
    sensor_orientation: SensorOrientation,
    field_rect: PixelRect,
    field_cells: (u32, u32),
    capacity: Option<vk::Extent2D>,
) -> PreviewGridPlan {
    let output_cells = vk::Extent2D {
        width: field_cells.0,
        height: field_cells.1,
    };
    let capacity_cells = capacity.unwrap_or(output_cells);
    PreviewGridPlan {
        sampling: PreviewSamplingMode::Native1x1,
        output_cells,
        capacity_cells,
        source_crop: field_rect,
        isp_geometry: ViewfinderGeometry {
            valid_area,
            crop: field_rect,
            sensor_orientation,
            allocation: OutputAllocation::ReserveForCrop(PixelSize::new(
                capacity_cells.width * 2,
                capacity_cells.height * 2,
            )),
        },
        cell_image_origin_in_valid: vk::Offset2D {
            x: (field_rect.left - valid_area.left) as i32,
            y: (field_rect.top - valid_area.top) as i32,
        },
        noise_averaging_factor: 1.0,
        sensor_px_per_preview_cell: (2.0, 2.0),
    }
}

/// Поле, уменьшенное до шумодава в `sensor_px_per_file_px` раз по обеим осям (изотропно: одинаковый шаг по X и Y,
/// чтобы поворот окна не искажал пропорции).
fn area_box_plan(
    valid_area: PixelRect,
    sensor_orientation: SensorOrientation,
    field_rect: PixelRect,
    field_cells: (u32, u32),
    sensor_px_per_file_px: f64,
    capacity: Option<vk::Extent2D>,
) -> PreviewGridPlan {
    let output_cells = vk::Extent2D {
        width: ((f64::from(field_cells.0) / sensor_px_per_file_px).round() as u32).clamp(1, field_cells.0),
        height: ((f64::from(field_cells.1) / sensor_px_per_file_px).round() as u32).clamp(1, field_cells.1),
    };
    // Ёмкость не меньше выхода (если запрошенная меньше — растёт до выхода, пересоздание буферов честное).
    let capacity_cells = capacity.map_or(output_cells, |capacity| vk::Extent2D {
        width: capacity.width.max(output_cells.width),
        height: capacity.height.max(output_cells.height),
    });
    let scale_x = f64::from(field_cells.0) / f64::from(output_cells.width);
    let scale_y = f64::from(field_cells.1) / f64::from(output_cells.height);

    // Виртуальная полезная область и виртуальное кадрирование: те же доли `0..1` на картах виньетирования
    // и калибровки, что у настоящей области (тот же приём, что в `resolve_video_warp` и `resolve_screen_size`).
    let virt_crop_width = output_cells.width * 2;
    let virt_crop_height = output_cells.height * 2;
    let virt_crop_left = round_down_even((f64::from(field_rect.left - valid_area.left) / scale_x).round() as u32);
    let virt_crop_top = round_down_even((f64::from(field_rect.top - valid_area.top) / scale_y).round() as u32);
    let virt_valid_width = round_down_even((f64::from(valid_area.size.width) / scale_x).round() as u32)
        .max(virt_crop_left + virt_crop_width)
        .max(2);
    let virt_valid_height = round_down_even((f64::from(valid_area.size.height) / scale_y).round() as u32)
        .max(virt_crop_top + virt_crop_height)
        .max(2);
    let virt_crop = PixelRect {
        left: virt_crop_left,
        top: virt_crop_top,
        size: PixelSize::new(virt_crop_width, virt_crop_height),
    };

    // Передний проход читает исходник с виртуального смещения `virt_crop_left × scale_x`, а не с `field_rect.left`:
    // виртуальное смещение целое (чётное). Настоящее покрытие плана — именно прочитанная область; её же получает
    // стабилизатор как границу окна, поэтому окно не выйдет за данные, которые шумодав на самом деле обработал.
    let covered_left = (f64::from(virt_crop_left) * scale_x).round() as u32;
    let covered_top = (f64::from(virt_crop_top) * scale_y).round() as u32;
    let covered_rect = PixelRect {
        left: valid_area.left + round_down_even(covered_left),
        top: valid_area.top + round_down_even(covered_top),
        size: field_rect.size,
    };
    PreviewGridPlan {
        sampling: PreviewSamplingMode::AreaBox {
            scale_x: scale_x as f32,
            scale_y: scale_y as f32,
        },
        output_cells,
        capacity_cells,
        source_crop: covered_rect,
        isp_geometry: ViewfinderGeometry {
            valid_area: PixelRect {
                left: 0,
                top: 0,
                size: PixelSize::new(virt_valid_width, virt_valid_height),
            },
            crop: virt_crop,
            sensor_orientation,
            allocation: OutputAllocation::ReserveForCrop(PixelSize::new(
                capacity_cells.width * 2,
                capacity_cells.height * 2,
            )),
        },
        cell_image_origin_in_valid: vk::Offset2D {
            x: virt_crop_left as i32,
            y: virt_crop_top as i32,
        },
        noise_averaging_factor: effective_averaging_factor_1d(field_cells.0, output_cells.width)
            * effective_averaging_factor_1d(field_cells.1, output_cells.height),
        sensor_px_per_preview_cell: (2.0 * scale_x, 2.0 * scale_y),
    }
}

/// Входы должны описывать реальное поле: чётные размеры, поле внутри области, окно не нулевое.
fn validate_inputs(
    valid_area: PixelRect,
    target_extent: vk::Extent2D,
    field_size: PixelSize,
    window_width_px: u32,
) -> Result<(), ViewfinderError> {
    let target_ok = target_extent.width >= 4
        && target_extent.height >= 4
        && target_extent.width.is_multiple_of(2)
        && target_extent.height.is_multiple_of(2);
    if !target_ok {
        return Err(ViewfinderError::InvalidGeometry {
            what: format!(
                "целевой размер видео должен быть чётным и не меньше 4×4, получено {}×{}",
                target_extent.width, target_extent.height
            ),
        });
    }
    let field_ok = field_size.width >= 2
        && field_size.height >= 2
        && field_size.width.is_multiple_of(2)
        && field_size.height.is_multiple_of(2)
        && field_size.width <= valid_area.size.width
        && field_size.height <= valid_area.size.height;
    if !field_ok || window_width_px == 0 {
        return Err(ViewfinderError::InvalidGeometry {
            what: format!(
                "поле обработки видео {}×{} (окно {window_width_px} px) не лежит в полезной области {}×{}",
                field_size.width, field_size.height, valid_area.size.width, valid_area.size.height
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "preview_grid_field_tests.rs"]
mod tests;
