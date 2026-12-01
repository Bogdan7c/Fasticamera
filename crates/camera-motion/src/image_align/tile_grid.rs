//! Сетка плиток на кадре-цели.
//!
//! Плитка — прямоугольник пикселей уровня пирамиды. На каждом уровне границы считаются целочисленным
//! делением размера уровня на размер сетки, поэтому плитки покрывают кадр без дыр и перекрытий, а
//! соседние уровни дают почти одну и ту же область буфера (расхождение — доли пикселя грубого уровня).

use crate::units::BufferPoint;

use super::{LumaLevel, MosaicOrigin};

/// Сетка `columns × rows` плиток.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileGrid {
    pub columns: u32,
    pub rows: u32,
}

impl TileGrid {
    /// Сколько плиток всего.
    pub fn tile_count(self) -> usize {
        self.columns as usize * self.rows as usize
    }

    /// Плитки в порядке «по строкам»: сначала весь верхний ряд, и так далее.
    pub fn cells(self) -> impl Iterator<Item = TileCell> {
        let columns = self.columns;
        (0..self.rows).flat_map(move |row| (0..columns).map(move |column| TileCell { column, row }))
    }
}

/// Позиция плитки в сетке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileCell {
    pub column: u32,
    pub row: u32,
}

/// Прямоугольник плитки в пикселях уровня: `[x_start, x_end) × [y_start, y_end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileBounds {
    pub x_start: usize,
    pub x_end: usize,
    pub y_start: usize,
    pub y_end: usize,
}

impl TileBounds {
    /// Границы плитки `cell` на уровне размера `width × height`.
    pub fn of_extent_cell(width: u32, height: u32, grid: TileGrid, cell: TileCell) -> Self {
        let width = width as usize;
        let height = height as usize;
        let (columns, rows) = (grid.columns as usize, grid.rows as usize);
        Self {
            x_start: cell.column as usize * width / columns,
            x_end: (cell.column as usize + 1) * width / columns,
            y_start: cell.row as usize * height / rows,
            y_end: (cell.row as usize + 1) * height / rows,
        }
    }

    /// Границы плитки `cell` на уровне `level`.
    pub fn of_cell(level: &LumaLevel, grid: TileGrid, cell: TileCell) -> Self {
        Self::of_extent_cell(level.width, level.height, grid, cell)
    }

    /// Та же плитка, сдвинутая на целое число пикселей уровня и обрезанная по уровню (может стать
    /// пустой). Нужна, чтобы посмотреть на опорный кадр там, куда плитку кладёт подсказка.
    pub fn shifted_within(&self, level: &LumaLevel, shift_x: isize, shift_y: isize) -> Self {
        let clip = |start: usize, end: usize, shift: isize, limit: usize| {
            let moved_start = (start as isize + shift).clamp(0, limit as isize) as usize;
            let moved_end = (end as isize + shift).clamp(0, limit as isize) as usize;
            (moved_start, moved_end.max(moved_start))
        };
        let (x_start, x_end) = clip(self.x_start, self.x_end, shift_x, level.width as usize);
        let (y_start, y_end) = clip(self.y_start, self.y_end, shift_y, level.height as usize);
        Self {
            x_start,
            x_end,
            y_start,
            y_end,
        }
    }

    /// Пикселей в плитке.
    pub fn area(&self) -> usize {
        self.width() * self.height()
    }

    pub fn width(&self) -> usize {
        self.x_end - self.x_start
    }

    pub fn height(&self) -> usize {
        self.y_end - self.y_start
    }

    /// Середина плитки в пикселях буфера по началу мозаики `origin` и масштабу уровня.
    pub fn center_in_buffer_for(&self, origin: MosaicOrigin, buffer_px_per_pixel: f64) -> BufferPoint {
        let middle_x = (self.x_start + self.x_end) as f64 * 0.5 - 0.5;
        let middle_y = (self.y_start + self.y_end) as f64 * 0.5 - 0.5;
        let corner_x = f64::from(origin.left) + 0.5 * buffer_px_per_pixel;
        let corner_y = f64::from(origin.top) + 0.5 * buffer_px_per_pixel;
        BufferPoint::new(
            corner_x + middle_x * buffer_px_per_pixel,
            corner_y + middle_y * buffer_px_per_pixel,
        )
    }

    /// Середина плитки в пикселях буфера. Пиксель `i` уровня занимает `[i, i+1)` в координатах
    /// уровня, поэтому середина — полусумма границ (без «+0,5»).
    pub fn center_in_buffer(&self, level: &LumaLevel) -> BufferPoint {
        // Полусумма границ в индексных координатах — это (x_start + x_end)/2 − 0,5 от центра пикселя.
        let middle_x = (self.x_start + self.x_end) as f64 * 0.5 - 0.5;
        let middle_y = (self.y_start + self.y_end) as f64 * 0.5 - 0.5;
        let corner = level.pixel_center_in_buffer(0, 0);
        let scale = level.buffer_px_per_pixel;
        BufferPoint::new(corner.x + middle_x * scale, corner.y + middle_y * scale)
    }
}
