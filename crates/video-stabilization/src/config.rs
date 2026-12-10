//! Валидируемая конфигурация видеостабилизатора, режимов OIS, авто-зума и дисторсии.
//!
//! Все параметры проходят явную проверку [`StabilizerConfig::validate`] (включая десериализацию),
//! чтобы недопустимый кроп, нулевая сетка или нечисловые коэффициенты отвергались сразу.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use video_contract::{HorizonBehavior, StabilizationMode, StabilizationSettings};

use crate::framing::FramingPolicy;
use crate::latency_budget::{LookAheadWindow, StabilizationLatencyBudgets};

/// Минимальный и максимальный размеры узлов сетки варпа по одной оси.
pub const MIN_GRID_NODES: usize = 2;
/// Верхний предел узлов сетки варпа (`17×17` по умолчанию; `65×65` — с запасом под калибровку).
pub const MAX_GRID_NODES: usize = 65;

/// Поведение компенсации оптической стабилизации объектива (`VD9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OisCompensationMode {
    /// Чистая гиростабилизация (для ширика, фронталки и основной при `OIS = OFF`, итог `00.md`).
    #[default]
    PureGyro,
    /// Гибридный режим при активном оптостабе (`OIS = ON`, например в темноте от смаза):
    /// ВЧ-дрожь по pitch/yaw поглощает линза OIS, гироскоп ведёт крен и плавные панорамы,
    /// а визуальное совмещение `TargetToReference` корректирует низкочастотный остаток без двоения.
    HybridWithOis,
}

/// Модель радиальной дисторсии объектива (для учёта кривизны ширика у границ кадра).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RadialDistortion {
    /// Точечная камера без искажений — умолчание для основной камеры.
    #[default]
    None,
    /// Радиальная модель Брауна–Конради по нормированному радиусу `r² = x² + y²`:
    /// `scale = 1 + k1·r² + k2·r⁴`.
    BrownConrady {
        /// Квадратичный коэффициент дисторсии.
        k1: f64,
        /// Биквадратный коэффициент дисторсии.
        k2: f64,
    },
}

impl RadialDistortion {
    /// Оценочная бочкообразная дисторсия ширика `IMX581` по наблюдениям сессии `denoise 04`
    /// (5–15 % падения фокусного к краю кадра).
    pub const ONEPLUS11_ULTRAWIDE_ESTIMATE: Self = Self::BrownConrady { k1: -0.10, k2: 0.02 };

    /// Проверяет конечность коэффициентов и монотонность отображения в рабочем поле `r ∈ [0..1.5]`.
    pub fn validate(self) -> Result<(), StabilizationConfigError> {
        match self {
            Self::None => Ok(()),
            Self::BrownConrady { k1, k2 } => {
                if !k1.is_finite() || !k2.is_finite() || k1.abs() > 1.0 || k2.abs() > 1.0 {
                    return Err(StabilizationConfigError::InvalidDistortion { k1, k2 });
                }
                // Проверяем отсутствие вырождения (заворота) вплоть до дальнего угла сенсора.
                for step in 1..=15 {
                    let r2 = (f64::from(step) * 0.1).powi(2);
                    let radial = 1.0 + k1 * r2 + k2 * r2 * r2;
                    let deriv = 1.0 + 3.0 * k1 * r2 + 5.0 * k2 * r2 * r2;
                    if radial <= 0.25 || deriv <= 0.2 {
                        return Err(StabilizationConfigError::InvalidDistortion { k1, k2 });
                    }
                }
                Ok(())
            }
        }
    }

    /// Прямая дисторсия нормированных координат луча `(x/z, y/z)` в искажённую плоскость сенсора.
    pub fn distort_normalized(self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Self::None => (x, y),
            Self::BrownConrady { k1, k2 } => {
                let r2 = x * x + y * y;
                let scale = 1.0 + k1 * r2 + k2 * r2 * r2;
                (x * scale, y * scale)
            }
        }
    }

    /// Обратная дисторсия (метод Ньютона) из плоскости сенсора в неискажённый луч.
    pub fn undistort_normalized(self, xd: f64, yd: f64) -> (f64, f64) {
        match self {
            Self::None => (xd, yd),
            Self::BrownConrady { k1, k2 } => {
                let mut x = xd;
                let mut y = yd;
                for _ in 0..8 {
                    let r2 = x * x + y * y;
                    let scale = (1.0 + k1 * r2 + k2 * r2 * r2).max(0.25);
                    let fx = x * scale - xd;
                    let fy = y * scale - yd;
                    // Производная по радиусу: d(r·scale)/dr = 1 + 3·k1·r² + 5·k2·r⁴ (скалярное приближение Якобиана).
                    let d = (1.0 + 3.0 * k1 * r2 + 5.0 * k2 * r2 * r2).max(0.2);
                    x -= fx / d;
                    y -= fy / d;
                }
                (x, y)
            }
        }
    }
}

/// Политика страховочного авто-зума у самой границы сенсора (решение `A2` сессии `06`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum AutoZoomPolicy {
    /// Фиксированный базовый кроп + редкий мягкий подзум до `max_zoom` (до ~1.08×) у самой границы
    /// сенсора с плавным возвратом к `1.0×` за `release_tau_s` секунд — умолчание по `A2`.
    Enabled {
        /// Максимальный множитель страховочного зума сверх базового кропа (`1.01..=1.25`).
        max_zoom: f64,
        /// Постоянная времени плавного отпускания авто-зума обратно к `1.0×`, секунды.
        release_tau_s: f64,
    },
    /// Строго фиксированный кроп без дополнительного зума (при ударе угол упирается в границу).
    Disabled,
}

impl Default for AutoZoomPolicy {
    fn default() -> Self {
        Self::Enabled {
            max_zoom: 1.08,
            release_tau_s: 0.85,
        }
    }
}

/// Политика кропа для режима удержания горизонта в `4K` (`Leveling`, решение `A2` сессии `07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizonLevelingCropPolicy {
    /// Строго честные `1:1` пиксели сенсора без апскейла (`crop ≤ inscribed_w / out_w`):
    /// на `4:3 4096×3072 → 3840×2160` даёт до ~`±14°` выравнивания; при нехватке запаса отключается.
    #[default]
    NoUpscale,
    /// Фиксированный коэффициент из `ModeCropConfig::horizon_4k_leveling` (допускает апскейл).
    FixedScale,
}

/// Целевая ориентация ролика относительно буфера сенсора (`orientation_hint_degrees`).
///
/// Кодер всегда получает landscape-буфер (`W × H`), а поворот для зрителя задаёт метатег MP4
/// (`MediaMuxer.setOrientationHint`). Для верного выравнивания горизонта трекер обязан знать,
/// какая сторона буфера является «верхом» в готовом видео.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoOrientationHint {
    /// Альбомная съёмка (`orientation_hint = 0°`, верх зрителя = `-Y` буфера).
    #[default]
    Landscape0,
    /// Портретная съёмка (`orientation_hint = 90°`, верх зрителя = `-X` буфера).
    Portrait90,
    /// Перевёрнутая альбомная (`orientation_hint = 180°`, верх зрителя = `+Y` буфера).
    ReverseLandscape180,
    /// Перевёрнутая портретная (`orientation_hint = 270°`, верх зрителя = `+X` буфера).
    ReversePortrait270,
}

impl VideoOrientationHint {
    /// Приводит угол контейнера MP4 (`0..360°` по часовой стрелке) к ближайшей четверти оборота.
    #[must_use]
    pub const fn from_degrees_cw(degrees: u16) -> Self {
        let normalized = degrees % 360;
        if normalized >= 45 && normalized < 135 {
            Self::Portrait90
        } else if normalized >= 135 && normalized < 225 {
            Self::ReverseLandscape180
        } else if normalized >= 225 && normalized < 315 {
            Self::ReversePortrait270
        } else {
            Self::Landscape0
        }
    }

    /// Поворот ролика для зрителя по часовой стрелке, радианы (`0`, `π/2`, `π`, `3π/2`).
    #[must_use]
    pub const fn clockwise_rad(self) -> f64 {
        match self {
            Self::Landscape0 => 0.0,
            Self::Portrait90 => std::f64::consts::FRAC_PI_2,
            Self::ReverseLandscape180 => std::f64::consts::PI,
            Self::ReversePortrait270 => 3.0 * std::f64::consts::FRAC_PI_2,
        }
    }

    /// Единичный вектор «вверх для зрителя» в осях сырого буфера камеры (`+x` вправо, `+y` вниз).
    #[must_use]
    pub const fn target_up_in_buffer(self) -> [f64; 2] {
        match self {
            Self::Landscape0 => [0.0, -1.0],
            Self::Portrait90 => [-1.0, 0.0],
            Self::ReverseLandscape180 => [0.0, 1.0],
            Self::ReversePortrait270 => [1.0, 0.0],
        }
    }
}

/// Базовые коэффициенты кропа для режимов стабилизации (`≥ 1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ModeCropConfig {
    /// Базовый кроп для режима `Standard` (минимальное сужение поля ради плавности).
    pub standard: f64,
    /// Базовый кроп для режима `Action` (больший запас под активную тряску и бег).
    pub action: f64,
    /// Базовый кроп для `Horizon Leveling` в `4K` (при `1.32` в `4096×3072` даёт `±30°+` крена).
    pub horizon_4k_leveling: f64,
    /// Дополнительный запас сверх вписанного квадрата для `360° Horizon Lock` в `1080p`/`720p`.
    pub horizon_360_extra_margin: f64,
}

impl Default for ModeCropConfig {
    fn default() -> Self {
        Self {
            standard: 1.08,
            action: 1.18,
            horizon_4k_leveling: 1.32,
            horizon_360_extra_margin: 1.06,
        }
    }
}

/// Размер 2D-сетки узлов варпа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridDimensions {
    /// Число узлов по горизонтали (`cols >= 2`).
    pub cols: usize,
    /// Число узлов по вертикали (`rows >= 2`).
    pub rows: usize,
}

impl Default for GridDimensions {
    fn default() -> Self {
        // 17×17 узлов = 16×16 ячеек/полос — оптимально для текстурной выборки GPU и rolling shutter.
        Self { cols: 17, rows: 17 }
    }
}

/// Ошибка проверки конфигурации стабилизатора.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum StabilizationConfigError {
    /// Недопустимые размеры сетки варпа.
    #[error("размеры сетки ({cols}×{rows}) должны быть в {MIN_GRID_NODES}..={MAX_GRID_NODES}")]
    InvalidGrid {
        /// Заданное число столбцов.
        cols: usize,
        /// Заданное число строк.
        rows: usize,
    },
    /// Слишком длинное окно `look-ahead`.
    #[error("окно look-ahead ({frames} кадров) должно быть в 0..=16")]
    InvalidLookAhead {
        /// Заданная глубина окна.
        frames: usize,
    },
    /// Недопустимый коэффициент базового кропа.
    #[error("кроп режима {mode} ({value}) должен быть конечным и в 1.0..=2.5")]
    InvalidCrop {
        /// Имя режима.
        mode: &'static str,
        /// Отклонённое значение.
        value: f64,
    },
    /// Недопустимые параметры страховочного авто-зума.
    #[error("недопустимые параметры авто-зума (max_zoom={max_zoom}, release_tau_s={release_tau_s})")]
    InvalidAutoZoom {
        /// Максимальный зум.
        max_zoom: f64,
        /// Постоянная времени возврата.
        release_tau_s: f64,
    },
    /// Недопустимый отступ от края сенсора.
    #[error("запас у края сенсора ({safety_margin_px} px) должен быть конечным и в 0.0..=64.0")]
    InvalidSafetyMargin {
        /// Отклонённый запас.
        safety_margin_px: f64,
    },
    /// Недопустимый допуск дыры в гироскопе.
    #[error("допуск дыры гироскопа ({max_gap:?}) должен быть > 0")]
    InvalidMaxGyroGap {
        /// Отклонённая длительность.
        max_gap: Duration,
    },
    /// Недопустимые коэффициенты дисторсии.
    #[error("коэффициенты дисторсии k1={k1}, k2={k2} вырождены или не конечны")]
    InvalidDistortion {
        /// Коэффициент k1.
        k1: f64,
        /// Коэффициент k2.
        k2: f64,
    },
}

/// Полная конфигурация видеостабилизатора [`crate::VideoStabilizer`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "StabilizerConfigSpec", into = "StabilizerConfigSpec")]
pub struct StabilizerConfig {
    settings: StabilizationSettings,
    horizon_behavior: HorizonBehavior,
    look_ahead_frames: usize,
    latency_budgets: StabilizationLatencyBudgets,
    max_gyro_gap: Duration,
    grid: GridDimensions,
    ois_mode: OisCompensationMode,
    auto_zoom: AutoZoomPolicy,
    crops: ModeCropConfig,
    horizon_leveling_crop_policy: HorizonLevelingCropPolicy,
    orientation_hint: VideoOrientationHint,
    distortion: RadialDistortion,
    safety_margin_px: f64,
    framing: FramingPolicy,
}

/// Открытая форма параметров для сборки и десериализации [`StabilizerConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StabilizerConfigSpec {
    /// Пользовательские настройки (режим, чувствительность, реакция на быструю панораму).
    pub settings: StabilizationSettings,
    /// Политика удержания горизонта для текущего разрешения (`Disabled / Leveling / Full360Lock`).
    pub horizon_behavior: HorizonBehavior,
    /// Сколько кадров будущего разрешено держать в очереди `look-ahead` (жёсткий потолок от пула кадров).
    /// Боевое значение даёт [`crate::look_ahead_frames`] по режиму, частоте кадров и тем же
    /// `latency_budgets`; планировщик дополнительно отпускает кадр раньше, если бюджет по времени уже набран.
    pub look_ahead_frames: usize,
    /// Бюджеты задержки `look-ahead` по режимам: задают и момент выдачи кадра, и ширину окна сглаживания.
    /// Приходят из конфигурации запуска; обязаны совпадать с теми, по которым посчитан `look_ahead_frames`.
    pub latency_budgets: StabilizationLatencyBudgets,
    /// Максимально допустимая дыра между показаниями 400 Гц гироскопа (по ум. `20 мс`).
    pub max_gyro_gap: Duration,
    /// Размеры сетки варпа (по ум. `17×17`).
    pub grid: GridDimensions,
    /// Учёт оптостаба (`PureGyro` при `OIS = OFF` или `HybridWithOis`).
    pub ois_mode: OisCompensationMode,
    /// Политика страховочного авто-зума у границы сенсора (`A2`).
    pub auto_zoom: AutoZoomPolicy,
    /// Базовые кропы по режимам.
    pub crops: ModeCropConfig,
    /// Политика кропа для 4K Horizon Leveling (`NoUpscale` по умолчанию по решению A2).
    pub horizon_leveling_crop_policy: HorizonLevelingCropPolicy,
    /// Ориентация итогового видео для верного удержания горизонта в портрете/ландшафте.
    pub orientation_hint: VideoOrientationHint,
    /// Радиальная дисторсия объектива.
    pub distortion: RadialDistortion,
    /// Минимальный отступ от границы полезной области в пикселях буфера (по ум. `2.0` под HA 5×5).
    pub safety_margin_px: f64,
    /// Кадрировка окна «1.0×»: полный угол обзора или «точка в точку» по пикселям сенсора (`4K` на `50/60 к/с`).
    pub framing: FramingPolicy,
}

impl Default for StabilizerConfigSpec {
    fn default() -> Self {
        Self {
            settings: StabilizationSettings::default(),
            horizon_behavior: HorizonBehavior::Disabled,
            look_ahead_frames: 5,
            latency_budgets: StabilizationLatencyBudgets::DEFAULT,
            max_gyro_gap: Duration::from_millis(20),
            grid: GridDimensions::default(),
            ois_mode: OisCompensationMode::PureGyro,
            auto_zoom: AutoZoomPolicy::default(),
            crops: ModeCropConfig::default(),
            horizon_leveling_crop_policy: HorizonLevelingCropPolicy::default(),
            orientation_hint: VideoOrientationHint::default(),
            distortion: RadialDistortion::None,
            safety_margin_px: 2.0,
            framing: FramingPolicy::FullFieldOfView,
        }
    }
}

impl TryFrom<StabilizerConfigSpec> for StabilizerConfig {
    type Error = StabilizationConfigError;

    fn try_from(spec: StabilizerConfigSpec) -> Result<Self, Self::Error> {
        Self::new(spec)
    }
}

impl From<StabilizerConfig> for StabilizerConfigSpec {
    fn from(config: StabilizerConfig) -> Self {
        config.spec()
    }
}

impl Default for StabilizerConfig {
    fn default() -> Self {
        Self {
            settings: StabilizationSettings::default(),
            horizon_behavior: HorizonBehavior::Disabled,
            look_ahead_frames: 5,
            latency_budgets: StabilizationLatencyBudgets::DEFAULT,
            max_gyro_gap: Duration::from_millis(20),
            grid: GridDimensions::default(),
            ois_mode: OisCompensationMode::PureGyro,
            auto_zoom: AutoZoomPolicy::default(),
            crops: ModeCropConfig::default(),
            horizon_leveling_crop_policy: HorizonLevelingCropPolicy::default(),
            orientation_hint: VideoOrientationHint::default(),
            distortion: RadialDistortion::None,
            safety_margin_px: 2.0,
            framing: FramingPolicy::FullFieldOfView,
        }
    }
}

impl StabilizerConfig {
    /// Проверяет все инварианты и создаёт конфигурацию.
    pub fn new(spec: StabilizerConfigSpec) -> Result<Self, StabilizationConfigError> {
        if !(MIN_GRID_NODES..=MAX_GRID_NODES).contains(&spec.grid.cols)
            || !(MIN_GRID_NODES..=MAX_GRID_NODES).contains(&spec.grid.rows)
        {
            return Err(StabilizationConfigError::InvalidGrid {
                cols: spec.grid.cols,
                rows: spec.grid.rows,
            });
        }
        if spec.look_ahead_frames > 16 {
            return Err(StabilizationConfigError::InvalidLookAhead {
                frames: spec.look_ahead_frames,
            });
        }
        if spec.max_gyro_gap.is_zero() {
            return Err(StabilizationConfigError::InvalidMaxGyroGap {
                max_gap: spec.max_gyro_gap,
            });
        }
        if !spec.safety_margin_px.is_finite() || !(0.0..=64.0).contains(&spec.safety_margin_px) {
            return Err(StabilizationConfigError::InvalidSafetyMargin {
                safety_margin_px: spec.safety_margin_px,
            });
        }
        for (mode, val) in [
            ("standard", spec.crops.standard),
            ("action", spec.crops.action),
            ("horizon_4k_leveling", spec.crops.horizon_4k_leveling),
            ("horizon_360_extra_margin", spec.crops.horizon_360_extra_margin),
        ] {
            if !val.is_finite() || !(1.0..=2.5).contains(&val) {
                return Err(StabilizationConfigError::InvalidCrop { mode, value: val });
            }
        }
        if let AutoZoomPolicy::Enabled {
            max_zoom,
            release_tau_s,
        } = spec.auto_zoom
            && (!max_zoom.is_finite()
                || !(1.0..=1.25).contains(&max_zoom)
                || !release_tau_s.is_finite()
                || release_tau_s <= 0.0)
        {
            return Err(StabilizationConfigError::InvalidAutoZoom {
                max_zoom,
                release_tau_s,
            });
        }
        spec.distortion.validate()?;
        Ok(Self {
            settings: spec.settings,
            horizon_behavior: spec.horizon_behavior,
            look_ahead_frames: spec.look_ahead_frames,
            latency_budgets: spec.latency_budgets,
            max_gyro_gap: spec.max_gyro_gap,
            grid: spec.grid,
            ois_mode: spec.ois_mode,
            auto_zoom: spec.auto_zoom,
            crops: spec.crops,
            horizon_leveling_crop_policy: spec.horizon_leveling_crop_policy,
            orientation_hint: spec.orientation_hint,
            distortion: spec.distortion,
            safety_margin_px: spec.safety_margin_px,
            framing: spec.framing,
        })
    }

    /// Возвращает снимок всех полей в открытой структуре.
    pub const fn spec(self) -> StabilizerConfigSpec {
        StabilizerConfigSpec {
            settings: self.settings,
            horizon_behavior: self.horizon_behavior,
            look_ahead_frames: self.look_ahead_frames,
            latency_budgets: self.latency_budgets,
            max_gyro_gap: self.max_gyro_gap,
            grid: self.grid,
            ois_mode: self.ois_mode,
            auto_zoom: self.auto_zoom,
            crops: self.crops,
            horizon_leveling_crop_policy: self.horizon_leveling_crop_policy,
            orientation_hint: self.orientation_hint,
            distortion: self.distortion,
            safety_margin_px: self.safety_margin_px,
            framing: self.framing,
        }
    }

    /// Кадрировка окна «1.0×».
    pub const fn framing(&self) -> FramingPolicy {
        self.framing
    }

    /// Активные пользовательские настройки стабилизации.
    pub const fn settings(&self) -> StabilizationSettings {
        self.settings
    }

    /// Политика удержания горизонта.
    pub const fn horizon_behavior(&self) -> HorizonBehavior {
        self.horizon_behavior
    }

    /// Эффективная задержка `look-ahead` в кадрах (`0` при `Off`).
    pub const fn effective_look_ahead(&self) -> usize {
        match self.settings.mode {
            StabilizationMode::Off => 0,
            StabilizationMode::Standard | StabilizationMode::Action | StabilizationMode::Horizon => {
                self.look_ahead_frames
            }
        }
    }

    /// Бюджеты задержки `look-ahead` по режимам.
    pub const fn latency_budgets(&self) -> StabilizationLatencyBudgets {
        self.latency_budgets
    }

    /// Очередь `look-ahead` активного режима: потолок в кадрах и бюджет времени (при `Off` — без очереди).
    pub const fn look_ahead_window(&self) -> LookAheadWindow {
        LookAheadWindow {
            max_frames: self.effective_look_ahead(),
            time_budget: self.latency_budgets.for_mode(self.settings.mode),
        }
    }

    /// Базовый кроп для активного режима и горизонта.
    pub const fn base_crop_scale(&self) -> f64 {
        match self.settings.mode {
            StabilizationMode::Off => 1.0,
            StabilizationMode::Standard => self.crops.standard,
            StabilizationMode::Action => self.crops.action,
            StabilizationMode::Horizon => match self.horizon_behavior {
                HorizonBehavior::Disabled => self.crops.action,
                HorizonBehavior::Leveling => self.crops.horizon_4k_leveling,
                HorizonBehavior::Full360Lock => self.crops.horizon_360_extra_margin,
            },
        }
    }

    /// Размеры сетки варпа.
    pub const fn grid(&self) -> GridDimensions {
        self.grid
    }

    /// Режим компенсации OIS.
    pub const fn ois_mode(&self) -> OisCompensationMode {
        self.ois_mode
    }

    /// Политика авто-зума.
    pub const fn auto_zoom(&self) -> AutoZoomPolicy {
        self.auto_zoom
    }

    /// Политика кропа для `4K Horizon Leveling`.
    pub const fn horizon_leveling_crop_policy(&self) -> HorizonLevelingCropPolicy {
        self.horizon_leveling_crop_policy
    }

    /// Целевая ориентация ролика для расчёта вертикали горизонта.
    pub const fn orientation_hint(&self) -> VideoOrientationHint {
        self.orientation_hint
    }

    /// Модель радиальной дисторсии.
    pub const fn distortion(&self) -> RadialDistortion {
        self.distortion
    }

    /// Минимальный отступ от краёв сенсора, пиксели буфера.
    pub const fn safety_margin_px(&self) -> f64 {
        self.safety_margin_px
    }

    /// Допустимый разрыв между показаниями гироскопа.
    pub const fn max_gyro_gap(&self) -> Duration {
        self.max_gyro_gap
    }

    /// Возвращает обновлённую копию с новыми пользовательскими настройками.
    pub const fn with_settings(mut self, settings: StabilizationSettings) -> Self {
        self.settings = settings;
        self
    }

    /// Возвращает обновлённую копию с новым режимом горизонта.
    pub const fn with_horizon_behavior(mut self, horizon_behavior: HorizonBehavior) -> Self {
        self.horizon_behavior = horizon_behavior;
        self
    }

    /// Возвращает обновлённую копию с новым режимом компенсации OIS.
    pub const fn with_ois_mode(mut self, ois_mode: OisCompensationMode) -> Self {
        self.ois_mode = ois_mode;
        self
    }

    /// Возвращает обновлённую копию с новой ориентацией ролика.
    pub const fn with_orientation_hint(mut self, orientation_hint: VideoOrientationHint) -> Self {
        self.orientation_hint = orientation_hint;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_invalid_fields_and_roundtrips() {
        let valid = StabilizerConfig::default();
        let json = serde_json::to_string(&valid).expect("сериализация");
        let parsed: StabilizerConfig = serde_json::from_str(&json).expect("чтение");
        assert_eq!(parsed, valid);

        assert!(matches!(
            StabilizerConfig::new(StabilizerConfigSpec {
                grid: GridDimensions { cols: 1, rows: 17 },
                ..StabilizerConfigSpec::default()
            }),
            Err(StabilizationConfigError::InvalidGrid { .. })
        ));
        assert!(matches!(
            StabilizerConfig::new(StabilizerConfigSpec {
                look_ahead_frames: 20,
                ..StabilizerConfigSpec::default()
            }),
            Err(StabilizationConfigError::InvalidLookAhead { .. })
        ));
        assert!(matches!(
            StabilizerConfig::new(StabilizerConfigSpec {
                crops: ModeCropConfig {
                    standard: 0.9,
                    ..ModeCropConfig::default()
                },
                ..StabilizerConfigSpec::default()
            }),
            Err(StabilizationConfigError::InvalidCrop { .. })
        ));
        assert!(matches!(
            StabilizerConfig::new(StabilizerConfigSpec {
                distortion: RadialDistortion::BrownConrady { k1: -0.9, k2: 0.0 },
                ..StabilizerConfigSpec::default()
            }),
            Err(StabilizationConfigError::InvalidDistortion { .. })
        ));
    }

    #[test]
    fn distortion_roundtrips_via_newton_inversion() {
        let d = RadialDistortion::ONEPLUS11_ULTRAWIDE_ESTIMATE;
        for (x, y) in [(0.0, 0.0), (0.3, -0.2), (-0.7, 0.5)] {
            let (xd, yd) = d.distort_normalized(x, y);
            let (xu, yu) = d.undistort_normalized(xd, yd);
            assert!((xu - x).abs() < 1e-6 && (yu - y).abs() < 1e-6);
        }
    }
}
