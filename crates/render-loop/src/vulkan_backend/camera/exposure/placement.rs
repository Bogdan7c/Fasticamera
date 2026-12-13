//! Где сетка статистики лежит в осях активной области сенсора (для весов замера AE).
//!
//! Регион тапа (`MeteringRegion`) задан в нормированных осях **активной области** сенсора — тех же, в
//! которых HAL понимает `AE_REGIONS`. Статистика ISP считается по другому прямоугольнику: по
//! кадрированию видоискателя (`ViewfinderGeometry::crop`) внутри полезной области буфера. Чтобы вес
//! плитки отражал именно тот кусок сцены, на который показал пользователь, нужен перевод
//! «кадрирование в буфере → прямоугольник в активной области».
//!
//! # Честное приближение
//! Паспорт потока не хранит размер активной области, поэтому берём **размер буфера** (на основной камере
//! OnePlus 11 буфер 4096×3072 совпадает с активной областью 4:3). Режим 16:9 читает центральную полосу
//! сенсора: данные лежат в строках 0–2303 буфера 4096×3072 (00 C2), а в осях активной области это строки
//! 384–2687. Поэтому для `SixteenByNine` полезная область считается **центрированной** в активной
//! области, для `FourByThree` — занимающей её целиком. Если у другой камеры вырезка не центральная,
//! тап сместится по оси вырезки; контракт паспорта для точного перевода нужно расширять отдельным
//! решением (в отчёте сессии 08a это отмечено).

use camera_contract::frame_passport::StreamPassport;
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::stream::ReadoutAspect;
use isp_vulkan::viewfinder::PreviewGridPlan;
use scene_estimation::exposure::{MeteringWeightsError, TilePlacement};

/// Какую часть буфера покрывает сетка статистики кадра и какая часть из неё видна в кадре (в координатах буфера).
///
/// Видео читает поле обработки вокруг окна зума, причём поле у «широкого» и «чёткого» планов разное: сетка статистики
/// покрывает поле плана, а в файле видно окно зума. Замер обязан зависеть от окна, а не от плана.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatisticsCoverage {
    /// Область буфера, по которой ISP посчитал плитки статистики (поле плана видео либо кадрирование видоискателя).
    pub grid: PixelRect,
    /// Область буфера, которую видит пользователь; плитки вне неё в замере не участвуют.
    pub visible: PixelRect,
    /// Размер изображения ячеек 2×2, над которым передний проход считал плитки (формула плитки
    /// `ячейка · сетка / ячеек`, делитель — эти размеры). Совпадает с `grid / 2`, кроме уменьшенной сетки превью
    /// (area-box): там делитель — размер выхода плана, а не поле плана. Нужен журналу (`ae_tiles.extent`).
    pub cell_extent: PixelSize,
}

impl StatisticsCoverage {
    /// Сетка покрывает ровно то, что видно (видоискатель без поля вокруг окна).
    pub fn whole_grid_visible(crop: PixelRect) -> Self {
        Self {
            grid: crop,
            visible: crop,
            cell_extent: cell_extent_of(crop),
        }
    }

    /// Покрытие статистики кадра: сетка читает поле плана `plan` (если у кадра есть план сетки; иначе — ровно то, что
    /// видно), а видно в кадре окно `shown`. Для видео поле плана шире окна зума и разное у широкого и чёткого планов.
    pub fn of_frame(plan: Option<&PreviewGridPlan>, shown: PixelRect) -> Self {
        match plan {
            Some(plan) => Self {
                // Делитель плиток — размер выхода плана (при 1:1 он равен полю плана, при area-box меньше его).
                cell_extent: PixelSize::new(plan.output_cells.width, plan.output_cells.height),
                ..Self::grid_with_visible_window(plan.source_crop, shown)
            },
            None => Self::whole_grid_visible(shown),
        }
    }

    /// Сетка покрывает `grid` (поле плана), а видно из неё только окно `visible`.
    pub fn grid_with_visible_window(grid: PixelRect, visible: PixelRect) -> Self {
        Self {
            grid,
            visible,
            cell_extent: cell_extent_of(grid),
        }
    }
}

/// Изображение ячеек 2×2 над прямоугольником буфера `rect`.
fn cell_extent_of(rect: PixelRect) -> PixelSize {
    PixelSize::new(rect.size.width / 2, rect.size.height / 2)
}

/// Положение сетки статистики потока `stream` и видимое окно замера по покрытию `coverage`.
pub(super) fn tile_placement(
    stream: &StreamPassport,
    coverage: StatisticsCoverage,
) -> Result<TilePlacement, MeteringWeightsError> {
    let active = stream.buffer_size;
    if active.width == 0 || active.height == 0 {
        return Err(MeteringWeightsError::InvalidPlacement);
    }
    let offset = valid_area_offset(stream.readout, active, stream.valid_area.size);
    let grid = normalized_rect(offset, active, coverage.grid);
    let placement = TilePlacement::new(
        grid.left,
        grid.top,
        grid.right,
        grid.bottom,
        (f64::from(active.width) / f64::from(active.height)) as f32,
    )?;
    // Видно всё, что покрывает сетка: ограничивать замер нечем.
    if coverage.visible == coverage.grid {
        return Ok(placement);
    }
    let visible = normalized_rect(offset, active, coverage.visible);
    placement.with_visible_window(visible.left, visible.top, visible.right, visible.bottom)
}

/// Прямоугольник в нормированных осях активной области.
struct NormalizedRect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// Прямоугольник буфера `rect` в нормированных осях активной области (буфер начинается в `offset`).
fn normalized_rect(offset: (u32, u32), active: PixelSize, rect: PixelRect) -> NormalizedRect {
    let active_width = f64::from(active.width);
    let active_height = f64::from(active.height);
    let left = (f64::from(offset.0) + f64::from(rect.left)) / active_width;
    let top = (f64::from(offset.1) + f64::from(rect.top)) / active_height;
    NormalizedRect {
        left: left as f32,
        top: top as f32,
        right: (left + f64::from(rect.size.width) / active_width) as f32,
        bottom: (top + f64::from(rect.size.height) / active_height) as f32,
    }
}

/// Смещение начала буфера в осях активной области, пиксели.
fn valid_area_offset(readout: ReadoutAspect, active: PixelSize, valid: PixelSize) -> (u32, u32) {
    match readout {
        ReadoutAspect::FourByThree => (0, 0),
        ReadoutAspect::SixteenByNine => (
            active.width.saturating_sub(valid.width) / 2,
            active.height.saturating_sub(valid.height) / 2,
        ),
    }
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
