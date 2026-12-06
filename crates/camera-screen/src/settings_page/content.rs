//! Содержимое страницы настроек как данные: что за группы и строки, что показать и что отправить по нажатию.
//!
//! Чистая модель без сцены и рисования: строится из снимка настроек и конфига ([`super::build_page`]), а виджет
//! только раскладывает её на экране. Поэтому «что показывает страница» проверяется обычными тестами без GPU.

use settings_contract::SettingChange;
use ui_kit::list::{RowAccessory, SwitchState};

use crate::settings_view::SettingsPage;

/// Переключатель в строке: какой пункт включает и выключает.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleTarget {
    MirrorFront,
    PreserveAspect,
    PreserveRaw,
    PreserveExposure,
    Haptics,
    DenoiseHotPixels,
    DenoiseTemporal,
    DenoiseImageAlignment,
    DenoiseSpatial,
}

impl ToggleTarget {
    /// Изменение настройки для нового положения переключателя.
    pub fn change_for(self, state: SwitchState) -> SettingChange {
        use settings_contract::{DenoiseLayerToggle, FrontMirror, Haptics, ImageAlignmentSetting, Preserve};
        let on = state == SwitchState::On;
        let preserve = if on { Preserve::Keep } else { Preserve::Reset };
        let layer = if on {
            DenoiseLayerToggle::On
        } else {
            DenoiseLayerToggle::Off
        };
        match self {
            ToggleTarget::MirrorFront => SettingChange::MirrorFront(if on {
                FrontMirror::LikePreview
            } else {
                FrontMirror::AsSensor
            }),
            ToggleTarget::PreserveAspect => SettingChange::PreserveAspect(preserve),
            ToggleTarget::PreserveRaw => SettingChange::PreserveRaw(preserve),
            ToggleTarget::PreserveExposure => SettingChange::PreserveExposure(preserve),
            ToggleTarget::Haptics => SettingChange::Haptics(if on { Haptics::On } else { Haptics::Off }),
            ToggleTarget::DenoiseHotPixels => SettingChange::DenoiseHotPixels(layer),
            ToggleTarget::DenoiseTemporal => SettingChange::DenoiseTemporal(layer),
            ToggleTarget::DenoiseImageAlignment => SettingChange::DenoiseImageAlignment(if on {
                ImageAlignmentSetting::On
            } else {
                ImageAlignmentSetting::Off
            }),
            ToggleTarget::DenoiseSpatial => SettingChange::DenoiseSpatial(layer),
        }
    }
}

/// Что делает строка по нажатию.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowIntent {
    /// Ничего (строка-уведомление).
    Inert,
    /// Открыть подстраницу.
    Open(SettingsPage),
    /// Выбрать вариант: уйдёт владельцу настроек, на странице останется до нового снимка.
    Choose(SettingChange),
    /// Переключатель: новое положение берётся у строки в момент нажатия.
    Toggle(ToggleTarget),
}

/// Строка страницы.
#[derive(Debug, Clone, PartialEq)]
pub struct RowContent {
    pub label: String,
    pub value: Option<String>,
    pub accessory: RowAccessory,
    pub intent: RowIntent,
}

/// Группа строк.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupContent {
    pub caption: Option<String>,
    pub rows: Vec<RowContent>,
    pub footnote: Option<String>,
}

/// Страница целиком.
#[derive(Debug, Clone, PartialEq)]
pub struct PageContent {
    pub page: SettingsPage,
    /// Заголовок шапки.
    pub title: String,
    /// Подпись «назад» (имя страницы выше или «Camera»).
    pub back_label: String,
    pub groups: Vec<GroupContent>,
}

impl PageContent {
    /// Совпадает ли раскладка с `other` (тексты, число и вид строк), с точностью до положений переключателей и галочек.
    /// Совпала — виджет только подтверждает аксессуары (переключатель анимируется), иначе строит группы заново.
    pub fn same_layout_as(&self, other: &Self) -> bool {
        self.page == other.page
            && self.title == other.title
            && self.back_label == other.back_label
            && self.groups.len() == other.groups.len()
            && self.groups.iter().zip(&other.groups).all(|(a, b)| {
                a.caption == b.caption
                    && a.footnote == b.footnote
                    && a.rows.len() == b.rows.len()
                    && a.rows.iter().zip(&b.rows).all(|(x, y)| {
                        x.label == y.label
                            && x.value == y.value
                            && x.intent_kind() == y.intent_kind()
                            && std::mem::discriminant(&x.accessory) == std::mem::discriminant(&y.accessory)
                    })
            })
    }
}

impl RowContent {
    /// Вид намерения без значения внутри: его смена перестраивает группу, смена положения переключателя — нет.
    fn intent_kind(&self) -> std::mem::Discriminant<RowIntent> {
        std::mem::discriminant(&self.intent)
    }
}
