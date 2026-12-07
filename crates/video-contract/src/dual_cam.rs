//! Контракт режима Dual-Cam (`VD17`: одновременный поток задней и фронтальной камер и PiP).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Минимальный относительный размер PiP-окошка (доля ширины кадра).
pub const MIN_PIP_SCALE: f32 = 0.15;
/// Максимальный относительный размер PiP-окошка (доля ширины кадра).
pub const MAX_PIP_SCALE: f32 = 0.55;

/// Включён ли режим Dual-Cam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DualCamToggle {
    /// Обычная запись одной камерой — умолчание.
    #[default]
    Off,
    /// Одновременная запись с задней и фронтальной камер.
    On,
}

impl DualCamToggle {
    /// Включён ли режим Dual-Cam.
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Режим сохранения в Dual-Cam (`VD17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DualCamOutputLayout {
    /// Один итоговый файл с окошком PiP — умолчание (`VD17`).
    #[default]
    SinglePipFile,
    /// Два отдельных синхронных файла (задняя + фронталка).
    TwoSeparateFiles,
}

impl DualCamOutputLayout {
    /// Все варианты сохранения Dual-Cam.
    pub const ALL: [Self; 2] = [Self::SinglePipFile, Self::TwoSeparateFiles];
}

/// Какая камера находится в плавающем окошке PiP (`VD17`, свап двойным тапом).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DualCamWindowSource {
    /// Задняя на фоне, фронталка в окошке — умолчание.
    #[default]
    FrontInPip,
    /// Фронталка на фоне, задняя в окошке.
    RearInPip,
}

/// Ошибка создания [`NormalizedCoord`].
#[derive(Debug, Clone, Copy, PartialEq, Error)]
#[error("нормированная координата должна быть конечной и в диапазоне 0.0..=1.0, получено {value}")]
pub struct NormalizedCoordError {
    /// Отклонённое значение.
    pub value: f32,
}

/// Нормированная координата в диапазоне `0.0..=1.0` (`-0.0` приводится к `0.0`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct NormalizedCoord(f32);

impl NormalizedCoord {
    /// Центр (`0.5`).
    pub const CENTER: Self = Self(0.5);

    /// Создаёт проверенную нормированную координату.
    pub fn try_new(value: f32) -> Result<Self, NormalizedCoordError> {
        if value.is_finite() && (0.0..=1.0).contains(&value) {
            let normalized = if value == 0.0 { 0.0 } else { value };
            Ok(Self(normalized))
        } else {
            Err(NormalizedCoordError { value })
        }
    }

    /// Возвращает значение `0.0..=1.0`.
    pub const fn value(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for NormalizedCoord {
    type Error = NormalizedCoordError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<NormalizedCoord> for f32 {
    fn from(value: NormalizedCoord) -> Self {
        value.0
    }
}

/// Ошибка создания [`PipScale`].
#[derive(Debug, Clone, Copy, PartialEq, Error)]
#[error("масштаб PiP-окошка должен быть конечным и в диапазоне {MIN_PIP_SCALE}..={MAX_PIP_SCALE}, получено {value}")]
pub struct PipScaleError {
    /// Отклонённое значение.
    pub value: f32,
}

/// Относительная ширина PiP-окошка (`0.15..=0.55`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct PipScale(f32);

impl PipScale {
    /// Размер PiP по умолчанию (`0.30` от ширины кадра).
    pub const DEFAULT: Self = Self(0.30);

    /// Создаёт проверенный масштаб PiP.
    pub fn try_new(value: f32) -> Result<Self, PipScaleError> {
        if value.is_finite() && (MIN_PIP_SCALE..=MAX_PIP_SCALE).contains(&value) {
            Ok(Self(value))
        } else {
            Err(PipScaleError { value })
        }
    }

    /// Возвращает масштаб `0.15..=0.55`.
    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for PipScale {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<f32> for PipScale {
    type Error = PipScaleError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<PipScale> for f32 {
    fn from(value: PipScale) -> Self {
        value.0
    }
}

/// Положение, размер и активная камера окошка PiP.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PipGeometry {
    /// Нормированный центр окошка по X (`0.0` — левый край, `1.0` — правый).
    pub center_x: NormalizedCoord,
    /// Нормированный центр окошка по Y (`0.0` — верхний край, `1.0` — нижний).
    pub center_y: NormalizedCoord,
    /// Относительная ширина окошка (`0.15..=0.55`).
    pub width_fraction: PipScale,
    /// Какая камера рисуется внутри окошка.
    pub window_source: DualCamWindowSource,
}

impl Default for PipGeometry {
    fn default() -> Self {
        Self {
            // Правый верхний угол по умолчанию с безопасным отступом от края.
            center_x: NormalizedCoord(0.80),
            center_y: NormalizedCoord(0.22),
            width_fraction: PipScale::DEFAULT,
            window_source: DualCamWindowSource::FrontInPip,
        }
    }
}

/// Полный набор настроек Dual-Cam.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DualCamSettings {
    /// Включён ли режим Dual-Cam.
    pub enabled: DualCamToggle,
    /// Сохранять 1 файл с PiP или 2 отдельных синхронных файла.
    pub layout: DualCamOutputLayout,
    /// Геометрия и источник плавающего окошка.
    pub pip: PipGeometry,
}
