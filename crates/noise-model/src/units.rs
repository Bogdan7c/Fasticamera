//! Единицы модели шума: сигнал, усиление, дисперсия, позиция в квадрате 2×2.
//!
//! Отдельные типы вместо голых `f64`: перепутать «сигнал» с «усилением» или «дисперсию» с «σ» на месте
//! вызова нельзя.

/// Позиция отсчёта в квадрате 2×2 буфера, порядок строк: `0` — (чётный x, чётная y), `1` — (нечётный x,
/// чётная y), `2` — (чётный x, нечётная y), `3` — (нечётный x, нечётная y). Так же упорядочены
/// `SENSOR_BLACK_LEVEL_PATTERN` и четыре пары `SENSOR_NOISE_PROFILE`. Цвет позиции зависит от раскладки CFA
/// сенсора и этому модулю не нужен: профиль уже привязан к позициям.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct QuadPosition(u8);

impl QuadPosition {
    /// Количество позиций в квадрате.
    pub const COUNT: usize = 4;

    /// Позиция отсчёта по его координатам `(x, y)` в буфере: чётность `x` даёт столбец, чётность `y` — строку.
    pub const fn of_sample(x: u32, y: u32) -> Self {
        Self(((y % 2) * 2 + (x % 2)) as u8)
    }

    /// Индекс в массивах «по позициям квадрата» (`0..4`).
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Все четыре позиции по порядку.
    pub const fn all() -> [Self; Self::COUNT] {
        [Self(0), Self(1), Self(2), Self(3)]
    }
}

/// Нормированный сигнал отсчёта: значение после вычитания чёрного, делённое на «белый − чёрный».
/// Может быть отрицательным (шум чтения под чёрным) — см. модуль-док крейта. Всегда конечный.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct NormalizedSignal(f64);

/// Сигнал не конечен (NaN или бесконечность).
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("нормированный сигнал должен быть конечным числом, получено {value}")]
pub struct InvalidSignal {
    /// Отвергнутое значение.
    pub value: f64,
}

impl NormalizedSignal {
    /// Сигнал из конечного числа.
    pub fn new(value: f64) -> Result<Self, InvalidSignal> {
        if value.is_finite() {
            Ok(Self(value))
        } else {
            Err(InvalidSignal { value })
        }
    }

    /// Значение сигнала.
    pub const fn value(self) -> f64 {
        self.0
    }

    /// Сигнал, от которого считается дробовой шум: отрицательный сигнал даёт ноль (фотонов под чёрным нет).
    pub(crate) fn photon_signal(self) -> f64 {
        self.0.max(0.0)
    }
}

/// Усиление, применённое к отсчёту после съёмки: конечное и строго больше нуля.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct AppliedGain(f64);

/// Усиление не конечное или не положительное.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("усиление должно быть конечным и больше нуля, получено {value}")]
pub struct InvalidGain {
    /// Отвергнутое значение.
    pub value: f64,
}

impl AppliedGain {
    /// Единичное усиление: ничего не применено.
    pub const UNITY: Self = Self(1.0);

    /// Усиление из конечного положительного числа.
    pub fn new(value: f64) -> Result<Self, InvalidGain> {
        if value.is_finite() && value > 0.0 {
            Ok(Self(value))
        } else {
            Err(InvalidGain { value })
        }
    }

    /// Значение усиления.
    pub const fn value(self) -> f64 {
        self.0
    }
}

/// Дисперсия шума отсчёта в единицах нормированного сигнала в квадрате.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct NoiseVariance(f64);

impl NoiseVariance {
    /// Дисперсия из готового числа (результат модели; неотрицательность гарантирует модель).
    pub(crate) const fn from_value(value: f64) -> Self {
        Self(value)
    }

    /// Дисперсия `σ²`.
    pub const fn value(self) -> f64 {
        self.0
    }

    /// Стандартное отклонение `σ = sqrt(σ²)`.
    pub fn sigma(self) -> f64 {
        self.0.sqrt()
    }
}

/// Какое число пары `(S, O)` (или производная от неё величина) имеется в виду — для причин отказа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseField {
    /// Коэффициент `S` — дробовой (фотонный) шум.
    Shot,
    /// Коэффициент `O` — шум чтения.
    Read,
    /// Сумма `S + O`: дисперсия при белом `x = 1` (проверка правдоподобия «шум в целом»).
    VarianceAtWhite,
}

/// Эффективный коэффициент усреднения независимых однофазных отсчётов (`K_eff ≥ 1.0`).
///
/// При линейном объединении с нормированными весами `w_i` (`∑ w_i = 1`) дисперсия суммы
/// уменьшается в `K_eff = 1 / ∑ w_i²` раз: и дробовой шум `S`, и шум чтения `O` делятся на `K_eff`.
/// Для `1:1` (один отсчёт) `K_eff = 1.0`; для непересекающегося блока `2×2` `K_eff = 4.0`; для
/// билинейного/боксового фильтра на дробном шаге `K_eff` учитывает перекрытие весов.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct SampleAveragingFactor(f64);

/// Причина отказа при построении [`SampleAveragingFactor`].
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum InvalidAveragingFactor {
    /// Значение не конечное или меньше 1.0.
    #[error("коэффициент усреднения должен быть конечным и ≥ 1.0, получено {value}")]
    OutOfRange { value: f64 },
    /// Пустой список весов.
    #[error("для расчёта коэффициента усреднения нужен хотя бы один вес")]
    EmptyWeights,
    /// Вес не конечный или отрицательный.
    #[error("вес усреднения должен быть конечным и ≥ 0, получено {value}")]
    InvalidWeight { value: f64 },
    /// Сумма весов не положительна.
    #[error("сумма весов усреднения должна быть больше нуля, получено {sum}")]
    NonPositiveWeightSum { sum: f64 },
}

impl SampleAveragingFactor {
    /// Без усреднения (`1:1`, один исходный отсчёт на выходной).
    pub const UNITY: Self = Self(1.0);

    /// Создаёт коэффициент из готового числа (`≥ 1.0` и конечного).
    pub fn new(value: f64) -> Result<Self, InvalidAveragingFactor> {
        if value.is_finite() && value >= 1.0 {
            Ok(Self(value))
        } else {
            Err(InvalidAveragingFactor::OutOfRange { value })
        }
    }

    /// Вычисляет эффективное число усреднённых независимых отсчётов `K_eff = (∑ w_i)² / ∑ w_i²`
    /// по неотрицательным весам `weights`.
    pub fn from_normalized_weights(weights: &[f64]) -> Result<Self, InvalidAveragingFactor> {
        if weights.is_empty() {
            return Err(InvalidAveragingFactor::EmptyWeights);
        }
        let mut sum = 0.0_f64;
        let mut sum_sq = 0.0_f64;
        for &w in weights {
            if !w.is_finite() || w < 0.0 {
                return Err(InvalidAveragingFactor::InvalidWeight { value: w });
            }
            sum += w;
            sum_sq += w * w;
        }
        if !sum.is_finite() || sum <= 0.0 || !sum_sq.is_finite() || sum_sq <= 0.0 {
            return Err(InvalidAveragingFactor::NonPositiveWeightSum { sum });
        }
        // По Коши–Буняковскому `(∑ w)² / ∑ w² ≥ 1` всегда, `.max(1.0)` страхует от 1 ULP округления.
        let factor = ((sum * sum) / sum_sq).max(1.0);
        Self::new(factor)
    }

    /// Произведение двух независимых разделимых коэффициентов (например, `K_x · K_y`).
    pub fn combine(self, other: Self) -> Result<Self, InvalidAveragingFactor> {
        Self::new(self.0 * other.0)
    }

    /// Значение `K_eff ≥ 1.0`.
    pub const fn value(self) -> f64 {
        self.0
    }
}
