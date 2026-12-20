//! «Мозг» экрана камеры (сессия 12): состояние, действия, эффекты-намерения и чистый редьюсер.
//!
//! Без UI-дерева и рисования (их строит следующий пакет поверх этого crate-а): здесь только то,
//! что решает, **что** на экране и **что** делать камере. Экран ничего не вызывает сам —
//! `fasticamera-app` исполняет [`Effect`] и присылает [`ScreenAction`].
//!
//! # Владельцы
//! * [`ScreenState`] — единственный владелец состояния экрана; меняется только через [`reduce`].
//! * [`ScreenLayout`] — единственный владелец геометрии кадра (решение 93): маска, перевод
//!   «тап ↔ сенсор» и команда рендеру [`FramingIntent`] берут прямоугольник отсюда.
//! * Факты камеры приходят нейтральным [`CameraFacts`]; зависимости от `camera-core` нет.
//!
//! # Карта модулей
//! * [`mode_behaviour`] — поведение режима как данные (затвор, громкость, раскладка, видоискатель, калибровка);
//!   [`calibration`] — раздел калибровки (выбор экрана и геометрия зон); [`look_view`] — факты о виде и плашка проблемы.
//! * [`settings`], [`tools`], [`modes`] — настройки съёмки, инструменты как данные (М3), реестр режимов (М1).
//! * [`shutter`] — машина состояний затвора (М2), запрос снимка; `saving` — набор снимков, ждущих сохранения.
//! * [`focus`], [`exposure`], [`level`], [`orientation`] — фокус и блокировка, EV, уровень, поворот значков.
//! * [`level_horizon`] — индикатор уровня «VIDEO + Horizon»: факты стабилизатора и дебаунс «упёрлись в предел».
//! * [`layout`], [`viewfinder_map`] — раскладка и перевод экран ↔ сенсор.
//! * [`zoom`], [`zoom_config`], [`zoom_labels`] — зум (сессия 13): владелец значения, числа, правило подписей.
//! * [`settings_view`] — снимок настроек приложения, маршрут страницы, пожелание о паузе камеры (решения 346–357);
//!   [`settings_page`] — тексты (данные) и чистая модель страницы настроек; виджет страницы — `widget::settings_page`.
//! * [`action`], [`effect`], [`outcome`], `reduce` — вход, выход и итог.
//! * [`screen`] — фасад [`CameraScreen`] (сцена `ui-core`, виджеты на элементах `ui-kit`, кадр `DrawList`);
//!   `widget` — по модулю на каждый виджет; [`widgets_config`] — числа их раскладки.

pub mod action;
pub mod calibration;
mod camera_activity;
pub mod config;
pub mod debug_badge_layout;
pub mod display_roll;
pub mod effect;
pub mod exposure;
pub mod facts;
pub mod focus;
pub mod layout;
pub mod level;
pub mod level_horizon;
pub mod look_view;
pub mod manual_exposure_display;
pub mod manual_exposure_facts;
pub mod manual_exposure_layout;
pub mod manual_exposure_scale;
pub mod mode_behaviour;
pub mod modes;
pub mod orientation;
pub mod outcome;
pub mod pip;
mod raw_scene_state;
mod reduce;
mod saving;
pub mod screen;
pub mod settings;
pub mod settings_page;
pub mod settings_view;
pub mod shutter;
mod state;
pub mod thumbnail;
mod time;
pub mod tools;
pub mod video;
pub mod viewfinder_map;
pub mod white;
pub mod white_button_layout;
pub mod white_config;
pub mod white_display;
pub mod white_facts;
pub mod white_layout;
pub mod white_row;
mod widget;
pub mod widgets_config;
pub mod zoom;
pub mod zoom_config;
pub mod zoom_labels;

pub use action::{KeyPhase, ScreenAction};
pub use calibration::{
    CalibrationConfig, CalibrationConfigError, CalibrationLayout, CalibrationLayoutConfig,
    CalibrationLayoutConfigError, CalibrationLayoutError, CalibrationState, CalibrationZones, CapsuleLine,
    CleanViewState, ControlViewKind, DeleteConfirmation, KnobsSide, Naming, OrientationLayoutConfig, PendingText,
    SectionCard, TextFlow, WheelPadPlacement, ZoneShape,
};
pub use config::{ScreenConfig, ScreenConfigError, ToolsConfig};
pub use display_roll::DisplayRoll;
pub use effect::{
    DualCamRenderIntent, Effect, ScreenCameraIntent, VideoCommandOrigin, VideoRecordingKind, VideoScreenIntent,
};
pub use facts::{
    ActiveLens, CameraFacts, CameraPresence, FlashAvailability, FocusPhase, LensFacts, LensSwitch, LensSwitchFailure,
    UnavailableReason,
};
pub use layout::{FramingIntent, LayoutConfig, LayoutError, NormalizedScreenRect, ScreenLayout};
pub use level_horizon::{
    HorizonLevelConfig, HorizonLevelConfigError, HorizonLevelReading, HorizonLevelStatus, HorizonLevelTracker,
    HorizonLeveling, HorizonReferenceState, VideoHorizonFacts,
};
pub use look_view::{LookView, ProblemBanner, ProblemKind};
pub use manual_exposure_facts::{ManualExposureFacts, ManualExposureMode, ManualExposureRanges, ManualExposureSupport};
pub use manual_exposure_layout::{ManualExposureCardLayout, ManualExposureLayoutError};
pub use mode_behaviour::{
    CalibrationAvailability, CalibrationSurface, ExposureTrackingHold, LayoutPolicy, ModeBehaviour, ShutterPresence,
    ShutterRole, ViewfinderPlacement, VolumeKeyRole, WhiteControls, WhiteTrackingHold,
};
pub use outcome::{ActionOutcome, NoChangeReason, Rejection, RejectionCounters};
pub use pip::DualCamPipState;
pub use reduce::{ScreenTransition, reduce};
pub use screen::{
    CalibrationTouchTargets, CameraScreen, GestureCounters, ManualExposureCardTargets, ManualExposureTouchTargets,
    ScreenBuildError, ScreenDiagnostics, ScreenTouch, WhiteCardTargets, WhiteTouchTargets,
};
pub use settings_page::{
    ClampEdge, DebugSettingsText, HeifQualityRow, KeyboardEntry, NumericNotice, NumericNoticeKind, PageContent,
    SafNotice, SafPickerTarget, SettingsPageConfig, SettingsPageText, SliderTarget, SliderValue,
};
pub use settings_view::{
    BackOutcome, CameraActivityWish, ClearConfirmation, ClearTarget, DebugBadgeVisibility, SceneSharing,
    SceneSharingStatus, SceneSharingSwitch, SceneSharingView, SettingsPage, SettingsRoute, SettingsView,
};
pub use state::{PanelState, ScreenState, ShutterVisibility, ViewfinderUnavailable};
pub use video::{
    CheckedStorage, QuickTakePhase, RawSceneBarText, RawSceneEndReason, RawSceneFacts, RawScenePhase,
    RawSceneReadiness, RecordingEndCause, RecordingEndResult, ShutterPreset, StorageBadge, VideoAlert, VideoCommandId,
    VideoCommandKind, VideoCommandOutcome, VideoCommandProblem, VideoCommandSubmission, VideoCommandWatermark,
    VideoFacts, VideoFactsSnapshot, VideoRecorderEvent, VideoRecorderUpdate, VideoScreenState, VideoSnapshotSequence,
    VideoStartReadiness, VideoSubmitRejection, VideoTopSummary, VideoUiLayout, VideoUiLayoutError,
};
pub use white::{WhiteAxis, WhiteScreenState};
pub use white_button_layout::{WhiteButtonLayout, WhiteButtonLayoutError};
pub use white_config::{
    WhiteButtonSide, WhiteConfigError, WhiteLight, WhiteLightIcon, WhiteLightIndex, WhiteScreenConfig,
};
pub use white_facts::{WhiteFacts, WhiteFollowFacts, WhiteRange, WhiteTakeFacts, WhiteTakeState};
pub use white_layout::{WhiteCardLayout, WhiteLayoutError};
pub use white_row::{SOURCE_BUTTON_COUNT, WhiteRowLayout, WhiteRowSlot};
pub use widgets_config::{WidgetConfigError, WidgetLayoutConfig};
pub use zoom::{FlipMark, ZoomState};
pub use zoom_config::{ZoomConfig, ZoomConfigError};

#[cfg(test)]
#[path = "config_tests.rs"]
mod config_tests;
#[cfg(test)]
#[path = "layout_tests.rs"]
mod layout_tests;
#[cfg(test)]
#[path = "level_horizon_tests.rs"]
mod level_horizon_tests;
#[cfg(test)]
#[path = "level_tests.rs"]
mod level_tests;
#[cfg(test)]
mod look_test_support;
#[cfg(test)]
#[path = "saving_unit_tests.rs"]
mod saving_unit_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
#[path = "viewfinder_map_tests.rs"]
mod viewfinder_map_tests;
#[cfg(test)]
#[path = "white_config_tests.rs"]
mod white_config_tests;
#[cfg(test)]
#[path = "white_display_tests.rs"]
mod white_display_tests;
