//! Страница `Debug`: тумблер журнала «чёрного ящика» и очистка журналов (план `flight-recorder`, FR16–FR19).
//!
//! Страница — последняя строка главной (после «Advanced»). Значение тумблера берётся из снимка настроек. Строка
//! очистки — действие, а не настройка: нажатие идёт через двойное касание ([`crate::settings_view::ClearJournalsConfirmation`]).

use ui_kit::list::RowAccessory;

use super::content::{GroupContent, PageContent, RowContent, RowIntent, ToggleTarget};
use super::pages::{PageInputs, group, switch_row};
use super::text::SettingsPageText;
use crate::settings_view::{ClearJournalsConfirmation, SettingsPage};

/// Строка входа на страницу `Debug` — отдельная группа без подписи, последняя на главной странице.
pub(super) fn entry_group(text: &SettingsPageText) -> GroupContent {
    GroupContent {
        caption: None,
        rows: vec![RowContent {
            label: text.debug.page_title.clone(),
            value: None,
            accessory: RowAccessory::Chevron,
            intent: RowIntent::Open(SettingsPage::Debug),
        }],
        footnote: None,
    }
}

/// Группы страницы `Debug`: тумблер журнала и строка очистки (в покое; взведённую строку показывает
/// [`show_clear_confirmation`]).
pub(super) fn debug_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let text = &inputs.config.text.debug;
    let recorder_on = inputs.settings.debug.flight_recorder.is_on();
    vec![
        group(
            &text.flight_recorder_group,
            vec![switch_row(
                &text.flight_recorder,
                recorder_on,
                ToggleTarget::FlightRecorder,
            )],
            Some(text.flight_recorder_footnote.clone()),
        ),
        group(
            &text.journals_group,
            vec![RowContent {
                label: text.clear_journals.clone(),
                value: None,
                accessory: RowAccessory::None,
                intent: RowIntent::ClearJournals,
            }],
            Some(text.clear_journals_footnote.clone()),
        ),
    ]
}

/// Подменяет подпись строки очистки на «Tap Again to Clear», пока ждём подтверждения.
///
/// Подтверждение — состояние экрана, а не снимок настроек, поэтому в [`PageInputs`] его нет (границу сборщика
/// страниц не расширяем ради одной строки): к уже собранной странице его добавляет `current_page`.
pub(super) fn show_clear_confirmation(
    content: &mut PageContent,
    confirmation: ClearJournalsConfirmation,
    text: &SettingsPageText,
) {
    if !confirmation.is_armed() {
        return;
    }
    let armed_row = content
        .groups
        .iter_mut()
        .flat_map(|group| group.rows.iter_mut())
        .find(|row| row.intent == RowIntent::ClearJournals);
    if let Some(row) = armed_row {
        row.label = text.debug.clear_journals_confirm.clone();
    }
}
