//! Три слота таймера съёмки: «короткий < средний < длинный».

use serde::{Deserialize, Serialize};

/// Допустимые секунды таймера: ряд, привычный по штатным камерам.
pub const ALLOWED_TIMER_SECONDS: [u8; 7] = [2, 3, 5, 10, 15, 20, 30];

/// Одно допустимое число секунд из [`ALLOWED_TIMER_SECONDS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct TimerSeconds(u8);

/// Секунды вне ряда допустимых.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("таймер {value} с не входит в допустимого ряда {ALLOWED_TIMER_SECONDS:?}")]
pub struct TimerSecondsError {
    /// Что пришло.
    pub value: u8,
}

impl TimerSeconds {
    /// Число секунд.
    pub const fn seconds(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for TimerSeconds {
    type Error = TimerSecondsError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if ALLOWED_TIMER_SECONDS.contains(&value) {
            Ok(Self(value))
        } else {
            Err(TimerSecondsError { value })
        }
    }
}

impl From<TimerSeconds> for u8 {
    fn from(seconds: TimerSeconds) -> Self {
        seconds.0
    }
}

/// Слоты таймера, как их выбирает человек: ещё БЕЗ проверки порядка. Экран и файл
/// собирают черновик, а [`TimerSlots::try_from`] проверяет инвариант.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimerSlotsDraft {
    /// Короткий слот.
    pub short: TimerSeconds,
    /// Средний слот.
    pub medium: TimerSeconds,
    /// Длинный слот.
    pub long: TimerSeconds,
}

/// Слоты не возрастают.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("слоты таймера должны строго возрастать: {} < {} < {}", .0.short.seconds(), .0.medium.seconds(), .0.long.seconds())]
pub struct TimerSlotsError(pub TimerSlotsDraft);

/// Слоты таймера с инвариантом `short < medium < long` (решение 346). Таймер при запуске
/// всегда сбрасывается (решение 348), но сами слоты — настройка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TimerSlotsDraft", into = "TimerSlotsDraft")]
pub struct TimerSlots {
    short: TimerSeconds,
    medium: TimerSeconds,
    long: TimerSeconds,
}

impl TimerSlots {
    /// Короткий слот.
    pub const fn short(self) -> TimerSeconds {
        self.short
    }

    /// Средний слот.
    pub const fn medium(self) -> TimerSeconds {
        self.medium
    }

    /// Длинный слот.
    pub const fn long(self) -> TimerSeconds {
        self.long
    }
}

impl Default for TimerSlots {
    /// 3 / 5 / 10 секунд.
    fn default() -> Self {
        Self {
            short: TimerSeconds(3),
            medium: TimerSeconds(5),
            long: TimerSeconds(10),
        }
    }
}

impl TryFrom<TimerSlotsDraft> for TimerSlots {
    type Error = TimerSlotsError;

    fn try_from(draft: TimerSlotsDraft) -> Result<Self, Self::Error> {
        if draft.short < draft.medium && draft.medium < draft.long {
            Ok(Self {
                short: draft.short,
                medium: draft.medium,
                long: draft.long,
            })
        } else {
            Err(TimerSlotsError(draft))
        }
    }
}

impl From<TimerSlots> for TimerSlotsDraft {
    fn from(slots: TimerSlots) -> Self {
        Self {
            short: slots.short,
            medium: slots.medium,
            long: slots.long,
        }
    }
}
