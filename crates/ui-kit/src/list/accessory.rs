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
}

impl RowAccessory {
    /// Один и тот же вид аксессуара (без учёта состояния).
    pub(super) fn same_kind(self, other: RowAccessory) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}
