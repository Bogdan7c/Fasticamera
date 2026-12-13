//! Частота замера нашей автоматики на странице «Advanced» (план `flight-recorder`, FR39): строка со значением и
//! подстраница выбора «Every frame … Every 15 frames».
//!
//! Строка стоит отдельной группой сразу под владельцем замера («Metering»): владелец вступает в силу со следующего
//! запуска, частота — сразу, и общая подсказка «при следующем запуске» под одной группой соврала бы про вторую
//! строку. Варианты берутся из конфига страницы (`metering_period_choices`), тексты — из текста страницы.

use settings_contract::{MeteringOwner, MeteringPeriod, SettingChange, SettingItem};

use super::choices::footnote_of;
use super::content::{GroupContent, RowContent, RowIntent};
use super::labels;
use super::pages::{PageInputs, check_of, choice_row};

/// Группа «частота замера» на странице «Advanced»: одна строка, ведущая на подстраницу выбора.
///
/// Строка видна только при выбранном нашем замере: при замере телефона наша статистика кадра не считается и частота
/// ничего не меняла бы (решения 351/359 — переключателей без поведения нет). Видимость следует ВЫБРАННОЙ настройке
/// «Metering», а не фактическому владельцу до перезапуска: так же `LowLightIsoThreshold` следует выбору приоритета.
pub(super) fn advanced_group(inputs: &PageInputs<'_>) -> Option<GroupContent> {
    if inputs.settings.advanced.metering != MeteringOwner::Ours {
        return None;
    }
    let text = &inputs.config.text;
    Some(GroupContent {
        caption: None,
        rows: vec![choice_row(
            SettingItem::MeteringPeriod,
            &text.items.metering_period,
            labels::metering_period_name(&text.values, inputs.settings.advanced.metering_period),
        )],
        footnote: None,
    })
}

/// Подстраница выбора: варианты из конфига; текущее значение, которого в списке нет (файл или конфиг менялись),
/// добавляется на своё место, чтобы выбранное не пропало с экрана.
pub(super) fn choice_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let text = &inputs.config.text;
    let current = inputs.settings.advanced.metering_period;
    let mut options = inputs.config.metering_periods();
    if !options.contains(&current) {
        options.push(current);
    }
    options.sort();
    let rows = options
        .into_iter()
        .map(|period: MeteringPeriod| RowContent {
            label: labels::metering_period_name(&text.values, period),
            value: None,
            accessory: check_of(period == current),
            intent: RowIntent::Choose(SettingChange::MeteringPeriod(period)),
        })
        .collect();
    vec![GroupContent {
        caption: None,
        rows,
        footnote: Some(footnote_of(
            inputs,
            SettingItem::MeteringPeriod,
            &text.footnotes.metering_period,
        )),
    }]
}
