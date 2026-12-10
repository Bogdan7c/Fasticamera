//! Доступность вариантов в ряду нижней карточки: неактивный вариант и подпись «почему».
//!
//! Решает не карточка, а владелец правила: экран спрашивает у настроек
//! (`SettingsView::live_stabilization_availability`), а здесь только переводит ответ в вид варианта. Сейчас
//! недоступным бывает один вариант: `Horizon` в `4K` на `50/60 к/с` (решение 10.12.2026) — карточка STAB рисует его
//! приглушённым, не ловит по нему касания и подписывает причину под рядом.
//!
//! # Инвариант
//! Доступность вариантов считается от ЖИВОГО состояния на каждом кадре, пока карточка открыта (не только при
//! открытии): снимок настроек может прийти и под открытой карточкой.

use video_contract::StabilizationUnavailable;

use super::tool_card_content::OptionEntry;
use crate::state::ScreenState;
use crate::tools::{ToolId, ToolOption};
use crate::video::stabilization_unavailable_caption;

/// Можно ли выбрать вариант прямо сейчас.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptionAvailability {
    /// Вариант выбирается обычным тапом.
    Selectable,
    /// Вариант неактивен по этой причине: рисуется приглушённым, касания не ловит.
    Unavailable(StabilizationUnavailable),
}

impl OptionAvailability {
    /// Вариант можно выбрать.
    pub(crate) const fn is_selectable(self) -> bool {
        matches!(self, Self::Selectable)
    }
}

/// Зависит ли доступность вариантов этого инструмента от состояния (пересчитывается на каждом кадре).
pub(crate) const fn has_state_dependent_availability(tool: ToolId) -> bool {
    matches!(tool, ToolId::Stabilization)
}

/// Доступность варианта `option` по текущему состоянию экрана.
pub(crate) fn availability_of(state: &ScreenState, option: ToolOption) -> OptionAvailability {
    match option {
        ToolOption::Stabilization(mode) => state
            .settings_view()
            .live_stabilization_availability(mode)
            .unavailable_reason()
            .map_or(OptionAvailability::Selectable, OptionAvailability::Unavailable),
        _ => OptionAvailability::Selectable,
    }
}

/// Проставляет в вариантах их доступность по текущему состоянию.
pub(crate) fn with_availability(state: &ScreenState, mut entries: Vec<OptionEntry>) -> Vec<OptionEntry> {
    for entry in &mut entries {
        entry.availability = availability_of(state, entry.option);
    }
    entries
}

/// Подпись для ряда: причина первого неактивного варианта; `None` — все варианты доступны.
pub(crate) fn caption_for(entries: &[OptionEntry]) -> Option<&'static str> {
    entries.iter().find_map(|entry| match entry.availability {
        OptionAvailability::Selectable => None,
        OptionAvailability::Unavailable(reason) => Some(stabilization_unavailable_caption(reason)),
    })
}
