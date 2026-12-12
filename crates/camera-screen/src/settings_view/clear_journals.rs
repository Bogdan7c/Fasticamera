//! Подтверждение очистки журналов «чёрного ящика»: двойное касание в самой строке (план `flight-recorder`, FR19).
//!
//! Очистка необратима, а строка стоит рядом с тумблером, поэтому одно касание лишь «взводит» строку
//! («Clear Journals» → «Tap Again to Clear»), второе в пределах срока отправляет приложению намерение.
//! Срок задаёт конфиг страницы (`SettingsPageConfig::clear_journals_confirm_ms`), а не код.
//! Готового образца подтверждения в `ui-kit` нет; ближайший — двойной тап удаления пресета (`DeleteConfirmation`).

use shell_contract::clock::MonotonicNanos;

use crate::time::{deadline_after, has_reached};

/// Состояние подтверждения очистки. Это состояние экрана (куда пользователь дошёл), а не значение настройки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClearJournalsConfirmation {
    /// Строка в покое: первое касание только взведёт её.
    #[default]
    Idle,
    /// Первое касание было: второе до `deadline` подтвердит очистку.
    Armed { deadline: MonotonicNanos },
}

impl ClearJournalsConfirmation {
    /// Ждёт ли строка подтверждающего касания (страница показывает «Tap Again to Clear»).
    pub fn is_armed(self) -> bool {
        matches!(self, Self::Armed { .. })
    }

    /// Взводит строку: подтверждающее касание принимается ещё `window_ms` после `now`.
    pub(crate) fn arm(&mut self, now: MonotonicNanos, window_ms: u32) {
        *self = Self::Armed {
            deadline: deadline_after(now, window_ms),
        };
    }

    /// Снимает взвод (подтверждено, ушли со страницы, тронули другую строку).
    pub(crate) fn disarm(&mut self) {
        *self = Self::Idle;
    }

    /// Срок вышел — взвод снимается сам, чтобы забытое первое касание не превратилось в очистку через час.
    pub(crate) fn expire_if_due(&mut self, now: MonotonicNanos) {
        if let Self::Armed { deadline } = *self
            && has_reached(now, deadline)
        {
            *self = Self::Idle;
        }
    }
}
