//! Раскладка рабочих групп продуктового переднего прохода по плиткам статистики AWB.
//!
//! В отличие от слитого видоискателя (где одна нить = один повёрнутый пиксель кадрирования),
//! передний проход работает в координатах СЕНСОРА без поворота: каждая нить обрабатывает одну
//! ячейку 2×2 полезной области. Статистика AWB считается только по ячейкам, попавшим в кадрирование.
//!
//! Если для КАЖДОЙ рабочей группы, задевающей кадрирование, её пересечение с кадрированием лежит
//! целиком в одной плитке AWB ([`AwbGroupLayout::SingleTilePerGroup`]), шейдер складывает вклады
//! в 5 слов shared-памяти и делает по одному `atomicAdd` на поле. Иначе — общий путь с окном
//! плиток 4×4 в shared-памяти ([`AwbGroupLayout::General`]).

use isp_model::statistics::TileGrid;

use super::super::awb_group_layout::AwbGroupLayout;

/// Геометрия dispatch переднего прохода относительно кадрирования и сетки AWB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontPassAwbShape {
    /// Размер полезной области в ячейках 2×2.
    pub valid_cells: (u32, u32),
    /// Смещение кадрирования от левого верхнего угла полезной области, в ячейках 2×2.
    pub crop_offset_cells: (u32, u32),
    /// Размер кадрирования в ячейках 2×2.
    pub crop_cells: (u32, u32),
    /// Размер рабочей группы (ячеек по X и Y).
    pub group: (u32, u32),
    /// Сетка плиток статистики AWB.
    pub grid: TileGrid,
}

impl FrontPassAwbShape {
    /// Определяет, укладываются ли все пересекающие кадрирование группы в одну плитку каждая.
    pub fn group_layout(&self) -> AwbGroupLayout {
        if self.crop_cells.0 == 0
            || self.crop_cells.1 == 0
            || self.group.0 == 0
            || self.group.1 == 0
            || self.grid.columns == 0
            || self.grid.rows == 0
        {
            return AwbGroupLayout::General;
        }
        let x_ok = axis_overlapping_groups_stay_in_one_tile(
            self.valid_cells.0,
            self.crop_offset_cells.0,
            self.crop_cells.0,
            self.group.0,
            self.grid.columns,
        );
        let y_ok = axis_overlapping_groups_stay_in_one_tile(
            self.valid_cells.1,
            self.crop_offset_cells.1,
            self.crop_cells.1,
            self.group.1,
            self.grid.rows,
        );
        if x_ok && y_ok {
            AwbGroupLayout::SingleTilePerGroup
        } else {
            AwbGroupLayout::General
        }
    }
}

/// Проверяет вдоль одной оси ячеек, что каждая рабочая группа, пересекающая кадрирование,
/// касается ровно одной полосы плиток (формула `floor(crop_cell * tiles / crop_cells)`).
fn axis_overlapping_groups_stay_in_one_tile(
    valid_cells: u32,
    crop_offset: u32,
    crop_cells: u32,
    group_size: u32,
    tiles: u32,
) -> bool {
    if valid_cells == 0 || crop_cells == 0 || group_size == 0 || tiles == 0 {
        return false;
    }
    let crop_end = crop_offset.saturating_add(crop_cells).min(valid_cells);
    if crop_offset >= crop_end {
        return false;
    }
    let tile_of = |crop_cell: u32| u64::from(crop_cell) * u64::from(tiles) / u64::from(crop_cells);
    (0..valid_cells.div_ceil(group_size)).all(|group| {
        let start = group * group_size;
        let end = start.saturating_add(group_size).min(valid_cells);
        let inter_start = start.max(crop_offset);
        let inter_end = end.min(crop_end);
        if inter_start >= inter_end {
            // Группа не пересекает кадрирование — статистику она пропускает целиком.
            return true;
        }
        let first_crop = inter_start - crop_offset;
        let last_crop = inter_end - 1 - crop_offset;
        tile_of(first_crop) == tile_of(last_crop)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: TileGrid = TileGrid { columns: 32, rows: 24 };

    fn brute_force(shape: &FrontPassAwbShape) -> AwbGroupLayout {
        let groups_x = shape.valid_cells.0.div_ceil(shape.group.0);
        let groups_y = shape.valid_cells.1.div_ceil(shape.group.1);
        for gy in 0..groups_y {
            for gx in 0..groups_x {
                let mut tiles = std::collections::HashSet::new();
                for dy in 0..shape.group.1 {
                    for dx in 0..shape.group.0 {
                        let cx = gx * shape.group.0 + dx;
                        let cy = gy * shape.group.1 + dy;
                        if cx < shape.valid_cells.0
                            && cy < shape.valid_cells.1
                            && cx >= shape.crop_offset_cells.0
                            && cx < shape.crop_offset_cells.0 + shape.crop_cells.0
                            && cy >= shape.crop_offset_cells.1
                            && cy < shape.crop_offset_cells.1 + shape.crop_cells.1
                        {
                            let lx = cx - shape.crop_offset_cells.0;
                            let ly = cy - shape.crop_offset_cells.1;
                            tiles.insert((
                                u64::from(lx) * u64::from(shape.grid.columns) / u64::from(shape.crop_cells.0),
                                u64::from(ly) * u64::from(shape.grid.rows) / u64::from(shape.crop_cells.1),
                            ));
                        }
                    }
                }
                if tiles.len() > 1 {
                    return AwbGroupLayout::General;
                }
            }
        }
        AwbGroupLayout::SingleTilePerGroup
    }

    #[test]
    fn full_frame_and_2x_zoom_fit_one_tile_per_group_and_match_brute_force() {
        let full = FrontPassAwbShape {
            valid_cells: (2048, 1536),
            crop_offset_cells: (0, 0),
            crop_cells: (2048, 1536),
            group: (32, 4),
            grid: GRID,
        };
        assert_eq!(full.group_layout(), AwbGroupLayout::SingleTilePerGroup);
        assert_eq!(full.group_layout(), brute_force(&full));

        // 2x зум по центру: ячейки кадрирования 1024×768 -> плитки 32×24 по 32×32 ячейки.
        let zoom_2x = FrontPassAwbShape {
            crop_offset_cells: (512, 384),
            crop_cells: (1024, 768),
            ..full
        };
        assert_eq!(zoom_2x.group_layout(), AwbGroupLayout::SingleTilePerGroup);
        assert_eq!(zoom_2x.group_layout(), brute_force(&zoom_2x));

        // Дробный зум со смещением: группы пересекают границы плиток.
        let fractional = FrontPassAwbShape {
            crop_offset_cells: (250, 170),
            crop_cells: (1540, 1156),
            ..full
        };
        assert_eq!(fractional.group_layout(), AwbGroupLayout::General);
        assert_eq!(fractional.group_layout(), brute_force(&fractional));
    }
}
