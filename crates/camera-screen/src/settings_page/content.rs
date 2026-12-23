//! Содержимое страницы настроек как данные: что за группы и строки, что показать и что отправить по нажатию.
//!
//! Чистая модель без сцены и рисования: строится из снимка настроек и конфига ([`super::build_page`]), а виджет
//! только раскладывает её на экране. Поэтому «что показывает страница» проверяется обычными тестами без GPU.

use settings_contract::{DebugLayer, SettingChange};
use ui_kit::list::{RowAccessory, SwitchState};

use super::slider::{SliderTarget, SliderValue};
use crate::settings_view::SettingsPage;

/// Переключатель в строке: какой пункт включает и выключает.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleTarget {
    MirrorFront,
    PreserveAspect,
    PreserveRaw,
    PreserveExposure,
    PreserveVideoFormat,
    PreserveVideoColor,
    PreserveVideoStabilization,
    Haptics,
    DenoiseHotPixels,
    DenoiseTemporal,
    DenoiseImageAlignment,
    DenoiseSpatial,
    VideoViewAssist,
    VideoMotionShutterCap,
    VideoAutoLowLightFps,
    VideoLockCamera,
    VideoRecordSound,
    VideoAudioLimiter,
    FlightRecorder,
    /// Тумблер «All Layers» журнала.
    DebugAllLayers,
    /// Тумблер одного слоя журнала.
    DebugLayer(DebugLayer),
    /// Тумблер «Full Warp Grid»: полная сетка искажения стабилизатора в журнале.
    DebugWarpGrid,
    /// Тумблер «RAW Scene»: кнопка записи в режиме ВИДЕО снимает сцену вместо видео.
    DebugRawScene,
    /// Тумблер «Reference Frames»: RAW-сцена сохраняет кадры-эталоны.
    DebugReferenceFrames,
    /// Тумблер «Pause Preview»: пока сцены раздаются, камера на паузе (FR106).
    DebugPausePreview,
}

impl ToggleTarget {
    /// Изменение настройки для нового положения переключателя.
    pub fn change_for(self, state: SwitchState) -> SettingChange {
        use settings_contract::{
            AutoLowLightFpsSetting, DenoiseLayerToggle, FlightRecorderSwitch, FrontMirror, Haptics,
            ImageAlignmentSetting, LayerSwitch, LockCameraSetting, MotionShutterCapSetting, PausePreviewSwitch,
            Preserve, RawSceneSwitch, ReferenceFramesSwitch, VideoQuickChoice, VideoRecordSoundSetting,
            WarpGridSetting,
        };
        use video_contract::{AudioLimiterToggle, ViewAssistMode};

        let on = state == SwitchState::On;
        let preserve = if on { Preserve::Keep } else { Preserve::Reset };
        let layer_switch = if on { LayerSwitch::On } else { LayerSwitch::Off };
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
            ToggleTarget::PreserveVideoFormat => SettingChange::PreserveVideoFormat(preserve),
            ToggleTarget::PreserveVideoColor => SettingChange::PreserveVideoColor(preserve),
            ToggleTarget::PreserveVideoStabilization => SettingChange::PreserveVideoStabilization(preserve),
            ToggleTarget::Haptics => SettingChange::Haptics(if on { Haptics::On } else { Haptics::Off }),
            ToggleTarget::DenoiseHotPixels => SettingChange::DenoiseHotPixels(layer),
            ToggleTarget::DenoiseTemporal => SettingChange::DenoiseTemporal(layer),
            ToggleTarget::DenoiseImageAlignment => SettingChange::DenoiseImageAlignment(if on {
                ImageAlignmentSetting::On
            } else {
                ImageAlignmentSetting::Off
            }),
            ToggleTarget::DenoiseSpatial => SettingChange::DenoiseSpatial(layer),
            // Строка `Settings → Video` меняет умолчание (решение 09.12.2026, пункт A), живое значение следует за ним.
            ToggleTarget::VideoViewAssist => SettingChange::VideoDefault(VideoQuickChoice::ViewAssist(if on {
                ViewAssistMode::Rec709Preview
            } else {
                ViewAssistMode::FlatLog
            })),
            ToggleTarget::VideoMotionShutterCap => SettingChange::VideoMotionShutterCap(if on {
                MotionShutterCapSetting::OnForActionAndHorizon
            } else {
                MotionShutterCapSetting::Off
            }),
            ToggleTarget::VideoAutoLowLightFps => SettingChange::VideoAutoLowLightFps(if on {
                AutoLowLightFpsSetting::On
            } else {
                AutoLowLightFpsSetting::Off
            }),
            ToggleTarget::VideoLockCamera => SettingChange::VideoLockCamera(if on {
                LockCameraSetting::On
            } else {
                LockCameraSetting::Off
            }),
            ToggleTarget::VideoRecordSound => SettingChange::VideoRecordSound(if on {
                VideoRecordSoundSetting::On
            } else {
                VideoRecordSoundSetting::Off
            }),
            ToggleTarget::VideoAudioLimiter => SettingChange::VideoAudioLimiter(if on {
                AudioLimiterToggle::On
            } else {
                AudioLimiterToggle::Off
            }),
            ToggleTarget::FlightRecorder => SettingChange::FlightRecorder(if on {
                FlightRecorderSwitch::On
            } else {
                FlightRecorderSwitch::Off
            }),
            ToggleTarget::DebugAllLayers => SettingChange::DebugAllLayers(layer_switch),
            ToggleTarget::DebugLayer(layer) => SettingChange::DebugLayer {
                layer,
                switch: layer_switch,
            },
            ToggleTarget::DebugWarpGrid => SettingChange::DebugWarpGrid(if on {
                WarpGridSetting::Full
            } else {
                WarpGridSetting::SummaryOnly
            }),
            ToggleTarget::DebugRawScene => {
                SettingChange::DebugRawScene(if on { RawSceneSwitch::On } else { RawSceneSwitch::Off })
            }
            ToggleTarget::DebugReferenceFrames => SettingChange::DebugReferenceFrames(if on {
                ReferenceFramesSwitch::On
            } else {
                ReferenceFramesSwitch::Off
            }),
            ToggleTarget::DebugPausePreview => SettingChange::DebugPausePreview(if on {
                PausePreviewSwitch::On
            } else {
                PausePreviewSwitch::Off
            }),
        }
    }
}

/// Какую папку пользователь выбирает через системный Android SAF-пикер.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SafPickerTarget {
    /// Произвольная папка через SAF (`StorageDestination::CustomSafFolder`).
    CustomFolder,
    /// Съёмный USB OTG накопитель (`StorageDestination::UsbOtgSaf`).
    UsbOtg,
}

/// Что делает строка по нажатию.
#[derive(Debug, Clone, PartialEq)]
pub enum RowIntent {
    /// Ничего (строка-уведомление или заблокированный пункт).
    Inert,
    /// Открыть подстраницу.
    Open(SettingsPage),
    /// Выбрать вариант: уйдёт владельцу настроек, на странице останется до нового снимка.
    Choose(SettingChange),
    /// Переключатель: новое положение берётся у строки в момент нажатия.
    Toggle(ToggleTarget),
    /// Встроенный ползунок (горизонтальное перетаскивание + тап по значению для ввода с клавиатуры).
    ///
    /// `confirmed` — значение из последнего снимка настроек: с ним виджет сверяет временное значение под пальцем
    /// (отправлять ли изменение, отпустить ли показ «до подтверждения»).
    Slider {
        target: SliderTarget,
        confirmed: SliderValue,
    },
    /// Открыть системный SAF-пикер каталога или USB OTG.
    RequestSafPicker(SafPickerTarget),
    /// Очистить журналы «чёрного ящика»: нажатие идёт через двойное касание (подтверждение — на экране).
    ClearJournals,
    /// Очистить RAW-сцены: тоже двойное касание, подтверждение держит экран (одно на обе строки очистки).
    ClearScenes,
    /// Тумблер «Share Scenes»: раздача RAW-сцен по сети. Это состояние экрана, а не настройка: положение
    /// берётся из `SettingsView::scene_sharing`, нажатие даёт `ScreenAction::SceneSharingTapped` (не `SettingChange`).
    SceneSharing,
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
    /// Совпадает ли раскладка с `other` (тексты, число и вид строк), с точностью до положений переключателей,
    /// галочек и живых значений встроенных слайдеров.
    /// Совпала — виджет обновляет аксессуары и слайдеры на месте без перестройки группы (не рвёт жест).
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
                        let same_value = matches!(x.intent, RowIntent::Slider { .. }) || x.value == y.value;
                        x.label == y.label
                            && same_value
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
