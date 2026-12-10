//! `ScreenState` — единственный владелец того, что на экране камеры.
//!
//! Менять состояние можно только через [`crate::reduce`]; снаружи — чтение запросами по смыслу
//! («виден ли затвор», «какие значки показать»), а не доступом к полям.

use std::sync::Arc;

use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::{ViewfinderCrop, ZoomFactor};
use camera_contract::zoom::{FramedCrop, LensGroup, PreviewMirror, ZoomCatalog, ZoomFit, ZoomFraming};
use shell_contract::clock::MonotonicNanos;
use shell_contract::orientation::DeviceOrientation;
use shell_contract::safe_area::SafeAreaInsets;
use shell_contract::surface::SurfaceSize;
use thiserror::Error;

use crate::calibration::CalibrationState;
use crate::config::{ScreenConfig, ScreenConfigError};
use crate::exposure::ExposureConfig;
use crate::exposure::ExposureState;
use crate::facts::{CameraFacts, CameraPresence, FlashAvailability};
use crate::focus::FocusState;
use crate::layout::{FramingIntent, ScreenLayout};
use crate::level::LevelReading;
use crate::look_view::LookView;
use crate::mode_behaviour::{ModeBehaviour, ShutterPresence, ViewfinderPlacement};
use crate::modes::{CaptureMode, ModeDescriptor, ModeRegistry};
use crate::orientation::icon_rotation_clockwise_degrees;
use crate::outcome::RejectionCounters;
use crate::pip::{DualCamPipState, point_in_rect};
use crate::saving::SavingShots;
use crate::settings::{CaptureSettings, FlashMode, TimerSetting};
use crate::settings_view::{CameraActivityWish, SettingsView};
use crate::shutter::{ShotRequestId, ShutterState, ThumbnailState};
use crate::thumbnail::{PictureTiming, ThumbnailBlend, ThumbnailCounters, ThumbnailTracker};
use crate::tools::ToolId;
use crate::video::{VideoScreenState, VideoTopSummary, summarize_video_bar};
use crate::viewfinder_map::{MappingError, MirrorMode, StreamGeometry, ViewfinderMapping};
use crate::white::WhiteScreenState;
use crate::zoom::ZoomState;
use look_contract::{LookFacts, PresetEntry};
use ui_core::geometry::Rect;

/// Открытая панель. Одновременно открыта не больше одной.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelState {
    #[default]
    Closed,
    /// Меню Controls (сетка инструментов).
    ControlsMenu,
    /// Подменю инструмента (пункт меню «морфится» в него).
    Submenu(ToolId),
    /// Панель Exposure (линейка EV).
    ExposurePanel,
    /// Верхний поповер формата видео (`4K / HD / 720p · FPS · SDR / HDR / LOG · View Assist`).
    VideoFormatPopover,
}

/// Откуда открыта карточка инструмента (подменю или панель Exposure, решение 103).
///
/// От этого зависит, куда ведёт левая кнопка карточки («‹» / «×»): карточка из меню Controls — часть
/// шторки, «‹» возвращает в меню; карточка, открытая тапом по значку над кадром, меню за собой не
/// имеет, «×» закрывает панель (иначе пользователь увидел бы незапрошенное меню). Выбор варианта
/// карточку не закрывает ни при каком происхождении (Apple 27: «Tap Aspect, then tap a ratio»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CardOrigin {
    /// Пункт меню Controls «морфнулся» в карточку.
    #[default]
    ControlsMenu,
    /// Тап по значку над кадром.
    StripIcon,
}

/// Виден ли затвор и где (решения 94, 103).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutterVisibility {
    /// Панелей нет: затвор на обычном месте.
    Visible,
    /// Открыта карточка инструмента: ряд затвора поднят над карточкой, затвор виден и снимает.
    RaisedAboveCard,
    /// Меню Controls открыто: затвор уходит под шторку и не нажимается.
    HiddenUnderDrawer,
}

/// Почему перевод координат сейчас недоступен.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum ViewfinderUnavailable {
    #[error("раскладка ещё не построена (нет размера surface)")]
    NoLayout,
    #[error("нет геометрии потока камеры")]
    NoStreamGeometry,
    #[error("перевод координат невозможен: {0}")]
    Mapping(MappingError),
}

/// Состояние экрана камеры.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenState {
    pub(crate) registry: ModeRegistry,
    pub(crate) mode: CaptureMode,
    pub(crate) panel: PanelState,
    /// Откуда открыта текущая карточка; осмысленно только при `Submenu`/`ExposurePanel`
    /// (выставляется при каждом входе в карточку).
    pub(crate) card_origin: CardOrigin,
    pub(crate) settings: CaptureSettings,
    pub(crate) exposure: ExposureState,
    pub(crate) focus: FocusState,
    /// Зум: единственный владелец значения, которое видит пользователь (сессия 13).
    pub(crate) zoom: ZoomState,
    pub(crate) facts: CameraFacts,
    pub(crate) orientation: DeviceOrientation,
    /// Безопасная зона поверхности: где раскладка раздела калибровки ставит управление.
    pub(crate) safe_area: SafeAreaInsets,
    pub(crate) level: LevelReading,
    pub(crate) shutter: ShutterState,
    pub(crate) thumbnail: ThumbnailState,
    /// Картинка миниатюры, растворение и замер «нажатие → картинка» (14g).
    pub(crate) thumbnail_tracker: ThumbnailTracker,
    pub(crate) next_request: u64,
    /// Срок, после которого ждать `CaptureSecured` бессмысленно (`CaptureConfig::capture_timeout_ms`); `Some`
    /// только пока затвор в `Capturing`.
    pub(crate) capture_deadline: Option<MonotonicNanos>,
    /// Захваченные снимки, ждущие сохранения (решение 140); у каждого свой срок `saving_timeout_ms`.
    pub(crate) saving: SavingShots,
    /// Сколько снимков экран объявил потерянными (камера пропала до захвата, захват или сохранение не
    /// уложились в срок).
    pub(crate) lost_captures: u32,
    /// Сколько захваченных снимков не удалось взять на учёт из-за переполнения набора. Недостижимо при
    /// исправной работе (нажатие при полном наборе отвергается заранее), счётчик — страховка от тихой потери.
    pub(crate) saving_overflows: u32,
    /// Последний известный момент времени (метки действий не убывают). Нужен, когда индикатор
    /// создаётся по факту камеры, а не по жесту: у факта своей метки времени нет.
    pub(crate) last_time: MonotonicNanos,
    pub(crate) surface: Option<SurfaceSize>,
    pub(crate) layout: Option<ScreenLayout>,
    pub(crate) rejections: RejectionCounters,
    /// Что экран знает о виде картинки: факты от библиотеки пресетов и плашка проблемы (14b).
    pub(crate) look: LookView,
    /// Выбор экрана в разделе калибровки: прибор, полоса, меню, ввод имени, раскладка (14b).
    pub(crate) calibration: CalibrationState,
    /// Панель белого: ось шкалы и учёт отказов. Самого белого экран не хранит.
    pub(crate) white: WhiteScreenState,
    /// Настройки приложения глазами экрана: последний снимок и маршрут страницы (решения 346–357).
    pub(crate) settings_view: SettingsView,
    /// Плавающее окошко `Dual-Cam` PiP: геометрия, физика доводки и состояние активных жестов (сессия 09).
    pub(crate) pip: DualCamPipState,
    /// Состояние видеорежима, QuickTake и телеметрии рекордера (сессия 10).
    pub(crate) video: VideoScreenState,
}

impl ScreenState {
    /// Начальное состояние. Проверяет конфиг: невалидный конфиг не даёт создать экран.
    pub fn new(config: &ScreenConfig) -> Result<Self, ScreenConfigError> {
        config.validate()?;
        let registry = ModeRegistry::implemented(
            config.tools.video_tool_set()?,
            config.tools.tool_set()?,
            config.calibration.availability(),
        );
        Ok(Self {
            mode: registry.default_mode(),
            registry,
            panel: PanelState::Closed,
            card_origin: CardOrigin::default(),
            settings: CaptureSettings::default(),
            exposure: ExposureState::new(&config.exposure),
            focus: FocusState::default(),
            zoom: ZoomState::new(),
            facts: CameraFacts::STARTING,
            orientation: DeviceOrientation::Portrait,
            safe_area: SafeAreaInsets::NONE,
            level: LevelReading::Unknown,
            shutter: ShutterState::Idle,
            thumbnail: ThumbnailState::Empty,
            thumbnail_tracker: ThumbnailTracker::new(
                config.capture.thumbnail_fade_ms,
                // Нажатий без итога бывает не больше «сохраняемых + один ждущий захвата»; запас на потерянные.
                config.capture.max_saving_shots.saturating_add(2),
            ),
            next_request: 1,
            capture_deadline: None,
            saving: SavingShots::new(config.capture.max_saving_shots),
            lost_captures: 0,
            saving_overflows: 0,
            last_time: MonotonicNanos::from_nanos(0),
            surface: None,
            layout: None,
            rejections: RejectionCounters::default(),
            look: LookView::default(),
            calibration: CalibrationState::new(&config.calibration),
            white: WhiteScreenState::default(),
            settings_view: SettingsView::new(config),
            pip: DualCamPipState::new(),
            video: VideoScreenState::new(),
        })
    }

    pub fn mode(&self) -> CaptureMode {
        self.mode
    }

    pub fn panel(&self) -> PanelState {
        self.panel
    }

    pub fn settings(&self) -> &CaptureSettings {
        &self.settings
    }

    /// Настройки приложения глазами экрана: снимок, маршрут страницы, действующие значения.
    pub fn settings_view(&self) -> &SettingsView {
        &self.settings_view
    }

    /// Шаг и пределы EV, действующие сейчас (из снимка настроек; до него — из конфига экрана).
    pub fn exposure_config(&self) -> ExposureConfig {
        self.settings_view.exposure_config()
    }

    /// Чего экран хочет от камеры (решение 350): пока страница настроек открыта — тёплой паузы. Уровневый запрос:
    /// приложение читает его каждый кадр, как `white_tracking_hold()`.
    ///
    /// Пока снимок ещё добирает кадры (затвор не `Idle`, см. [`ShutterState::needs_live_camera`]), пожелание
    /// остаётся `Live` даже при открытой странице: пауза остановила бы повторяющийся запрос и провалила бы
    /// вспышку или серию. Как только кадры захвачены (`CaptureSecured`), пожелание становится паузой.
    pub fn camera_activity_wish(&self) -> CameraActivityWish {
        if self.shutter.needs_live_camera() {
            return CameraActivityWish::Live;
        }
        self.settings_view.camera_activity_wish()
    }

    /// Открыта ли страница настроек (любая подстраница).
    pub fn is_settings_page_open(&self) -> bool {
        self.settings_view.route().is_open()
    }

    pub fn exposure(&self) -> &ExposureState {
        &self.exposure
    }

    pub fn focus(&self) -> &FocusState {
        &self.focus
    }

    /// Зум экрана: направление, коэффициент, колесо, щипок.
    pub fn zoom(&self) -> &ZoomState {
        &self.zoom
    }

    /// Шкала зума текущего направления; `None` — каталога нет или в нём нет этого направления
    /// (тогда ленты зума нет, а действия зума получают отказ `ZoomUnavailable`).
    pub fn zoom_group(&self) -> Option<&LensGroup> {
        self.facts.lens.catalog.as_ref()?.group(self.zoom.facing())
    }

    /// Куда перевернётся камера по кнопке: с задней — на фронтальную, с любой другой — на заднюю.
    pub fn flip_target_facing(&self) -> LensFacing {
        match self.zoom.facing() {
            LensFacing::Back => LensFacing::Front,
            LensFacing::Front | LensFacing::External => LensFacing::Back,
        }
    }

    /// Шкала зума направления, на которое переворачивает кнопка; `None` — такой камеры в каталоге нет.
    pub fn flip_target_group(&self) -> Option<&LensGroup> {
        self.facts.lens.catalog.as_ref()?.group(self.flip_target_facing())
    }

    /// Есть ли куда переворачивать. Каталог опубликован и в нём нет второго направления (например, у
    /// устройства только задние камеры) — кнопка не рисуется и не ловит касания: «не поддерживается»
    /// показываем честно (инвариант 6), а не мёртвой кнопкой. Пока каталога нет (запуск), кнопка видна как
    /// раньше: тап получит отказ `ZoomUnavailable`, решать «нет камеры» ещё не по чему.
    pub fn can_flip_camera(&self) -> bool {
        match self.facts.lens.catalog.as_ref() {
            Some(catalog) => catalog.group(self.flip_target_facing()).is_some(),
            None => true,
        }
    }

    /// Каталог зума для кадрирования: пустой, пока движок его не опубликовал (кадр целиком по центру).
    fn zoom_catalog(&self) -> Arc<ZoomCatalog> {
        self.facts
            .lens
            .catalog
            .clone()
            .unwrap_or_else(|| Arc::new(ZoomCatalog::default()))
    }

    /// Состояние панели белого (ось шкалы, номер отказа).
    pub fn white(&self) -> &WhiteScreenState {
        &self.white
    }

    /// Последние факты камеры, которые учёл экран.
    pub fn camera_facts(&self) -> &CameraFacts {
        &self.facts
    }

    pub fn camera_presence(&self) -> CameraPresence {
        self.facts.presence
    }

    pub fn shutter(&self) -> ShutterState {
        self.shutter
    }

    /// Последний сохранённый снимок (клон: картинка за `Arc`, пиксели не копируются).
    pub fn thumbnail(&self) -> ThumbnailState {
        self.thumbnail.clone()
    }

    /// То же без клона: для рисования.
    pub(crate) fn thumbnail_ref(&self) -> &ThumbnailState {
        &self.thumbnail
    }

    /// Что рисовать в круге миниатюры в момент `now` (старая картинка под новой и прозрачность новой).
    pub fn thumbnail_blend(&self, now: MonotonicNanos) -> ThumbnailBlend<'_> {
        self.thumbnail_tracker.blend(now)
    }

    /// Времена последней показанной картинки (замер «нажатие → картинка»).
    pub fn picture_timing(&self) -> Option<PictureTiming> {
        self.thumbnail_tracker.timing()
    }

    pub fn thumbnail_counters(&self) -> ThumbnailCounters {
        self.thumbnail_tracker.counters()
    }

    pub fn level(&self) -> LevelReading {
        self.level
    }

    /// Сколько снимков потеряно: камера пропала во время захвата, кадр не захвачен или снимок не сохранён в срок
    /// (`CaptureConfig::capture_timeout_ms` / `saving_timeout_ms`). Потеря считается, а не глотается молча.
    pub fn lost_captures(&self) -> u32 {
        self.lost_captures
    }

    /// Сколько захваченных снимков сейчас сохраняется (затвор при этом свободен).
    pub fn saving_shots(&self) -> usize {
        self.saving.len()
    }

    /// Сколько захваченных снимков не взято на учёт из-за переполнения набора (см. поле).
    pub fn saving_overflows(&self) -> u32 {
        self.saving_overflows
    }

    pub fn rejections(&self) -> &RejectionCounters {
        &self.rejections
    }

    /// Безопасная зона поверхности, которую сообщила платформа (без сообщения — отступов нет).
    pub fn safe_area(&self) -> SafeAreaInsets {
        self.safe_area
    }

    /// Раскладка кадров; `None`, пока не пришёл размер surface.
    /// Последний принятый размер surface (аддитивный геттер P5b: фасаду нужно знать, пересчитывать ли раскладку).
    pub fn surface_size(&self) -> Option<SurfaceSize> {
        self.surface
    }

    pub fn layout(&self) -> Option<&ScreenLayout> {
        self.layout.as_ref()
    }

    /// Режимы карусели (из реестра реализованных).
    pub fn mode_carousel(&self) -> &[ModeDescriptor] {
        self.registry.descriptors()
    }

    /// Поведение текущего режима (данные реестра): затвор, громкость, раскладка, видоискатель, раздел калибровки.
    pub fn mode_behaviour(&self) -> ModeBehaviour {
        self.current_descriptor()
            .map_or(ModeBehaviour::PHOTO, |descriptor| descriptor.behaviour)
    }

    /// Есть ли у текущего режима затвор. Виджет затвора рисует кнопку, только когда `Present`.
    pub fn shutter_presence(&self) -> ShutterPresence {
        self.mode_behaviour().shutter
    }

    /// Что экран знает о виде картинки (факты библиотеки пресетов и плашка проблемы).
    pub fn look(&self) -> &LookView {
        &self.look
    }

    /// Последние факты о виде; `None` — библиотеки пресетов нет (ручки отключены, список пресетов пуст).
    pub fn look_facts(&self) -> Option<&LookFacts> {
        self.look.facts()
    }

    /// Пресеты для карточки Styles и ряда имён раздела: сначала встроенные, затем свои; пусто без фактов.
    pub fn preset_entries(&self) -> &[PresetEntry] {
        self.look.facts().map_or(&[], |facts| facts.presets.as_slice())
    }

    /// Выбор экрана в разделе калибровки.
    pub fn calibration(&self) -> &CalibrationState {
        &self.calibration
    }

    /// Пикселей на pt текущей поверхности; `None` — размер поверхности ещё не известен. Единственный источник масштаба
    /// для геометрии, которая должна лечь на целые пиксели (круг колеса): им пользуются и виджеты, и запросы фасада.
    pub(crate) fn pixels_per_point(&self) -> Option<f64> {
        self.layout.map(|layout| layout.point_scale().pixels_per_point())
    }

    fn current_descriptor(&self) -> Option<&ModeDescriptor> {
        self.registry.descriptor(self.mode)
    }

    /// Значки над кадром, которые надо показать сейчас: набор режима, где таймер виден только
    /// когда он включён (`behavior.md` 2.2).
    pub fn visible_strip_tools(&self) -> Vec<ToolId> {
        let Some(descriptor) = self.current_descriptor() else {
            return Vec::new();
        };
        descriptor
            .tools
            .strip()
            .iter()
            .copied()
            .filter(|tool| *tool != ToolId::Timer || self.settings.timer != TimerSetting::Off)
            .filter(|tool| self.is_tool_available(*tool))
            .collect()
    }

    /// Пункты меню Controls текущего режима, которые можно показать сейчас (без инструментов, которых у камеры
    /// нет: вспышка, пока `FlashAvailability::Unavailable`). Остальные пункты идут подряд в порядке меню.
    pub fn menu_tools(&self) -> Vec<ToolId> {
        let Some(descriptor) = self.current_descriptor() else {
            return Vec::new();
        };
        descriptor
            .tools
            .menu()
            .iter()
            .copied()
            .filter(|tool| self.is_tool_available(*tool))
            .collect()
    }

    /// Есть ли у камеры то, чем инструмент пользуется (инвариант 6: нет возможности — нет значка и пункта).
    pub(crate) fn is_tool_available(&self, tool: ToolId) -> bool {
        match tool {
            ToolId::Flash | ToolId::Torch => self.facts.flash == FlashAvailability::Available,
            ToolId::White
            | ToolId::ManualExposure
            | ToolId::Raw
            | ToolId::Timer
            | ToolId::Exposure
            | ToolId::Aspect
            | ToolId::Grid
            | ToolId::Level
            | ToolId::Live
            | ToolId::Night
            | ToolId::DualCam
            | ToolId::Stabilization
            | ToolId::Settings => true,
            // View Assist осмыслен только при включённом профиле ACEScct LOG.
            ToolId::ViewAssist => self.settings_view.video().color == video_contract::VideoColorProfile::LogAcescct,
            // Styles — быстрый выбор пресета (решение 201): без фактов о виде выбирать не из чего.
            ToolId::Styles => self.look.facts().is_some(),
        }
    }

    /// Вспышка, которая действительно уйдёт в снимок: выбор пользователя, но только если камера вспышку
    /// поддерживает. Выбранная `On`, когда вспышка пропала, в снимок не попадает (`Off`).
    pub fn effective_flash(&self) -> FlashMode {
        match self.facts.flash {
            FlashAvailability::Available => self.settings.flash,
            FlashAvailability::Unavailable => FlashMode::Off,
        }
    }

    /// Где затвор (решения 94, 103): под шторкой при меню, поднят при карточке, иначе на месте.
    pub fn shutter_visibility(&self) -> ShutterVisibility {
        match self.panel {
            PanelState::ControlsMenu => ShutterVisibility::HiddenUnderDrawer,
            PanelState::Submenu(_) | PanelState::ExposurePanel => ShutterVisibility::RaisedAboveCard,
            PanelState::Closed | PanelState::VideoFormatPopover => ShutterVisibility::Visible,
        }
    }

    /// Открыта ли какая-нибудь панель: меню Controls, карточка или нижняя карточка раздела калибровки. Жесты по
    /// кадру при открытой панели закрывают её, а не наводят фокус.
    pub fn is_any_panel_open(&self) -> bool {
        self.panel != PanelState::Closed || self.calibration.card() != crate::calibration::SectionCard::Closed
    }

    /// Открыта ли карточка белого — в PHOTO это подменю у затвора, в разделе калибровки нижняя карточка. Одно место
    /// ответа для редьюсера белого: он не знает, в каком режиме карточка (решение 292).
    pub fn is_white_card_open(&self) -> bool {
        self.panel == PanelState::Submenu(ToolId::White)
            || self.calibration.card() == crate::calibration::SectionCard::White
    }

    /// Открыта ли карточка «Выдержка + ISO» (в `PHOTO` или в разделе калибровки).
    pub fn is_manual_exposure_card_open(&self) -> bool {
        self.panel == PanelState::Submenu(ToolId::ManualExposure)
            || self.calibration.card() == crate::calibration::SectionCard::ManualExposure
    }

    /// Чего режим хочет от слежения за белым. Приложение спрашивает это каждый кадр и досылает движку разницу, пока
    /// она не принята (решение 289): экран сам ничего не отправляет, поэтому потерянная команда «снять паузу» не
    /// замораживает белое навсегда.
    pub fn white_tracking_hold(&self) -> crate::mode_behaviour::WhiteTrackingHold {
        self.mode_behaviour().white_tracking
    }

    /// Чего режим хочет от слежения автоэкспозиции (08d).
    pub fn exposure_tracking_hold(&self) -> crate::mode_behaviour::ExposureTrackingHold {
        self.mode_behaviour().exposure_tracking
    }

    /// Открыта ли карточка инструмента (подменю или Exposure).
    pub fn is_tool_card_open(&self) -> bool {
        matches!(self.panel, PanelState::Submenu(_) | PanelState::ExposurePanel)
    }

    /// Лежит ли под открытой карточкой меню Controls: карточка открыта из меню, левая кнопка — «‹» назад в
    /// меню, а сама шторка остаётся под карточкой. У карточки, открытой значком над кадром, меню нет (`false`),
    /// левая кнопка — «×». Виджеты читают намерение, а не поле `card_origin`.
    pub(crate) fn card_returns_to_menu(&self) -> bool {
        self.is_tool_card_open() && self.card_origin == CardOrigin::ControlsMenu
    }

    /// Скрыт ли нижний ряд (миниатюра, капсула режимов, кнопка меню, кнопка переворота): растворяется, пока
    /// открыта карточка (решение 103) или шторка Controls. До 14p под шторкой ряд закрывало её стекло; тёмная
    /// полупрозрачная поверхность (решение 297) показывала бы его насквозь, поэтому ряд уходит и под шторкой.
    pub fn is_bottom_row_hidden(&self) -> bool {
        self.is_tool_card_open() || self.panel == PanelState::ControlsMenu || self.shutter.is_video_active()
    }

    /// Скрыта ли кнопка переворота камер (во время видеозаписи она остаётся видимой и рабочей по `VD16`/`A4`).
    pub fn is_flip_button_hidden(&self) -> bool {
        !self.can_flip_camera() || self.is_tool_card_open() || self.panel == PanelState::ControlsMenu
    }

    /// Состояние видеорежима и QuickTake.
    pub fn video(&self) -> &VideoScreenState {
        &self.video
    }

    fn effective_video_settings(&self) -> settings_contract::VideoSettings {
        let mut video = self.settings_view.video();
        video.dual_cam.enabled = if self.pip.enabled() {
            settings_contract::DualCamToggle::On
        } else {
            settings_contract::DualCamToggle::Off
        };
        video
    }

    /// Сводка верхней панели видео с учётом фронтальной камеры, `Dual-Cam` и остатка места.
    pub fn effective_video_summary(&self) -> VideoTopSummary {
        summarize_video_bar(&self.effective_video_settings(), self.zoom.facing(), &self.video.facts)
    }

    /// Действующая частота кадров видео (для пресетов выдержки и верхнего бара).
    pub fn effective_video_fps(&self) -> video_contract::VideoFps {
        crate::video::facts::resolve_effective_fps(&self.effective_video_settings(), self.zoom.facing()).0
    }

    /// Идёт ли переключение объектива по фактам движка (сессия 13). Картинку перехода рисует `BackdropContinuity`
    /// рендера; это факт для логики (например, диагностики и тестов), а не источник размытия.
    pub fn is_lens_switching(&self) -> bool {
        matches!(self.facts.lens.switch, crate::facts::LensSwitch::Switching { .. })
    }

    /// Показывать ли текст «камера недоступна».
    pub fn is_camera_unavailable(&self) -> bool {
        matches!(self.facts.presence, CameraPresence::Unavailable { .. })
    }

    /// Целевой угол поворота значков, градусы по часовой (раскладка не меняется).
    pub fn icon_rotation_clockwise_degrees(&self) -> f32 {
        icon_rotation_clockwise_degrees(self.orientation)
    }

    /// Физическая ориентация устройства (как держали телефон: `Portrait`, `LandscapeLeft`, ...).
    pub fn device_orientation(&self) -> DeviceOrientation {
        self.orientation
    }

    /// Входы формулы кадрирования на сейчас: соотношение, направление, зум, шкала камер. Те же значения, что
    /// экран отдаёт рендеру (`framing_intent`), поэтому снимок кадрируется как видоискатель.
    pub(crate) fn zoom_framing(&self) -> ZoomFraming {
        let aspect = match self.mode_behaviour().viewfinder {
            ViewfinderPlacement::FixedSixteenByNine => crate::settings::AspectRatio::SixteenByNine.crop_aspect(),
            ViewfinderPlacement::FramedByAspect | ViewfinderPlacement::FullScreenCover => {
                self.settings.aspect.crop_aspect()
            }
        };
        ZoomFraming {
            aspect,
            facing: self.zoom.facing(),
            ratio: self.zoom.ratio(),
            catalog: self.zoom_catalog(),
        }
    }

    /// Команда рендеру для текущего места видоискателя и зума; `None`, пока нет раскладки. Место задаёт режим
    /// (`ModeBehaviour::viewfinder`): кадр по соотношению сторон, 16:9 или весь экран.
    pub fn framing_intent(&self) -> Option<FramingIntent> {
        self.layout.map(|layout| self.viewfinder_framing(&layout).0)
    }

    /// Единственное место, где режим выбирает, КУДА и С КАКИМ соотношением рисовать видоискатель: команда рендеру и
    /// прямоугольник кадра в pt (для перевода тапов) берутся вместе, расходиться им нельзя (решение 93).
    fn viewfinder_framing(&self, layout: &ScreenLayout) -> (FramingIntent, Rect) {
        match self.mode_behaviour().viewfinder {
            ViewfinderPlacement::FramedByAspect => (
                layout.framing_intent(
                    self.settings.aspect,
                    self.zoom.facing(),
                    self.zoom.ratio(),
                    self.zoom_catalog(),
                ),
                layout.frame_rect(self.settings.aspect),
            ),
            ViewfinderPlacement::FixedSixteenByNine => (
                layout.framing_intent(
                    crate::settings::AspectRatio::SixteenByNine,
                    self.zoom.facing(),
                    self.zoom.ratio(),
                    self.zoom_catalog(),
                ),
                layout.frame_rect(crate::settings::AspectRatio::SixteenByNine),
            ),
            ViewfinderPlacement::FullScreenCover => (
                layout.cover_framing_intent(self.zoom.facing(), self.zoom.ratio(), self.zoom_catalog()),
                layout.cover_frame_rect(),
            ),
        }
    }

    /// Кадрирование кадра **активной камеры** по общей с рендером формуле. Нет активной камеры (потока нет) —
    /// кадр целиком по центру без зеркала, как посчитает и рендер для камеры вне каталога.
    fn framed_crop(&self, framing: &ZoomFraming) -> FramedCrop {
        match &self.facts.lens.active {
            Some(active) => framing.crop_for_camera(&active.camera),
            None => FramedCrop {
                crop: ViewfinderCrop::centered(framing.aspect, ZoomFactor::NONE),
                mirror: PreviewMirror::None,
                shown_ratio: framing.ratio,
                fit: ZoomFit::CameraNotInCatalog,
            },
        }
    }

    /// Перевод «экран ↔ сенсор» для текущего кадра. Единственное место, где он собирается.
    pub fn viewfinder_mapping(&self) -> Result<ViewfinderMapping, ViewfinderUnavailable> {
        let layout = self.layout.as_ref().ok_or(ViewfinderUnavailable::NoLayout)?;
        let stream = self
            .facts
            .stream
            .as_ref()
            .ok_or(ViewfinderUnavailable::NoStreamGeometry)?;
        let (intent, frame) = self.viewfinder_framing(layout);
        // Кадрирование и зеркало берутся из той же формулы, что считает рендер для кадра этой камеры
        // (решение 93). `StreamGeometry::mirror` от приложения при этом ИГНОРИРУЕТСЯ: два источника зеркала
        // дали бы двойное отражение (тап слева на фронталке ушёл бы не туда).
        let framed = self.framed_crop(&intent.zoom);
        let stream = StreamGeometry {
            mirror: match framed.mirror {
                PreviewMirror::None => MirrorMode::None,
                PreviewMirror::Horizontal => MirrorMode::Horizontal,
            },
            ..*stream
        };
        ViewfinderMapping::new(frame, &framed.crop, &stream)
            .map(|mapping| mapping.with_display_roll(self.video.horizon_level.display_roll()))
            .map_err(ViewfinderUnavailable::Mapping)
    }

    /// Выдать следующий номер запроса снимка.
    pub(crate) fn allocate_shot_request(&mut self) -> ShotRequestId {
        let request = ShotRequestId(self.next_request);
        self.next_request = self.next_request.saturating_add(1);
        request
    }

    /// Состояние плавающей карточки `Dual-Cam` PiP.
    pub fn pip(&self) -> &DualCamPipState {
        &self.pip
    }

    /// Видимый прямоугольник активного видео/фотокадра на поверхности (pt); `None`, пока нет раскладки.
    pub fn frame_rect_in_surface(&self) -> Option<ui_core::geometry::Rect> {
        self.layout.map(|layout| self.viewfinder_framing(&layout).1)
    }

    /// Прямоугольник карточки `Dual-Cam` PiP на поверхности (pt); `None`, если выключен или нет раскладки.
    pub fn pip_rect_in_surface(&self) -> Option<ui_core::geometry::Rect> {
        let frame = self.frame_rect_in_surface()?;
        self.pip.rect_in_frame(frame)
    }

    /// Попадает ли точка поверхности `point` (pt) в карточку `Dual-Cam` PiP.
    pub fn is_pip_hit(&self, point: ui_core::geometry::Point) -> bool {
        if self.mode_behaviour().has_calibration_surface() {
            return false;
        }
        self.pip_rect_in_surface()
            .is_some_and(|rect| point_in_rect(rect, point))
    }
}
