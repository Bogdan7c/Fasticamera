//! Совмещение по картинке: эталон на CPU (порт на GPU — сессия 05, поэтому алгоритм «GPU-образный»).
//!
//! Устройство (каждый кусок — свой файл, у каждого свой набор инвариантов):
//! - `pyramid` — мозаика RAW → пирамида яркости (квадрат 2×2 → пиксель, дальше среднее 2×2) и шум
//!   плиток кадра (считается один раз при построении, а не на каждой паре);
//! - `tile_grid` — сетка плиток на кадре-цели: границы плитки на каждом уровне пирамиды;
//! - `texture` — хватает ли плитке фактуры, чтобы мерить сдвиг (устойчивая оценка шума по картинке);
//! - `sampling` — координаты уровня ↔ буфера и билинейное чтение с градиентом, честное «вне кадра»;
//! - `tile_flow` — Лукас–Канаде по одной плитке: сдвиг плюс яркостная поправка;
//! - `linear_solve` — маленькие системы нормальных уравнений без внешних крейтов;
//! - `normal_equations` — суммы общей подгонки и неопределённость найденной поправки;
//! - `global_fit` — устойчивая подгонка по плиткам и отбор выбросов;
//! - `alignment` и `alignment_summary` — функция `align`, которая всё это собирает;
//! - `warp` — перенос опорного уровня на сетку цели (для видов и замеров у потребителей).
//!
//! # Координаты
//! Все точки — в пикселях RAW-буфера кадра (см. `units`). Мозаика может начинаться не в углу буфера
//! (полезная область со смещением, вырезка) — её начало задаёт [`MosaicOrigin`], и пирамида переводит
//! пиксели уровня в буфер с ним. Так подсказка гироскопа (посчитанная по оси в координатах буфера),
//! центры плиток и ответ живут в одних координатах.
//!
//! Плитки не зависят друг от друга, глобальных сортировок по пикселям нет, число итераций
//! фиксировано (с ранним остановом): всё это переносится на GPU без смены алгоритма.

mod alignment;
mod alignment_summary;
mod global_fit;
pub mod linear_solve;
mod normal_equations;
mod pyramid;
mod sampling;
mod texture;
pub mod tile_fit;
mod tile_flow;
mod tile_grid;
mod warp;

#[cfg(test)]
#[path = "alignment_tests.rs"]
mod alignment_tests;
#[cfg(test)]
#[path = "pyramid_tests.rs"]
mod pyramid_tests;
#[cfg(test)]
#[path = "test_scene.rs"]
pub(crate) mod test_scene;
#[cfg(test)]
#[path = "warp_tests.rs"]
mod warp_tests;

pub use alignment::align;
pub use warp::{WarpedLevel, WarpedSample, warp_reference_onto_target};

use self::alignment_summary::FitUncertainty;
use self::tile_grid::TileGrid;
use crate::answer::{ImageEvidence, ImageFailure};
use crate::config::ImageAlignConfig;
use crate::transform::TargetToReference;
use crate::units::{BufferPoint, PixelDistance};

/// Где мозаика начинается в RAW-буфере кадра: левый верхний отсчёт мозаики — пиксель буфера
/// `(left, top)`. У полного кадра это угол буфера; у полезной области со смещением или вырезки — её начало.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MosaicOrigin {
    pub left: u32,
    pub top: u32,
}

impl MosaicOrigin {
    /// Мозаика начинается в углу буфера.
    pub const BUFFER_CORNER: Self = Self { left: 0, top: 0 };

    /// Начало как точка буфера (угол пикселя, не его центр).
    fn as_buffer_point(self) -> BufferPoint {
        BufferPoint::new(f64::from(self.left), f64::from(self.top))
    }
}

/// Мозаика кадра без копии: отсчёты `u16` (RAW10/RAW16 после распаковки), строки с шагом.
#[derive(Debug, Clone, Copy)]
pub struct MosaicView<'a> {
    pub samples: &'a [u16],
    /// Ширина и высота мозаики в отсчётах (чётные).
    pub width: u32,
    pub height: u32,
    /// Шаг строки в отсчётах (≥ ширины).
    pub row_stride: u32,
    /// Чёрный по позициям квадрата 2×2: `[(0,0), (1,0), (0,1), (1,1)]` как `(x, y)` внутри квадрата.
    pub black_level: [f32; 4],
    /// Где первый отсчёт `samples` лежит в RAW-буфере кадра.
    pub origin: MosaicOrigin,
}

/// Один уровень пирамиды яркости.
#[derive(Debug, Clone, PartialEq)]
pub struct LumaLevel {
    pub width: u32,
    pub height: u32,
    /// Яркость по строкам, без шага.
    pub pixels: Vec<f32>,
    /// Сколько пикселей буфера в одном пикселе уровня (2 на уровне 0, 4 на уровне 1, …).
    pub buffer_px_per_pixel: f64,
    /// Левый верхний угол уровня (угол его пикселя `(0, 0)`) в пикселях буфера — начало мозаики.
    pub origin_in_buffer: BufferPoint,
}

/// Шум плиток кадра на уровне 0 для одной сетки (см. `texture::estimate_base_noise_sigma`).
#[derive(Debug, Clone, PartialEq)]
struct TileNoise {
    grid: TileGrid,
    /// σ плитки в порядке сетки «по строкам».
    base_sigma: Vec<f64>,
}

/// Пирамида яркости кадра вместе с шумом его плиток.
///
/// Пирамида строится под настройки совмещения: число уровней и сетка плиток берутся из
/// [`ImageAlignConfig`], а шум каждой плитки считается один раз — кадр, который сейчас цель, в следующей
/// паре станет опорным, и пересчитывать его шум незачем.
#[derive(Debug, Clone, PartialEq)]
pub struct LumaPyramid {
    levels: Vec<LumaLevel>,
    tile_noise: TileNoise,
}

impl LumaPyramid {
    /// Строит пирамиду из мозаики под настройки `config` (уровни, сетка плиток).
    ///
    /// Уровень 0: квадрат 2×2 → один пиксель, «сумма четырёх отсчётов минус их чёрный» (линейно,
    /// `f32`, отрицательные значения НЕ обрезаются — иначе среднее сместилось бы в тенях).
    /// Следующие уровни — среднее 2×2.
    ///
    /// Ошибки: неверные настройки — `InvalidSettings`; нечётные или нулевые размеры, срез короче
    /// нужного, шаг строки меньше ширины, уровней больше, чем помещается в кадр, — `FrameTooSmall`.
    pub fn from_mosaic(view: MosaicView<'_>, config: &ImageAlignConfig) -> Result<Self, ImageFailure> {
        config.validate().map_err(ImageFailure::InvalidSettings)?;
        let levels = pyramid::build_levels(view, config.levels)?;
        let grid = TileGrid {
            columns: config.tile_columns,
            rows: config.tile_rows,
        };
        let base = levels.first().ok_or(ImageFailure::FrameTooSmall)?;
        let tile_noise = TileNoise {
            grid,
            base_sigma: pyramid::tile_noise_sigmas(base, grid),
        };
        Ok(Self { levels, tile_noise })
    }

    /// Уровень `index` (0 — половинное разрешение мозаики).
    pub fn level(&self, index: usize) -> Option<&LumaLevel> {
        self.levels.get(index)
    }

    /// Сколько уровней.
    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    /// Построена ли пирамида под эти настройки (число уровней и сетка плиток).
    pub fn is_built_for(&self, config: &ImageAlignConfig) -> bool {
        self.levels.len() == config.levels as usize
            && self.tile_noise.grid.columns == config.tile_columns
            && self.tile_noise.grid.rows == config.tile_rows
    }

    /// Шум плитки `tile_index` (порядок сетки) на уровне 0. Сетка сверена `is_built_for` до вызова,
    /// поэтому индекс вне сетки — нарушение плана; тогда отдаётся пол шума (`texture::NOISE_FLOOR`):
    /// он лишь ослабит поправку шума плитки, но не выдумает фактуру — фактура проверяется отдельно.
    fn tile_noise_sigma(&self, tile_index: usize) -> f64 {
        self.tile_noise
            .base_sigma
            .get(tile_index)
            .copied()
            .unwrap_or(texture::NOISE_FLOOR)
    }
}

/// Какому кадру не хватило фактуры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureMissingIn {
    /// Плитка цели ровная или шумная.
    Target,
    /// Опорный кадр там, куда плитку кладёт подсказка, ровный (например, пересвет).
    Reference,
}

/// Состояние плитки после совмещения. Сдвиг есть только у измеренных плиток.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TileState {
    /// Согласна с общим переносом (по ней посчитан ответ). `offset_px` — найденная поправка поверх
    /// подсказки в пикселях буфера опорного кадра; `residual_px` — остаток от общего переноса.
    Inlier { offset_px: (f64, f64), residual_px: f64 },
    /// Измерена, но не согласна (движется сама или ошибка).
    Outlier { offset_px: (f64, f64), residual_px: f64 },
    /// Фактуры не хватает, сдвиг не мерился.
    NoTexture(TextureMissingIn),
    /// По подсказке плитка уходит за край опорного кадра.
    LeftTheFrame,
    /// Уточнение разошлось (сдвиг дальше плитки, нереальная яркость, нечисловые значения).
    Diverged,
    /// На последней ступени пирамиды итерации кончились раньше сходимости.
    NotConverged,
    /// На последней ступени система вырождена: сдвиг не определён.
    Degenerate,
}

impl TileState {
    /// Добавляет `delta` к сдвигу измеренной плитки (перенос отсчёта сдвига на другую подсказку).
    fn rebase_offset(&mut self, delta: (f64, f64)) {
        if let Self::Inlier { offset_px, .. } | Self::Outlier { offset_px, .. } = self {
            *offset_px = (offset_px.0 + delta.0, offset_px.1 + delta.1);
        }
    }
}

/// Одна плитка сетки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileMatch {
    /// Середина плитки в кадре-цели, пиксели буфера.
    pub center: BufferPoint,
    pub state: TileState,
}

impl TileMatch {
    /// Найденная поправка поверх подсказки (пиксели буфера); `None` — плитка не измерена.
    pub fn offset_px(&self) -> Option<(f64, f64)> {
        match self.state {
            TileState::Inlier { offset_px, .. } | TileState::Outlier { offset_px, .. } => Some(offset_px),
            _ => None,
        }
    }

    /// Остаток плитки от общего переноса (пиксели буфера); `None` — плитка не измерена.
    pub fn residual_px(&self) -> Option<f64> {
        match self.state {
            TileState::Inlier { residual_px, .. } | TileState::Outlier { residual_px, .. } => Some(residual_px),
            _ => None,
        }
    }
}

/// Итог совмещения.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageFit {
    /// Подсказка, затем поправка картинки: для точки цели — где она в опорном кадре.
    pub transform: TargetToReference,
    pub tiles: Vec<TileMatch>,
    pub evidence: ImageEvidence,
    uncertainty: FitUncertainty,
}

impl ImageFit {
    /// Ожидаемая ошибка переноса в точке цели `target_point`, пиксели буфера: ошибка общей поправки по
    /// ковариации взвешенного МНК с множителем `expected_error_gain` (не разброс одной плитки — тот в
    /// `evidence.residual`), не меньше пола. Если система вырождена — разброс плитки (заведомо больше).
    pub fn expected_error_at(&self, target_point: BufferPoint) -> PixelDistance {
        self.uncertainty.expected_error_at(target_point)
    }
}
