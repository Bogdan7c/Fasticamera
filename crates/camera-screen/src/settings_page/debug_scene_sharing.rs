//! Группа «Scene Sharing» страницы `Debug`: тумблер «Share Scenes», строка «Address» и сноска по состоянию
//! (план `flight-recorder`, `sim-04b`).
//!
//! Раздача — состояние экрана, а не настройка, поэтому в [`super::PageInputs`] её нет (границу сборщика страниц не
//! расширяем ради одной группы). Порядок такой же, как у подтверждения очистки: сборщик страницы всегда кладёт
//! группу в виде «выключено» ([`scene_sharing_group`] от умолчания), а [`show_scene_sharing`] заменяет её живой —
//! по состоянию экрана. Группа строится ОДНОЙ функцией, второго пути построения нет.

use ui_kit::list::RowAccessory;

use super::content::{GroupContent, PageContent, RowContent, RowIntent};
use super::debug_text::DebugSettingsText;
use super::pages::{group, switch_state};
use super::text::SettingsPageText;
use crate::settings_view::{SceneSharing, SceneSharingView};

/// Группа раздачи сцен для состояния `sharing`.
///
/// Строка «Address» есть только при [`SceneSharingView::Ready`]: адрес без работающей службы вводил бы в
/// заблуждение. Сноска всегда говорит о текущем состоянии.
pub(super) fn scene_sharing_group(sharing: &SceneSharing, text: &DebugSettingsText) -> GroupContent {
    let view = sharing.view();
    let mut rows = vec![RowContent {
        label: text.scene_sharing.clone(),
        value: None,
        accessory: RowAccessory::Switch(switch_state(sharing.switch().is_on())),
        intent: RowIntent::SceneSharing,
    }];
    if let SceneSharingView::Ready { address } = view {
        rows.push(RowContent {
            label: text.scene_sharing_address.clone(),
            value: Some(address.to_owned()),
            accessory: RowAccessory::None,
            intent: RowIntent::Inert,
        });
    }
    group(
        &text.scene_sharing_group,
        rows,
        Some(footnote_of(view, text).to_owned()),
    )
}

/// Сноска под тумблером. Явный `match` без `_`: новое состояние без текста не соберётся.
fn footnote_of<'a>(view: SceneSharingView<'_>, text: &'a DebugSettingsText) -> &'a str {
    match view {
        SceneSharingView::Off => &text.scene_sharing_off_footnote,
        SceneSharingView::Starting => &text.scene_sharing_starting_footnote,
        SceneSharingView::Ready { .. } => &text.scene_sharing_ready_footnote,
        SceneSharingView::NoNetwork => &text.scene_sharing_no_network_footnote,
        SceneSharingView::Failed => &text.scene_sharing_failed_footnote,
    }
}

/// Накладывает живое состояние раздачи на собранную страницу: заменяет группу тумблера. Страницы без такой группы
/// (не `Debug`) остаются как были.
pub(super) fn show_scene_sharing(content: &mut PageContent, sharing: &SceneSharing, text: &SettingsPageText) {
    let slot = content
        .groups
        .iter_mut()
        .find(|group| group.rows.iter().any(|row| row.intent == RowIntent::SceneSharing));
    if let Some(slot) = slot {
        *slot = scene_sharing_group(sharing, &text.debug);
    }
}
