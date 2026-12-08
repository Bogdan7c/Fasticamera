//! Контракт режима Dual-Cam (`VD17`: одновременный поток задней и фронтальной камер и PiP).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Минимальный относительный размер PiP-окошка (доля ширины кадра).
pub const MIN_PIP_SCALE: f32 = 0.18;
/// Максимальный относительный размер PiP-окошка (доля ширины кадра).
pub const MAX_PIP_SCALE: f32 = 0.45;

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

/// Форма (соотношение сторон) плавающего окошка PiP в Dual-Cam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipAspectRatio {
    /// Карточка 3:4 в портрете (4:3 в альбоме), как на iOS — умолчание.
    #[default]
    Card3x4,
    /// Пропорции активного видеокадра (9:16 в портрете, 16:9 в альбоме).
    MatchFrame,
}

impl PipAspectRatio {
    /// Все доступные варианты пропорций PiP.
    pub const ALL: [Self; 2] = [Self::Card3x4, Self::MatchFrame];

    /// Отношение `width / height` окошка для кадра заданного размера.
    pub fn width_over_height(self, frame_width: f32, frame_height: f32) -> f32 {
        let safe_w = if frame_width.is_finite() && frame_width > 0.0 {
            frame_width
        } else {
            1.0
        };
        let safe_h = if frame_height.is_finite() && frame_height > 0.0 {
            frame_height
        } else {
            1.0
        };
        match self {
            Self::Card3x4 => {
                if safe_w >= safe_h {
                    4.0 / 3.0
                } else {
                    3.0 / 4.0
                }
            }
            Self::MatchFrame => safe_w / safe_h,
        }
    }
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

/// Относительная ширина PiP-окошка (`0.18..=0.45`).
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

    /// Возвращает масштаб `0.18..=0.45`.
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

/// Положение, размер, пропорции и активная камера окошка PiP.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PipGeometry {
    /// Нормированный центр окошка по X (`0.0` — левый край, `1.0` — правый).
    pub center_x: NormalizedCoord,
    /// Нормированный центр окошка по Y (`0.0` — верхний край, `1.0` — нижний).
    pub center_y: NormalizedCoord,
    /// Относительная ширина окошка (`0.18..=0.45`).
    pub width_fraction: PipScale,
    /// Пропорции окошка (`Card3x4` по умолчанию как на iOS или `MatchFrame`).
    pub aspect: PipAspectRatio,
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
            aspect: PipAspectRatio::Card3x4,
            window_source: DualCamWindowSource::FrontInPip,
        }
    }
}

/// Полный набор настроек Dual-Cam (всегда сохраняет 1 синхронный файл с PiP, как на iPhone).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DualCamSettings {
    /// Включён ли режим Dual-Cam.
    pub enabled: DualCamToggle,
    /// Геометрия и источник плавающего окошка.
    pub pip: PipGeometry,
}
