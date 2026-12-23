//! Страница `Debug`: тумблер журнала «чёрного ящика», тумблер записи RAW-сцены, слои, сетка зон сводки и очистка
//! журналов и сцен (план `flight-recorder`, FR12, FR16–FR19, FR21, FR70).
//!
//! Страница — последняя строка главной (после «Advanced»). Значения берутся из снимка настроек. Порядок групп:
//! журнал → «RAW Scene» → «Scene Sharing» (состояние экрана, не настройка) → «Pause Preview» → слои («All Layers» и по строке на слой) → полная сетка искажения (тумблер «Full Warp
//! Grid») → сетка зон → очистка журналов → очистка сцен. Строки очистки — действия, а не настройки: нажатие идёт
//! через двойное касание ([`crate::settings_view::ClearConfirmation`]), общее для обеих строк.
//!
//! Пока «All Layers» включён, строки слоёв показывают «включено» и не нажимаются (`RowIntent::Inert`): готового
//! «серого» вида строки в `ui-kit` нет, а новый вид ради одной страницы не заводим. Причину объясняет сноска.

use settings_contract::{DebugLayer, SettingItem, SummaryGridSetting};
use ui_kit::list::RowAccessory;

use super::content::{GroupContent, PageContent, RowContent, RowIntent, ToggleTarget};
use super::debug_scene_sharing::scene_sharing_group;
use super::debug_text::DebugSettingsText;
use super::pages::{PageInputs, check_of, choice_row, group, switch_row};
use super::text::SettingsPageText;
use crate::settings_view::{ClearConfirmation, ClearTarget, SceneSharing, SettingsPage};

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

/// Группы страницы `Debug`: тумблеры журнала и сцены, слои, сетки и строки очистки (в покое; взведённую строку
/// показывает [`show_clear_confirmation`]).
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
            &text.raw_scene_group,
            vec![
                switch_row(
                    &text.raw_scene,
                    inputs.settings.debug.raw_scene.is_on(),
                    ToggleTarget::DebugRawScene,
                ),
                switch_row(
                    &text.reference_frames,
                    inputs.settings.debug.reference_frames.is_on(),
                    ToggleTarget::DebugReferenceFrames,
                ),
            ],
            Some(text.raw_scene_footnote.clone()),
        ),
        // Раздача сцен — состояние экрана: здесь группа «выключено», живую подставляет `current_page`.
        scene_sharing_group(&SceneSharing::default(), text),
        // Строка СРАЗУ под раздачей: отдельная группа со своей сноской, чтобы строка «Address» и сноска раздачи не
        // разрывали её связь с тумблером раздачи (сноска у группы одна).
        group(
            &text.pause_preview_group,
            vec![switch_row(
                &text.pause_preview,
                inputs.settings.debug.pause_preview.is_on(),
                ToggleTarget::DebugPausePreview,
            )],
            Some(text.pause_preview_footnote.clone()),
        ),
        layers_group(inputs),
        group(
            &text.warp_grid_group,
            vec![switch_row(
                &text.warp_grid,
                inputs.settings.debug.warp_grid.is_full(),
                ToggleTarget::DebugWarpGrid,
            )],
            Some(text.warp_grid_footnote.clone()),
        ),
        group(
            &text.summary_grid_group,
            vec![choice_row(
                SettingItem::DebugSummaryGrid,
                &text.summary_grid,
                grid_name(text, inputs.settings.debug.summary_grid),
            )],
            Some(text.summary_grid_footnote.clone()),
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
        group(
            &text.scenes_group,
            vec![RowContent {
                label: text.clear_scenes.clone(),
                value: None,
                accessory: RowAccessory::None,
                intent: RowIntent::ClearScenes,
            }],
            Some(text.clear_scenes_footnote.clone()),
        ),
    ]
}

/// Подменяет подпись взведённой строки очистки на «Tap Again to Clear», пока ждём подтверждения. Другая строка
/// очистки остаётся в покое: взведена может быть только одна ([`ClearConfirmation`]).
///
/// Подтверждение — состояние экрана, а не снимок настроек, поэтому в [`PageInputs`] его нет (границу сборщика
/// страниц не расширяем ради одной строки): к уже собранной странице его добавляет `current_page`.
pub(super) fn show_clear_confirmation(
    content: &mut PageContent,
    confirmation: ClearConfirmation,
    text: &SettingsPageText,
) {
    let armed_intent = match confirmation {
        ClearConfirmation::Idle => return,
        ClearConfirmation::Armed { target, .. } => match target {
            ClearTarget::Journals => RowIntent::ClearJournals,
            ClearTarget::Scenes => RowIntent::ClearScenes,
        },
    };
    let armed_row = content
        .groups
        .iter_mut()
        .flat_map(|group| group.rows.iter_mut())
        .find(|row| row.intent == armed_intent);
    if let Some(row) = armed_row {
        row.label = text.debug.clear_confirm.clone();
    }
}

/// Название слоя на странице. Явный `match` без `_`: новый слой без названия не соберётся.
fn layer_name(text: &DebugSettingsText, layer: DebugLayer) -> &str {
    match layer {
        DebugLayer::ProcessingZoom => &text.layer_processing_zoom,
        DebugLayer::SpeedEncoder => &text.layer_speed_encoder,
        DebugLayer::Stabilization => &text.layer_stabilization,
        DebugLayer::Denoise => &text.layer_denoise,
        DebugLayer::Exposure => &text.layer_exposure,
        DebugLayer::WhiteBalance => &text.layer_white_balance,
        DebugLayer::Focus => &text.layer_focus,
    }
}

/// Значение сетки текстом: «4×4».
fn grid_name(text: &DebugSettingsText, grid: SummaryGridSetting) -> String {
    let side = grid.side();
    format!("{side}{}{side}", text.summary_grid_separator)
}

/// Группа слоёв: «All Layers» и по строке на слой (порядок — [`DebugLayer::ALL`]).
///
/// При включённом «All Layers» слои показываются включёнными и не нажимаются. Выбор `chosen` при этом хранится
/// как был: после выключения «All» строки вернутся к нему.
fn layers_group(inputs: &PageInputs<'_>) -> GroupContent {
    let text = &inputs.config.text.debug;
    let selection = inputs.settings.debug.layers;
    let all_on = selection.all_layers.is_on();
    let mut rows = vec![switch_row(&text.all_layers, all_on, ToggleTarget::DebugAllLayers)];
    for layer in DebugLayer::ALL {
        let mut row = switch_row(
            layer_name(text, layer),
            selection.includes(layer),
            ToggleTarget::DebugLayer(layer),
        );
        if all_on {
            row.intent = RowIntent::Inert;
        }
        rows.push(row);
    }
    let footnote = if all_on {
        &text.layers_footnote_all_on
    } else {
        &text.layers_footnote
    };
    group(&text.layers_group, rows, Some(footnote.clone()))
}

/// Подстраница сетки зон: варианты из конфига; текущее значение, которого в списке нет (файл или конфиг менялись),
/// добавляется на своё место, чтобы выбранное не пропало с экрана.
pub(super) fn summary_grid_groups(inputs: &PageInputs<'_>) -> Vec<GroupContent> {
    let text = &inputs.config.text.debug;
    let current = inputs.settings.debug.summary_grid;
    let mut options = inputs.config.summary_grids();
    if !options.contains(&current) {
        options.push(current);
    }
    options.sort();
    let rows = options
        .into_iter()
        .map(|grid| RowContent {
            label: grid_name(text, grid),
            value: None,
            accessory: check_of(grid == current),
            intent: RowIntent::Choose(settings_contract::SettingChange::DebugSummaryGrid(grid)),
        })
        .collect();
    vec![GroupContent {
        caption: None,
        rows,
        footnote: Some(text.summary_grid_footnote.clone()),
    }]
}
