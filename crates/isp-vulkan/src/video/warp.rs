//! Буфер и дескриптор 2D-сетки стабилизации [`VideoWarpGrid`] для слитого видео-ISP `VideoFastIsp` (сессия `07`).
//!
//! Узлы приходят в нормированных координатах `valid_area` `[0..1]²` (как из `video_stabilization::WarpGrid`),
//! а перед загрузкой в GPU переводятся в непрерывные пиксели активной ячейковой мозаики `CleanedCellImage`.

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};

use crate::normalized_plane::CleanedCellImage;
use crate::plane_mapping::PlaneMapping;
use crate::quality::QualityError;
use crate::video::warp_still::WarpStillReference;

/// Верхний предел числа узлов сетки варпа по одной оси (совпадает с `video_stabilization::MAX_GRID_NODES`).
pub const MAX_WARP_GRID_NODES: u32 = 65;

const HEADER_BYTES: usize = 48; // uvec4 grid_info + vec4 origin_valid + vec4 phase_offsets
const MAX_NODE_COUNT: usize = (MAX_WARP_GRID_NODES as usize) * (MAX_WARP_GRID_NODES as usize);
const MAX_WARP_BUFFER_BYTES: u64 = (HEADER_BYTES + MAX_NODE_COUNT * 8) as u64;

/// Выбор режима геометрического варпа на входе [`super::VideoFastIsp`].
#[derive(Debug, Clone, Copy)]
pub enum VideoWarpInput<'a> {
    /// Без варпа: штатный быстрый проход `Hamilton–Adams 5×5` по целым ячейкам.
    None,
    /// Активная 2D-сетка стабилизации (`WarpGrid`): 4-фазный TMU-ресемпл внутри `VideoFastIsp`.
    Grid(&'a VideoWarpGrid),
}

/// Проверенная 2D-сетка варпа в нормированных координатах `[0..1]²` внутри `valid_area`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoWarpGrid {
    cols: u32,
    rows: u32,
    nodes_valid_uv: Vec<[f32; 2]>,
    /// «Неподвижная камера» кадра для сводки варпа (журнал, слой `stabilization`); `None` — не передана.
    /// Влияет ТОЛЬКО на сводку: картинку и узлы не меняет.
    still_reference: Option<WarpStillReference>,
}

impl VideoWarpGrid {
    /// Проверяет размеры (`2..=65`) и конечность координат узлов сетки.
    pub fn new(cols: u32, rows: u32, nodes_valid_uv: Vec<[f32; 2]>) -> Result<Self, QualityError> {
        if !(2..=MAX_WARP_GRID_NODES).contains(&cols) || !(2..=MAX_WARP_GRID_NODES).contains(&rows) {
            return Err(QualityError::InvalidInput {
                what: format!("video_warp_grid: размер сетки {cols}×{rows} вне диапазона 2..={MAX_WARP_GRID_NODES}"),
            });
        }
        let expected = (cols as usize) * (rows as usize);
        if nodes_valid_uv.len() != expected {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "video_warp_grid: ожидалось {expected} узлов для {cols}×{rows}, получено {}",
                    nodes_valid_uv.len()
                ),
            });
        }
        if !nodes_valid_uv
            .iter()
            .all(|&[u, v]| u.is_finite() && v.is_finite() && (-0.25..=1.25).contains(&u) && (-0.25..=1.25).contains(&v))
        {
            return Err(QualityError::InvalidInput {
                what: "video_warp_grid: неконечные или вырожденные координаты узлов".to_owned(),
            });
        }
        Ok(Self {
            cols,
            rows,
            nodes_valid_uv,
            still_reference: None,
        })
    }

    /// Прикладывает к сетке «неподвижную камеру» для сводки варпа: осевое отображение выхода в долях полезной области
    /// (`uv = out_uv · scale + offset`, см. [`WarpStillReference`]). Нужна ТОЛЬКО сводке (запись `video_warp` журнала);
    /// без неё сводка не считает сдвиг выборки, а сама картинка не меняется. Не конечное отображение отбрасывается.
    #[must_use]
    pub fn with_still_reference(mut self, still: WarpStillReference) -> Self {
        let finite = still.scale.iter().chain(&still.offset).all(|value| value.is_finite());
        self.still_reference = finite.then_some(still);
        self
    }

    /// «Неподвижная камера» кадра, если её приложили ([`Self::with_still_reference`]).
    pub const fn still_reference(&self) -> Option<WarpStillReference> {
        self.still_reference
    }

    /// Число узлов сетки по горизонтали.
    pub const fn cols(&self) -> u32 {
        self.cols
    }

    /// Число узлов сетки по вертикали.
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// Узлы сетки в нормированных координатах `valid_area` `[0..1]²`.
    pub fn nodes_valid_uv(&self) -> &[[f32; 2]] {
        &self.nodes_valid_uv
    }
}

/// GPU-буфер сетки варпа для одного слота кадра (`ReadOnlyStorageBuffer`).
pub(crate) struct WarpGridBuffer {
    buffer: HostBuffer,
}

impl WarpGridBuffer {
    pub(crate) fn new(context: &GpuContext) -> Result<Self, QualityError> {
        let buffer = HostBuffer::new(context, MAX_WARP_BUFFER_BYTES, HostBufferUsage::ReadOnlyStorage)?;
        Ok(Self { buffer })
    }

    pub(crate) fn binding(&self) -> DescriptorResource {
        self.buffer.binding()
    }

    /// Переводит узлы сетки в координаты мозаики `CleanedCellImage` и записывает в GPU-буфер.
    ///
    /// Узлы приходят в долях настоящей полезной области сенсора. Положение пикселя плоскости на сенсоре задаёт `plane`
    /// (см. [`crate::plane_mapping`]): у плоскости `1:1` — смещение `cell_origin_in_valid`, у уменьшенной — точные
    /// начало и шаг, по которым её читал передний проход. `valid_area_size` и `cell_origin_in_valid` («виртуальные» у
    /// уменьшенной плоскости) идут в заголовок только для карты виньетирования и точки опоры.
    pub(crate) fn prepare(
        &mut self,
        grid: &VideoWarpGrid,
        valid_area_size: PixelSize,
        cell_origin_in_valid: vk::Offset2D,
        active_cells: vk::Extent2D,
        plane: PlaneMapping,
    ) -> Result<(), QualityError> {
        if active_cells.width == 0 || active_cells.height == 0 {
            return Err(QualityError::InvalidInput {
                what: "video_warp_grid: пустая активная CleanedCellImage".to_owned(),
            });
        }
        let valid_w = valid_area_size.width as f32;
        let valid_h = valid_area_size.height as f32;
        let orig_x = cell_origin_in_valid.x as f32;
        let orig_y = cell_origin_in_valid.y as f32;
        let ((phase_x0, phase_x1), (phase_y0, phase_y1)) = plane.phase_offsets();

        let mut bytes = Vec::with_capacity(HEADER_BYTES + grid.nodes_valid_uv.len() * 8);
        for word in [grid.cols, grid.rows, active_cells.width, active_cells.height] {
            bytes.extend_from_slice(&word.to_ne_bytes());
        }
        for val in [orig_x, orig_y, valid_w, valid_h] {
            bytes.extend_from_slice(&val.to_ne_bytes());
        }
        for val in [phase_x0, phase_x1, phase_y0, phase_y1] {
            bytes.extend_from_slice(&val.to_ne_bytes());
        }
        for &[u_valid, v_valid] in &grid.nodes_valid_uv {
            let (mx, my) = plane_position_of_node(plane, (u_valid, v_valid), valid_area_size, cell_origin_in_valid);
            bytes.extend_from_slice(&mx.to_ne_bytes());
            bytes.extend_from_slice(&my.to_ne_bytes());
        }
        self.buffer.write_bytes(0, &bytes)?;
        Ok(())
    }

    /// Проверяет достаточность размера `CleanedCellImage` для варп-выборки (минимум 1 ячейка 2×2).
    pub(crate) fn check_cell_image(cell_img: CleanedCellImage<'_>) -> Result<vk::Extent2D, QualityError> {
        let cells = CleanedCellImage::cell_extent(cell_img.mosaic_extent());
        if cells.width == 0 || cells.height == 0 {
            return Err(QualityError::InvalidInput {
                what: "video_warp_grid: пустая мозаика CleanedCellImage".to_owned(),
            });
        }
        Ok(cells)
    }
}

/// Положение узла сетки `(u, v)` (доли настоящей полезной области) в индексах пикселей мозаики плоскости.
///
/// Сдвиг `-0.5` переводит границу пикселя (`[0..W]`) в индекс центра отсчёта (`[0..W-1]`).
/// * `Native`: плоскость `1:1`, начало — смещение изображения в области.
/// * `Reduced`: `(u · W_сенсора − начало) / шаг − ½`, где начало и шаг — те, с которыми плоскость прочитана с сенсора.
pub(crate) fn plane_position_of_node(
    plane: PlaneMapping,
    node: (f32, f32),
    valid_area_size: PixelSize,
    cell_origin_in_valid: vk::Offset2D,
) -> (f32, f32) {
    match plane {
        PlaneMapping::Native => (
            node.0 * valid_area_size.width as f32 - cell_origin_in_valid.x as f32 - 0.5,
            node.1 * valid_area_size.height as f32 - cell_origin_in_valid.y as f32 - 0.5,
        ),
        PlaneMapping::Reduced(reduced) => {
            // В `f64`: `u · W` и вычитание начала — доли пикселя на тысячах пикселей, `f32` их бы потерял.
            let along = |unit: f32, sensor_len: u32, origin: f32, step: f32| -> f32 {
                ((f64::from(unit) * f64::from(sensor_len) - f64::from(origin)) / f64::from(step) - 0.5) as f32
            };
            (
                along(
                    node.0,
                    reduced.sensor_valid_size.width,
                    reduced.origin_px.0,
                    reduced.sensor_px_per_plane_px.0,
                ),
                along(
                    node.1,
                    reduced.sensor_valid_size.height,
                    reduced.origin_px.1,
                    reduced.sensor_px_per_plane_px.1,
                ),
            )
        }
    }
}

#[cfg(test)]
#[path = "warp_tests.rs"]
mod tests;
