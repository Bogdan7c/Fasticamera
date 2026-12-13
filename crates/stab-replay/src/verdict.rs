//! Итог повтора и код выхода.
//!
//! Решение о коде для неполного входа: журнал с дырой во входе (потеряна пачка отсчётов гироскопа, потеряна
//! запись полосы, кадр без `stab_input`) — это не «алгоритм расходится с телефоном», а «по этому журналу
//! судить нельзя». Поэтому код `2` («журнал непригоден»), а не `1`: иначе поломка записи выглядела бы как
//! поломка стабилизатора. Если дыра есть, расхождения кадров всё равно перечислены в отчёте.

use serde::Serialize;

/// Итог по экземпляру или по всему журналу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Все сравнимые кадры совпали в допуске (код `0`).
    Match,
    /// Режим настройки: настройки изменены, «должно совпасть» не проверялось (код `0`).
    Tuned,
    /// Часть кадров или отчётов о подаче не совпала при полном входе (код `1`).
    Mismatch,
    /// Вход журнала неполон: судить о совпадении нельзя (код `2`).
    InputIncomplete,
    /// После прогрева не осталось ни одного сравнимого кадра: журнал слишком короткий (код `2`).
    NothingToCompare,
}

impl Verdict {
    /// Код выхода процесса.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Match | Self::Tuned => 0,
            Self::Mismatch => 1,
            Self::InputIncomplete | Self::NothingToCompare => 2,
        }
    }

    /// Чем больше, тем хуже: общий итог — худший из итогов экземпляров.
    fn badness(self) -> u8 {
        match self {
            Self::Match | Self::Tuned => 0,
            Self::Mismatch => 1,
            Self::InputIncomplete => 2,
            Self::NothingToCompare => 3,
        }
    }

    /// Худший из двух итогов.
    pub fn worst(self, other: Self) -> Self {
        if other.badness() > self.badness() { other } else { self }
    }

    /// Короткое русское название.
    pub fn label(self) -> &'static str {
        match self {
            Self::Match => "совпало в допуске",
            Self::Tuned => "режим настройки (совпадение не проверялось)",
            Self::Mismatch => "НЕ совпало",
            Self::InputIncomplete => "вход журнала неполон, судить нельзя",
            Self::NothingToCompare => "нет сравнимых кадров после прогрева",
        }
    }
}
