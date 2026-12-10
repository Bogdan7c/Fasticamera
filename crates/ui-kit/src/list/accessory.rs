//! Что стоит справа в строке и в каком оно состоянии. Состояния — перечисления, а не `bool` (читается на месте вызова).

/// Состояние переключателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchState {
    Off,
    On,
}

impl SwitchState {
    /// Противоположное состояние.
    pub fn toggled(self) -> Self {
        match self {
            SwitchState::Off => SwitchState::On,
            SwitchState::On => SwitchState::Off,
        }
    }

    /// Положение ползунка в покое: 0 — левый край, 1 — правый.
    pub(super) fn knob_target(self) -> f64 {
        match self {
            SwitchState::Off => 0.0,
            SwitchState::On => 1.0,
        }
    }
}

/// Галочка выбранного варианта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckState {
    /// Не выбран: галочки нет, место под неё остаётся.
    Unchecked,
    /// Выбран: галочка акцентным цветом.
    Checked,
}

/// Состояние горизонтального ползунка прямо внутри строки списка (`0..=1000` тысячных шкалы).
///
/// Хранится в тысячных долях (`u16`), чтобы [`RowAccessory`] оставался `Copy + Eq + Hash` без потерь
/// точности для целых шагов настроек и без ветвлений NaN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SliderState {
    fraction_milli: u16,
}

impl SliderState {
    /// Создаёт состояние ползунка из нормированной доли `0.0..=1.0` (неконечные значения → `0.0`).
    pub fn from_fraction(fraction: f32) -> Self {
        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            fraction_milli: (clamped * 1000.0).round() as u16,
        }
    }

    /// Нормированная доля `0.0..=1.0`.
    pub fn fraction(self) -> f32 {
        f32::from(self.fraction_milli) / 1000.0
    }
}

/// Аксессуар строки (то, что стоит справа).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowAccessory {
    /// Ничего: строка только показывает значение.
    None,
    /// «›»: строка ведёт на подстраницу.
    Chevron,
    /// Переключатель «пилюля»: тап по любому месту строки переключает.
    Switch(SwitchState),
    /// Галочка: строка — вариант выбора.
    Check(CheckState),
    /// Горизонтальный ползунок внутри строки (перетаскивание + тап по значению для ввода с клавиатуры).
    Slider(SliderState),
}

impl RowAccessory {
    /// Один и тот же вид аксессуара (без учёта состояния).
    pub(super) fn same_kind(self, other: RowAccessory) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}
