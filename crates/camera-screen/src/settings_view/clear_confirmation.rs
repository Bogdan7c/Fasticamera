//! Подтверждение очистки на странице `Debug`: двойное касание в самой строке (план `flight-recorder`, FR19, `sim-04`).
//!
//! Очистка необратима, а строка стоит рядом с тумблером, поэтому одно касание лишь «взводит» строку
//! («Clear Journals» → «Tap Again to Clear»), второе в пределах срока отправляет приложению намерение.
//! Строк очистки две — журналы и сцены, — а ожидать подтверждения может только одна: касание второй строки
//! перебивает первую, чтобы «Tap Again» не относилось к строке, которую человек уже не трогает.
//! Срок задаёт конфиг страницы (`SettingsPageConfig::clear_journals_confirm_ms`), а не код.
//! Готового образца подтверждения в `ui-kit` нет; ближайший — двойной тап удаления пресета (`DeleteConfirmation`).

use shell_contract::clock::MonotonicNanos;

use crate::time::{deadline_after, has_reached};

/// Что именно очищает строка страницы `Debug`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClearTarget {
    /// Закрытые журналы «чёрного ящика» (FR19).
    Journals,
    /// Записанные RAW-сцены (`sim-04`).
    Scenes,
}

/// Состояние подтверждения очистки. Это состояние экрана (куда пользователь дошёл), а не значение настройки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClearConfirmation {
    /// Обе строки в покое: первое касание любой только взведёт её.
    #[default]
    Idle,
    /// Первое касание было по строке `target`: второе по ней же до `deadline` подтвердит очистку.
    Armed {
        target: ClearTarget,
        deadline: MonotonicNanos,
    },
}

impl ClearConfirmation {
    /// Ждёт ли хоть одна строка подтверждающего касания.
    pub fn is_armed(self) -> bool {
        matches!(self, Self::Armed { .. })
    }

    /// Ждёт ли подтверждения именно строка `target` (страница показывает на ней «Tap Again to Clear»).
    pub fn is_armed_for(self, target: ClearTarget) -> bool {
        matches!(self, Self::Armed { target: armed, .. } if armed == target)
    }

    /// Взводит строку `target`: подтверждающее касание принимается ещё `window_ms` после `now`.
    /// Ранее взведённая другая строка при этом теряет взвод: ожидать может только одна.
    pub(crate) fn arm(&mut self, target: ClearTarget, now: MonotonicNanos, window_ms: u32) {
        *self = Self::Armed {
            target,
            deadline: deadline_after(now, window_ms),
        };
    }

    /// Снимает взвод (подтверждено, ушли со страницы, тронули другую строку).
    pub(crate) fn disarm(&mut self) {
        *self = Self::Idle;
    }

    /// Срок вышел — взвод снимается сам, чтобы забытое первое касание не превратилось в очистку через час.
    pub(crate) fn expire_if_due(&mut self, now: MonotonicNanos) {
        if let Self::Armed { deadline, .. } = *self
            && has_reached(now, deadline)
        {
            *self = Self::Idle;
        }
    }
}
