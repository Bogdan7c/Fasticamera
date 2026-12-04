//! Разметка уровней пирамиды яркости в буфере GPU и расписание ступеней совмещения.

use camera_contract::geometry::PixelSize;
use camera_motion::image_align::MosaicOrigin;
use camera_motion::image_align::tile_fit::{FrameBounds, MIN_TILE_SIDE_LEVEL_PX, TileBounds, TileGrid};
use camera_motion::{ImageAlignConfig, ImageFailure, MotionConfig};

/// Наибольшее число уровней пирамиды, которое помещается в uniform `level_dims[8]`.
pub const MAX_PYRAMID_LEVELS: usize = 8;

/// Расписание проходов Лукаса–Канаде по уровням пирамиды.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignmentSchedule {
    /// Двухфазный проход под GPU: 1-я ступень доходит до `min(finest + 1, coarsest)`, строит общую
    /// поправку и отсекает выбросы; 2-я ступень уточняет только `finest_level` от уточнённой
    /// подсказки (резко сокращает объём вычислений на тонком уровне, на уровне 1 — в 4× меньше).
    #[default]
    CoarseThenFine,
    /// Полное повторение расписания эталона CPU: обе ступени идут до `finest_level`.
    FullTwoStage,
    /// Один спуск `coarsest -> finest` от гироподсказки (вторая ступень запускается только при нехватке точности
    /// или необходимости уточнить шумовой порог по невязкам).
    SingleStageFromSeed,
}

/// Быстрый профиль выравнивания для экранного превью видоискателя (`ScreenSize`):
/// стартует со 2-го уровня (шаг 8 отсчётов сенсора, 2 МБ пирамид вместо 8 МБ на 12 Мп).
pub fn screen_preview_align_config(frame_size: PixelSize) -> ImageAlignConfig {
    let min_side = frame_size.width.min(frame_size.height);
    let levels = if min_side >= 1024 { 6 } else { 4 };
    ImageAlignConfig {
        levels,
        finest_level: 2.min(levels.saturating_sub(1)),
        ..MotionConfig::default().image
    }
}

/// Геометрия одного уровня пирамиды в общем `DeviceBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelLayout {
    pub level_index: u32,
    pub width: u32,
    pub height: u32,
    /// Смещение от начала буфера в элементах `f32` (0 для отсутствующего уровня 0).
    pub offset_pixels: u32,
    /// Сколько пикселей RAW-буфера в одном пикселе этого уровня (`2^(level + 1)`).
    pub buffer_px_per_pixel: u32,
    /// Присутствует ли уровень в памяти GPU (уровень 0 пишется только если `finest_level == 0`).
    pub stored_in_buffer: bool,
}

/// Разметка всей пирамиды яркости в буфере GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyramidLayout {
    pub mosaic_width: u32,
    pub mosaic_height: u32,
    pub origin: MosaicOrigin,
    pub grid: TileGrid,
    pub levels: Vec<LevelLayout>,
    pub total_pixels: u32,
}

impl PyramidLayout {
    /// Строит и проверяет разметку пирамиды для мозаики `mosaic_width × mosaic_height` и `config`.
    pub fn new(
        mosaic_width: u32,
        mosaic_height: u32,
        origin: MosaicOrigin,
        config: &ImageAlignConfig,
    ) -> Result<Self, ImageFailure> {
        config.validate().map_err(ImageFailure::InvalidSettings)?;
        if mosaic_width == 0
            || mosaic_height == 0
            || !mosaic_width.is_multiple_of(2)
            || !mosaic_height.is_multiple_of(2)
        {
            return Err(ImageFailure::FrameTooSmall);
        }
        let level_count = config.levels as usize;
        if level_count == 0 || level_count > MAX_PYRAMID_LEVELS {
            return Err(ImageFailure::FrameTooSmall);
        }
        let base_width = mosaic_width / 2;
        let base_height = mosaic_height / 2;
        let coarsest_shift = config.levels - 1;
        if (base_width >> coarsest_shift) == 0 || (base_height >> coarsest_shift) == 0 {
            return Err(ImageFailure::FrameTooSmall);
        }

        let grid = TileGrid {
            columns: config.tile_columns,
            rows: config.tile_rows,
        };
        let first_stored = (config.finest_level as usize).min(2);
        let mut levels = Vec::with_capacity(level_count);
        let mut offset = 0_u32;
        for index in 0..level_count {
            let width = base_width >> index;
            let height = base_height >> index;
            let stored = index >= first_stored;
            let level_offset = if stored {
                let current = offset;
                let count = width.checked_mul(height).ok_or(ImageFailure::FrameTooSmall)?;
                offset = offset.checked_add(count).ok_or(ImageFailure::FrameTooSmall)?;
                current
            } else {
                0
            };
            levels.push(LevelLayout {
                level_index: index as u32,
                width,
                height,
                offset_pixels: level_offset,
                buffer_px_per_pixel: 2_u32 << index,
                stored_in_buffer: stored,
            });
        }

        let coarsest = levels.last().ok_or(ImageFailure::FrameTooSmall)?;
        let tiles_fit = grid.cells().all(|cell| {
            let bounds = TileBounds::of_extent_cell(coarsest.width, coarsest.height, grid, cell);
            bounds.width().min(bounds.height()) >= MIN_TILE_SIDE_LEVEL_PX
        });
        if !tiles_fit {
            return Err(ImageFailure::FrameTooSmall);
        }

        Ok(Self {
            mosaic_width,
            mosaic_height,
            origin,
            grid,
            levels,
            total_pixels: offset.max(1),
        })
    }

    /// Размер буфера пирамиды в байтах (кратен 4).
    pub fn buffer_bytes(&self) -> u64 {
        u64::from(self.total_pixels) * 4
    }

    /// Границы уровня 0 для нормировки координат общей подгонки `camera-motion`.
    pub fn frame_bounds(&self) -> FrameBounds {
        let l0 = &self.levels[0];
        FrameBounds {
            width: l0.width,
            height: l0.height,
            buffer_px_per_pixel: f64::from(l0.buffer_px_per_pixel),
            origin: self.origin,
        }
    }

    /// Индекс первого уровня, реально сохранённого в `DeviceBuffer` (0, 1 или 2).
    pub fn first_stored_level(&self) -> usize {
        self.levels.iter().position(|lvl| lvl.stored_in_buffer).unwrap_or(0)
    }

    /// Совпадают ли размеры мозаики и разметка сетки/уровней под `config`.
    pub fn matches(&self, other: &Self, config: &ImageAlignConfig) -> bool {
        self.mosaic_width == other.mosaic_width
            && self.mosaic_height == other.mosaic_height
            && self.levels.len() == config.levels as usize
            && self.grid.columns == config.tile_columns
            && self.grid.rows == config.tile_rows
            && self.first_stored_level() == (config.finest_level as usize).min(2)
    }

    /// Совпадает ли пирамида с настройками `config`.
    pub fn is_built_for(&self, config: &ImageAlignConfig) -> bool {
        self.levels.len() == config.levels as usize
            && self.grid.columns == config.tile_columns
            && self.grid.rows == config.tile_rows
            && self.first_stored_level() == (config.finest_level as usize).min(2)
    }
}
