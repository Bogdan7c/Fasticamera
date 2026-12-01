//! Плоскости эталона: мозаика `f32`, усиление по отсчёту и карта «сколько кадров сложилось».
//!
//! # Координаты
//! Плоскость — это действительная область RAW-буфера в шве «стадия над мозаикой» V4: по строкам,
//! ширина — ширина действительной области, отсчёт `(0, 0)` плоскости — угол действительной области
//! в буфере ([`PlaneGeometry::origin`]). Угол может стоять на нечётной позиции буфера, поэтому
//! цвет отсчёта и канал модели шума считаются от координат БУФЕРА (`плоскость + угол`), а не
//! плоскости: [`PlaneGeometry::colour_at`], [`PlaneGeometry::quad_position`].
//!
//! # Значения
//! `плоскость = min(max(raw − чёрный, 0) / (белый − чёрный) × виньетирование(x, y) × баланс[цвет], обрезка)`.
//! Модель сама ничего не зажимает: отрицательные значения (инвариант 1) проходят все её шаги
//! как есть, а проверка входа требует только конечности.

use camera_contract::geometry::PixelSize;

use crate::clip::ClipLevel;
use camera_contract::raw_format::CfaLayout;
use noise_model::{AppliedGain, QuadPosition};

/// Раскладка Bayer верхнего левого квадрата 2×2 буфера (только мозаики с периодом 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BayerLayout {
    Rggb,
    Grbg,
    Gbrg,
    Bggr,
}

/// Мозаика буфера — не Bayer с периодом 2 (RGB, моно, ближний ИК): временному слою по своему
/// цвету читать нечего.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("временной слой работает только с мозаикой Bayer 2×2, раскладка буфера {layout:?}")]
pub struct UnsupportedLayout {
    /// Раскладка из паспорта потока.
    pub layout: CfaLayout,
}

impl TryFrom<CfaLayout> for BayerLayout {
    type Error = UnsupportedLayout;

    fn try_from(layout: CfaLayout) -> Result<Self, Self::Error> {
        match layout {
            CfaLayout::Rggb => Ok(Self::Rggb),
            CfaLayout::Grbg => Ok(Self::Grbg),
            CfaLayout::Gbrg => Ok(Self::Gbrg),
            CfaLayout::Bggr => Ok(Self::Bggr),
            CfaLayout::Rgb | CfaLayout::Mono | CfaLayout::Nir => Err(UnsupportedLayout { layout }),
        }
    }
}

/// Цвет отсчёта мозаики. Два зелёных различаются: у них свои каналы модели шума и свой баланс
/// (`[R, G_even, G_odd, B]` у HAL), и временной слой их не смешивает.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MosaicColour {
    Red,
    /// Зелёный в строке с красным.
    GreenOnRedRow,
    /// Зелёный в строке с синим.
    GreenOnBlueRow,
    Blue,
}

impl BayerLayout {
    /// Цвет позиции квадрата 2×2 буфера (порядок позиций — как у [`QuadPosition`]).
    pub fn colour_of(self, position: QuadPosition) -> MosaicColour {
        use MosaicColour::{Blue, GreenOnBlueRow, GreenOnRedRow, Red};
        let quad = match self {
            Self::Rggb => [Red, GreenOnRedRow, GreenOnBlueRow, Blue],
            Self::Grbg => [GreenOnRedRow, Red, Blue, GreenOnBlueRow],
            Self::Gbrg => [GreenOnBlueRow, Blue, Red, GreenOnRedRow],
            Self::Bggr => [Blue, GreenOnBlueRow, GreenOnRedRow, Red],
        };
        quad[position.index()]
    }
}

/// Размер и место плоскости в буфере, раскладка мозаики.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaneGeometry {
    size: PixelSize,
    origin: PlaneOrigin,
    layout: BayerLayout,
}

/// Угол действительной области в пикселях буфера: где отсчёт `(0, 0)` плоскости.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaneOrigin {
    pub left: u32,
    pub top: u32,
}

/// Геометрия плоскости непригодна.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PlaneGeometryError {
    /// Плоскость меньше квадрата 2×2: у какого-то цвета нет ни одного отсчёта.
    #[error("плоскость {width}×{height} меньше квадрата 2×2 мозаики")]
    SmallerThanQuad { width: u32, height: u32 },
    /// Угол плюс размер выходят за `u32`: координат буфера таких не бывает.
    #[error("плоскость выходит за координаты буфера")]
    OutsideBufferCoordinates,
}

impl PlaneGeometry {
    /// Геометрия плоскости `size` с углом `origin` в буфере раскладки `layout`.
    pub fn new(size: PixelSize, origin: PlaneOrigin, layout: BayerLayout) -> Result<Self, PlaneGeometryError> {
        if size.width < 2 || size.height < 2 {
            return Err(PlaneGeometryError::SmallerThanQuad {
                width: size.width,
                height: size.height,
            });
        }
        if origin.left.checked_add(size.width).is_none() || origin.top.checked_add(size.height).is_none() {
            return Err(PlaneGeometryError::OutsideBufferCoordinates);
        }
        Ok(Self { size, origin, layout })
    }

    pub const fn width(&self) -> u32 {
        self.size.width
    }

    pub const fn height(&self) -> u32 {
        self.size.height
    }

    pub const fn origin(&self) -> PlaneOrigin {
        self.origin
    }

    pub const fn layout(&self) -> BayerLayout {
        self.layout
    }

    /// Число отсчётов плоскости.
    pub fn sample_count(&self) -> usize {
        // u32 × u32 помещается в u64; на 64-битных целях usize = u64, на 32-битных такие плоскости
        // не выделить всё равно (выделение упадёт раньше).
        self.size.pixel_count() as usize
    }

    /// Позиция отсчёта плоскости в квадрате 2×2 БУФЕРА (канал модели шума).
    pub fn quad_position(&self, x: u32, y: u32) -> QuadPosition {
        // Сложение не переполняется: проверено в конструкторе для всех x < width, y < height.
        QuadPosition::of_sample(x.wrapping_add(self.origin.left), y.wrapping_add(self.origin.top))
    }

    /// Цвет отсчёта плоскости.
    pub fn colour_at(&self, x: u32, y: u32) -> MosaicColour {
        self.layout.colour_of(self.quad_position(x, y))
    }

    /// Индекс отсчёта в массиве по строкам.
    pub(crate) fn index(&self, x: u32, y: u32) -> usize {
        y as usize * self.size.width as usize + x as usize
    }

    /// Отсчёт внутри плоскости.
    pub fn contains(&self, x: i64, y: i64) -> bool {
        (0..i64::from(self.size.width)).contains(&x) && (0..i64::from(self.size.height)).contains(&y)
    }
}

/// Плоскость не собрана: размер массива или значение не годятся.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum PlaneError {
    /// Число значений не совпадает с размером плоскости.
    #[error("в плоскости {expected} отсчётов, передано {actual}")]
    LengthMismatch { expected: usize, actual: usize },
    /// Значение отсчёта недопустимо для этой плоскости (см. `PlaneValueRule`).
    #[error("отсчёт ({x}, {y}) = {value}: {rule:?}")]
    InvalidValue {
        x: u32,
        y: u32,
        value: f32,
        rule: PlaneValueRule,
    },
}

/// Какое правило значений нарушено.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaneValueRule {
    /// Мозаика: значение должно быть конечным (знак любой).
    FiniteSignal,
    /// Усиление: конечное и больше нуля.
    PositiveGain,
    /// Карта накопления: ноль (памяти нет) или конечное не меньше 1.
    ZeroOrAtLeastOneFrame,
    /// Уровень обрезки: конечный и больше нуля (как у `ClipLevel`).
    PositiveClipLevel,
}

/// Проверка значений по строкам: первое нарушение — с координатами.
fn check_values(
    geometry: &PlaneGeometry,
    values: &[f32],
    rule: PlaneValueRule,
    is_valid: impl Fn(f32) -> bool,
) -> Result<(), PlaneError> {
    let expected = geometry.sample_count();
    if values.len() != expected {
        return Err(PlaneError::LengthMismatch {
            expected,
            actual: values.len(),
        });
    }
    let width = geometry.width() as usize;
    match values.iter().position(|value| !is_valid(*value)) {
        None => Ok(()),
        Some(index) => Err(PlaneError::InvalidValue {
            x: (index % width) as u32,
            y: (index / width) as u32,
            value: values[index],
            rule,
        }),
    }
}

/// Мозаика `f32` в единицах плоскости шва. Инвариант: все значения конечны; знак любой.
#[derive(Debug, Clone, PartialEq)]
pub struct MosaicPlane {
    geometry: PlaneGeometry,
    values: Vec<f32>,
}

impl MosaicPlane {
    /// Плоскость из значений по строкам.
    pub fn new(geometry: PlaneGeometry, values: Vec<f32>) -> Result<Self, PlaneError> {
        check_values(&geometry, &values, PlaneValueRule::FiniteSignal, f32::is_finite)?;
        Ok(Self { geometry, values })
    }

    /// Значения, уже проверенные владельцем (рамка сложения проверяет каждое при записи).
    pub(crate) fn from_checked(geometry: PlaneGeometry, values: Vec<f32>) -> Self {
        Self { geometry, values }
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        &self.geometry
    }

    /// Отсчёт `(x, y)`; координаты — внутри плоскости (иначе паника индекса: ошибка вызывающего).
    pub fn value(&self, x: u32, y: u32) -> f32 {
        self.values[self.geometry.index(x, y)]
    }

    /// Все значения по строкам.
    pub fn values(&self) -> &[f32] {
        &self.values
    }
}

/// Усиление каждого отсчёта `g = виньетирование(x, y) × баланс[цвет]` — то, на что умножен сырой
/// нормированный сигнал в плоскости. Нужен модели шума: дисперсия отсчёта плоскости — `g·S·y + g²·O`.
#[derive(Debug, Clone, PartialEq)]
pub struct GainPlane {
    geometry: PlaneGeometry,
    gains: Vec<AppliedGain>,
}

impl GainPlane {
    /// Плоскость усилений из значений по строкам: каждое конечное и больше нуля.
    pub fn new(geometry: PlaneGeometry, gains: &[f32]) -> Result<Self, PlaneError> {
        check_values(&geometry, gains, PlaneValueRule::PositiveGain, |_| true)?;
        let width = geometry.width() as usize;
        let mut checked = Vec::with_capacity(gains.len());
        for (index, gain) in gains.iter().enumerate() {
            // Правило «конечное и больше нуля» — у самого `AppliedGain` модели шума: одна проверка,
            // а не своя копия; отказ отдаётся с координатами отсчёта.
            let applied = AppliedGain::new(f64::from(*gain)).map_err(|_| PlaneError::InvalidValue {
                x: (index % width) as u32,
                y: (index / width) as u32,
                value: *gain,
                rule: PlaneValueRule::PositiveGain,
            })?;
            checked.push(applied);
        }
        Ok(Self {
            geometry,
            gains: checked,
        })
    }

    /// Единичное усиление везде (вырезки стенда без виньетирования и баланса).
    pub fn unity(geometry: PlaneGeometry) -> Self {
        Self {
            gains: vec![AppliedGain::UNITY; geometry.sample_count()],
            geometry,
        }
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        &self.geometry
    }

    /// Усиление отсчёта `(x, y)`.
    pub fn gain(&self, x: u32, y: u32) -> AppliedGain {
        self.gains[self.geometry.index(x, y)]
    }
}

/// Уровень обрезки каждого отсчёта плоскости, в единицах плоскости.
///
/// Обрезка бывает одной на кадр (прежняя основа тона: `min(…, 1)`) или СВОЕЙ в каждой точке (основы тона в рабочем
/// пространстве: «свой белый точки» `L = min_c(s_c · wb_c)` по карте виньетирования, решение 177 foundation). Шейдер
/// спрашивает уровень у отсчёта (`plane_clip_level(xy)`), поэтому и эталон держит его по отсчёту: одного числа на
/// кадр мало там, где виньетирование меняет белый по кадру. Инвариант: каждый уровень конечен и больше нуля.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipPlane {
    geometry: PlaneGeometry,
    levels: Vec<ClipLevel>,
}

impl ClipPlane {
    /// Уровни по строкам: каждый конечен и больше нуля (иначе — отказ с координатами отсчёта).
    pub fn new(geometry: PlaneGeometry, levels: &[f32]) -> Result<Self, PlaneError> {
        check_values(&geometry, levels, PlaneValueRule::PositiveClipLevel, |_| true)?;
        let width = geometry.width() as usize;
        let mut checked = Vec::with_capacity(levels.len());
        for (index, level) in levels.iter().enumerate() {
            // Правило «конечный и больше нуля» — у самого `ClipLevel`: одна проверка, отказ — с координатами.
            let clip = ClipLevel::new(*level).map_err(|_| PlaneError::InvalidValue {
                x: (index % width) as u32,
                y: (index / width) as u32,
                value: *level,
                rule: PlaneValueRule::PositiveClipLevel,
            })?;
            checked.push(clip);
        }
        Ok(Self {
            geometry,
            levels: checked,
        })
    }

    /// Один уровень на весь кадр (политика «один уровень», вырезки стенда).
    pub fn uniform(geometry: PlaneGeometry, level: ClipLevel) -> Self {
        Self {
            levels: vec![level; geometry.sample_count()],
            geometry,
        }
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        &self.geometry
    }

    /// Уровень обрезки отсчёта `(x, y)`.
    pub fn level(&self, x: u32, y: u32) -> ClipLevel {
        self.levels[self.geometry.index(x, y)]
    }
}

/// Карта «сколько кадров сложилось» (решение 166 foundation; её читает пространственный слой 06).
///
/// Значение — эффективное число сложенных кадров: `1` — только текущий кадр, `N` — шум примерно
/// как у среднего N кадров. `0` — памяти в этой точке нет (не попала в кадр при переносе или
/// отброшена). Инвариант: каждое значение `0` или конечное `≥ 1`.
#[derive(Debug, Clone, PartialEq)]
pub struct CountPlane {
    geometry: PlaneGeometry,
    counts: Vec<f32>,
}

impl CountPlane {
    /// Карта из значений по строкам.
    pub fn new(geometry: PlaneGeometry, counts: Vec<f32>) -> Result<Self, PlaneError> {
        check_values(&geometry, &counts, PlaneValueRule::ZeroOrAtLeastOneFrame, |count| {
            count == 0.0 || (count.is_finite() && count >= 1.0)
        })?;
        Ok(Self { geometry, counts })
    }

    /// Карта после начала памяти: везде ровно один кадр.
    pub fn single_frame(geometry: PlaneGeometry) -> Self {
        Self {
            counts: vec![1.0; geometry.sample_count()],
            geometry,
        }
    }

    /// Значения, уже проверенные рамкой сложения.
    pub(crate) fn from_checked(geometry: PlaneGeometry, counts: Vec<f32>) -> Self {
        Self { geometry, counts }
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        &self.geometry
    }

    /// Сколько кадров сложилось в `(x, y)` (`0` — памяти нет).
    pub fn count(&self, x: u32, y: u32) -> f32 {
        self.counts[self.geometry.index(x, y)]
    }

    /// Все значения по строкам.
    pub fn counts(&self) -> &[f32] {
        &self.counts
    }
}

#[cfg(test)]
#[path = "plane_tests.rs"]
mod tests;
