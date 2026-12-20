//! Всё, что меняет состояние экрана: жесты, клавиши, факты камеры, итоги снимка, датчики, время.
//!
//! Моменты времени приходят **в действиях** (метка касания или vsync): редьюсер часов не читает.

use shell_contract::clock::MonotonicNanos;
use shell_contract::gravity::GravityVector;
use shell_contract::orientation::DeviceOrientation;
use shell_contract::safe_area::SafeAreaInsets;
use shell_contract::surface::SurfaceSize;
use ui_core::geometry::Point;

use camera_contract::control::{ColorTemperature, ExposureBias, ExposureTime, Iso, Tint};
use camera_contract::zoom::ZoomRatio;
use look_contract::{
    BandAxis, GlobalKnob, HueBandId, LookControl, LookFacts, LookIntent, LookKnob, LookProblemKind, LookWhiteStops,
    PresetId, PrimaryChannel, ToneBaseModel, UserPresetId, WheelPush, WheelZone,
};
use scope_contract::{
    CieDiagram, HistogramMode, ScopeIntent, ScopeKind, ScopeLabelsState, VectorscopeAxes, VectorscopeZoom,
};
use shell_contract::saf_storage::{SafPickRequestId, SafPickResult};
use shell_contract::text_input::{TextInputResult, TextRequestId};

use crate::calibration::ControlViewKind;
use crate::facts::CameraFacts;
use crate::modes::CaptureMode;
use crate::shutter::{CaptureOutcome, ShotRequestId};
use crate::tools::{ToolId, ToolOption};
use crate::white::WhiteAxis;
use crate::white_config::WhiteLightIndex;

/// Фаза аппаратной клавиши.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPhase {
    /// Первое нажатие клавиши (снимок в `PHOTO`, старт/стоп в `VIDEO`).
    Pressed,
    /// Отпускание клавиши (завершает QuickTake по удержанию в `PHOTO`).
    Released,
    /// Автоповтор при удержании (запускает QuickTake в `PHOTO`).
    Repeated,
}

/// Действие над экраном. С сессии 13 не `Copy`: факты камеры несут общий каталог зума (`Arc`).
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenAction {
    /// Тап по видоискателю (фону): точка в pt. При открытой панели закрывает её.
    ViewfinderTapped { point: Point, at: MonotonicNanos },
    /// Долгий тап по видоискателю: блокировка AE/AF.
    ViewfinderLongPressed { point: Point, at: MonotonicNanos },
    /// Перетаскивание «солнца» или ползунка панели: запрошенное значение (квантуется редьюсером).
    ExposureDragged {
        requested: ExposureBias,
        at: MonotonicNanos,
    },
    /// Палец лежит на «солнце» рамки фокуса (любое событие пана, даже без смены шага EV): индикатор фокуса
    /// не должен гаснуть под пальцем. Эффекта камере НЕ порождает и значение EV не трогает.
    FocusSunHeld { at: MonotonicNanos },
    /// Кнопка сброса на панели экспозиции.
    ExposureResetRequested,
    /// Закрытие панели экспозиции (кнопка «×»).
    ExposurePanelCloseRequested,
    /// Выбор режима в карусели; повторный выбор текущего открывает меню Controls.
    ModeSelected(CaptureMode),
    /// Кнопка меню или свайп вверх от режимов.
    ControlsMenuOpenRequested,
    /// Свайп вниз по меню.
    ControlsMenuCloseRequested,
    /// Тап по пункту меню Controls.
    ControlsItemSelected(ToolId),
    /// Выбор варианта в карточке инструмента: настройка применяется, карточка остаётся открытой.
    SubmenuOptionSelected(ToolOption),
    /// Левая кнопка карточки инструмента (подменю или Exposure): «‹» из меню Controls возвращает в
    /// меню, «×» карточки, открытой значком над кадром, закрывает панель.
    SubmenuBackRequested,
    /// Тап по значку над кадром.
    StripToolTapped(ToolId),
    /// Тап по затвору.
    ShutterTapped { at: MonotonicNanos },
    /// Клавиша громкости (снимает и при открытом меню, решение 94).
    VolumeKey { phase: KeyPhase, at: MonotonicNanos },
    /// Тап по миниатюре.
    ThumbnailTapped,
    /// Снимок фактов камеры.
    CameraFactsChanged(CameraFacts),
    /// Кадр снимка захвачен (фаза 1, решение 140): затвор свободен и можно снимать снова, пока снимок
    /// сохраняется. Итог сохранения придёт отдельно (`CaptureFinished`).
    CaptureSecured { request: ShotRequestId },
    /// Итог снимка от сервиса съёмки (фаза 2): для снимка в `Capturing` (ошибка до захвата освобождает
    /// затвор) и для уже захваченного, сохраняемого.
    CaptureFinished {
        request: ShotRequestId,
        outcome: CaptureOutcome,
    },
    /// Новая ориентация телефона (классификатор, решение 29).
    DeviceOrientationChanged(DeviceOrientation),
    /// Новое показание гравитации (для уровня).
    GravityChanged(GravityVector),
    /// Время: отсчёт таймера, затухание индикатора, ожидание блокировки.
    Tick(MonotonicNanos),
    /// Размер surface.
    SurfaceResized(SurfaceSize),
    /// Безопасная зона поверхности (вырез, системные панели, полосы жестов): от неё зависит раскладка раздела
    /// калибровки, поэтому это действие, а не фильтр входа, как зоны системных жестов.
    SafeAreaChanged(SafeAreaInsets),
    /// Тап по кнопке ленты зума: плавный переход к упору (номер — позиция в `LensGroup::stops`).
    ZoomStopTapped { stop: usize, at: MonotonicNanos },
    /// Палец лёг на ленту кнопок зума (решение 124: дольше порога тапа — разбудить тёплую камеру).
    ZoomStripPressBegan { at: MonotonicNanos },
    /// Палец поднят с ленты кнопок или жест отменён (тап, долгое нажатие, пан, ушедший в колесо).
    ZoomStripPressEnded { at: MonotonicNanos },
    /// Палец лёг на колесо зума (долгий тап или пан по ленте открыл его; прикосновение к открытому колесу).
    /// Закрытое колесо открывается. Продлевает жизнь колеса.
    ZoomWheelTouched { at: MonotonicNanos },
    /// Палец поднят с колеса: через `zoom.wheel.idle_dismiss_ms` покоя колесо уйдёт.
    ZoomWheelReleased { at: MonotonicNanos },
    /// Колесо сдвинуто: запрошенный коэффициент (зажимается в пределы группы).
    ZoomWheelDragged { requested: ZoomRatio, at: MonotonicNanos },
    /// Начался щипок по видоискателю: запоминается коэффициент начала жеста.
    ZoomPinchBegan { at: MonotonicNanos },
    /// Щипок идёт: `scale` — отношение текущего расстояния между пальцами к начальному.
    ZoomPinchChanged { scale: f64, at: MonotonicNanos },
    /// Щипок закончился (или отменён: значение остаётся там, куда дошло).
    ZoomPinchEnded { at: MonotonicNanos },
    /// Кнопка переворота: фронтальная ↔ задняя камера.
    FlipCameraRequested { at: MonotonicNanos },
    /// Включить или выключить одновременную запись `Dual-Cam` (кнопка верхней панели VIDEO; пункт меню
    /// инструментов ведёт в тот же обработчик).
    DualCamToggled(video_contract::DualCamToggle),
    /// Началось перетаскивание карточки `Dual-Cam` PiP.
    PipDragBegan { point: Point, at: MonotonicNanos },
    /// Сдвиг карточки `Dual-Cam` PiP за пальцем (в pt поверхности).
    PipDragged {
        delta_x_pt: f32,
        delta_y_pt: f32,
        at: MonotonicNanos,
    },
    /// Палец отпустил карточку PiP: при близости к безопасному краю запускается плавная доводка.
    PipDragEnded { at: MonotonicNanos },
    /// Начался щипок двумя пальцами на карточке PiP.
    PipPinchBegan { at: MonotonicNanos },
    /// Изменился масштаб щипка на карточке PiP (`18%..45%` ширины кадра).
    PipPinchChanged { scale: f64, at: MonotonicNanos },
    /// Щипок по карточке PiP завершён.
    PipPinchEnded { at: MonotonicNanos },
    /// Двойной тап по карточке PiP: мгновенный обмен мест фронтальной и задней камер.
    PipDoubleTapped { point: Point, at: MonotonicNanos },
    /// Намерение по виду картинки и пресетам (решение 178): «вид = эти значения», «выбрать пресет»,
    /// «сохранить как…». Экран ничего не считает и не пишет на диск — он пересылает намерение исполнителю
    /// эффектов ([`crate::Effect::Look`]), который владеет библиотекой пресетов. Состояние экрана не меняется:
    /// истина о виде живёт в библиотеке, а не в экране (виджеты ручек — сессия 14b).
    Look(LookIntent),
    /// Намерение по цветовому прибору (решение 183): «показать такой-то» или «скрыть». Экран ничего не считает и
    /// не хранит: состояние прибора живёт у рендера, раздел калибровки с раскладкой придёт в 14b. Уходит наружу
    /// одним эффектом ([`crate::Effect::Scopes`]).
    Scopes(ScopeIntent),

    // ----- Раздел калибровки и пресеты (14b). Значения ручек экран не хранит: они берутся из `LookFacts`. -----
    /// Новый снимок состояния вида от библиотеки пресетов (список пресетов, текущий рецепт, отличия от пресета,
    /// полосы, неподдержанные ручки, проблема). Эффектов не порождает; проблема с новым серийным номером поднимает плашку.
    LookFactsChanged(Box<LookFacts>),
    /// Проблема запуска хранилища пресетов (файл сброшен в карантин, сохранения отключены; решение 287). Приходит
    /// один раз при установке экрана; плашка поднимается не сразу, а при первом входе в раздел калибровки.
    LookStartupProblem(LookProblemKind),
    /// Упоры ручек теплоты и оттенка изменились (решения 288, 293): рендер знает, где картинка перестаёт реагировать
    /// на ручку, экран рисует отметки на шкалах. Приходит только при изменении; экран ничего не считает и намерений
    /// по нему не шлёт.
    LookWhiteStopsChanged(LookWhiteStops),
    /// Подписи прибора изменились (решения 326, 327): рендер знает, где на картинке стоят буквы целей вектороскопа.
    /// Приходит только при изменении; экран положения не считает, а рисует подписи лишь для текущего запроса прибора.
    ScopeLabelsChanged(ScopeLabelsState),
    /// Глобальная ручка потянута до значения. Уходит точечным намерением `SetKnob`: заменяется только эта ручка
    /// (не `SetLook` с полным набором: два пальца в одном кадре не должны затирать друг друга).
    KnobDragged { knob: GlobalKnob, value: LookKnob },
    /// Ось полосы оттенка потянута до значения.
    BandKnobDragged {
        band: HueBandId,
        axis: BandAxis,
        value: LookKnob,
    },
    /// Выбран вид колонки ручек: шкалы, колёса или полоски (переключатель SCALES | WHEELS | BARS, решения 204,
    /// 343). Эффектов нет.
    ControlViewSelected(ControlViewKind),
    /// Список шкал успокоился на смещении `offset_pt` (0 — верх): состояние раздела запоминает его, чтобы после
    /// переключения SCALES ↔ WHEELS (и пересборки раздела) список встал на то же место. Эффектов нет.
    ScalesScrollRemembered { offset_pt: f64 },
    /// Выбрано колесо цвета (вкладка LIFT · GAMMA · GAIN · OFFSET, решение 205). Эффектов нет.
    WheelSelected(WheelZone),
    /// Точка толчка колеса потянута пальцем. Уходит точечным намерением `SetWheelPush`.
    WheelPushDragged { zone: WheelZone, push: WheelPush },
    /// Кольцо яркости колеса потянуто пальцем. Уходит точечным намерением `SetWheelRing`.
    WheelRingDragged { zone: WheelZone, ring: LookKnob },
    /// Полоска канала R, G или B зоны потянута пальцем (вид BARS, решение 343). Уходит точечным намерением
    /// `SetPrimary`: меняется только эта полоска, остальные 11 не упоминаются.
    PrimaryDragged {
        zone: WheelZone,
        channel: PrimaryChannel,
        value: LookKnob,
    },
    /// Выбрана модель основы тона (свайп над ручками).
    ToneBaseSelected(ToneBaseModel),
    /// Тап по «↻» у органа управления: вернуть к значению пресета (решение 196). Тусклая «↻» — `NoChange`.
    ResetControlTapped(LookControl),
    /// Прибор выбран свайпом по нему.
    ScopeKindSelected(ScopeKind),
    /// Стандарт осей вектороскопа выбран в меню.
    VectorscopeAxesSelected(VectorscopeAxes),
    /// Увеличение вектороскопа выбрано кнопкой «2×» (решение 325).
    VectorscopeZoomSelected(VectorscopeZoom),
    /// Режим гистограммы выбран переключателем RGB | PARADE | Y в полоске (решение 331).
    HistogramModeSelected(HistogramMode),
    /// Шкала диаграммы CIE выбрана переключателем xy | u'v' в полоске (решение 332).
    CieDiagramSelected(CieDiagram),
    /// Кнопка «чистяк» нажата: показать основу без вида (решение 189).
    CleanViewPressed,
    /// Кнопка «чистяк» отпущена: вернуть вид с правками.
    CleanViewReleased,
    /// Выбрана полоса оттенка (точка в ряду цветов).
    BandSelected(HueBandId),
    /// Пресет выбран (ряд имён в разделе или карточка Styles в PHOTO).
    PresetSelected(PresetId),
    /// «↻» карточки Styles или кнопка Reset в меню пресетов: отбросить правки поверх пресета.
    DiscardEditsTapped,
    /// Кнопка Save: записать текущий вид в активный СВОЙ пресет (встроенный — отказ).
    OverwritePresetTapped,
    /// Кнопка New: спросить имя и сохранить текущий вид как новый пресет.
    CreatePresetTapped,
    /// Кнопка Rename: спросить новое имя для своего пресета.
    RenamePresetTapped(UserPresetId),
    /// Кнопка Delete: первый тап взводит, второй по тому же пресету удаляет; любое другое действие снимает взвод.
    DeletePresetTapped(UserPresetId),
    /// Приложение выдало номер запросу имени (обратная связь на `Effect::RequestText`, как номер снимка).
    TextRequestIssued { id: TextRequestId },
    /// Запрос имени отправить не удалось (платформа недоступна): диалога не будет.
    TextRequestNotSent,
    /// Ответ системной клавиатуры. Чужой или устаревший номер — `NoChange`.
    TextInputFinished(TextInputResult),
    /// Плашка проблемы с этим номером закрыта (истёк показ или тап по ней). Номер нужен, чтобы запоздалое закрытие
    /// старой плашки не убрало новую, пришедшую в том же кадре (найдено ревью 14b).
    ProblemDismissed {
        /// Номер закрытой плашки (`ProblemBanner::number`).
        number: u64,
    },
    // ----- Панель белого (white-balance 02). Значения белого экран не хранит: уходят намерениями движку. -----
    /// Тап по кнопке белого рядом с затвором: открыть карточку белого, закрыть её или переключить с другой карточки.
    WhiteButtonTapped,
    /// Долгое нажатие на кнопку белого: взять белое телефона, панель не открывается.
    WhiteButtonLongPressed,
    /// Тап «Auto» на карточке белого: следить за белым телефона (WB44, без вибрации). Режим экран не хранит:
    /// он шлёт намерение, а включено ли слежение, видит по фактам движка.
    WhiteAutoTapped,
    /// Тап «Телефон» на карточке белого: взять белое телефона (без вибрации).
    WhitePhoneTapped,
    /// Тап кнопки света на карточке: белое = числа этой кнопки из конфига.
    WhiteLightSelected(WhiteLightIndex),
    /// Выбрана шкала карточки (Кельвины или оттенок). Эффектов нет.
    WhiteAxisSelected(WhiteAxis),
    /// Шкала Кельвинов тянется пальцем: меняется только температура, оттенок остаётся тем, что держит движок.
    WhiteTemperatureDragged(ColorTemperature),
    /// Шкала оттенка тянется пальцем: меняется только оттенок.
    WhiteTintDragged(Tint),
    /// Исполнитель не доставил команду «взять» (очередь полна, движка нет): для человека это отказ.
    WhiteTakeNotDelivered,
    /// Исполнитель не доставил команду «следить» (очередь полна, движка нет): вибрация «ошибка». «Phone» не
    /// трясётся: это не её отказ (источник ничего не отвечал).
    WhiteFollowNotDelivered,
    /// Рендер потерял спрос на прибор (экран UI переустановлен, 14h): экран шлёт запрос заново.
    ScopeDemandLost,

    // ----- Ручная выдержка и ISO (сессия 08e). Истина у движка (`ManualExposureFacts`). -----
    /// Тап по капле выдержки у затвора (`PHOTO`) или по капсуле выдержки (`CALIBRATE`).
    ManualExposureButtonTapped,
    /// Долгое нажатие на каплю или капсулу выдержки: мгновенный сброс обеих осей в `AUTO`.
    ManualExposureButtonLongPressed,
    /// Шкала выдержки сдвинута пальцем до `ExposureTime` (включает ручную ось выдержки).
    ManualShutterDragged(ExposureTime),
    /// Шкала ISO сдвинута пальцем до `Iso` (включает ручную ось ISO).
    ManualIsoDragged(Iso),
    /// Кнопка `Auto` шкалы выдержки: вернуть выдержку в `Auto`, не трогая ISO.
    ManualShutterAutoTapped,
    /// Кнопка `Auto` шкалы ISO: вернуть ISO в `Auto`, не трогая выдержку.
    ManualIsoAutoTapped,

    // ----- Настройки приложения (16, решения 346–357). Значений экран не хранит: берёт из снимка. -----
    /// Новый снимок настроек (при старте и после каждого принятого изменения).
    SettingsFactsChanged(std::sync::Arc<settings_contract::SettingsSnapshot>),
    /// Приложение сообщило, нужен ли значок «Debug»: по ДЕЙСТВУЮЩИМ тумблерам журнала и сцены (закреп запуска поверх
    /// выбора человека), которых в снимке нет. Приходит вместе с первым снимком и при каждой смене.
    DebugBadgeFactChanged(crate::settings_view::DebugBadgeVisibility),
    /// Приложение сообщило ДЕЙСТВУЮЩЕЕ положение тумблера «Pause Preview» (закреп запуска `pause_preview` поверх выбора
    /// человека; в снимке настроек закрепа нет). Приходит вместе с первым снимком и при каждой смене. Пока факта нет,
    /// экран паузу ради раздачи не просит.
    PausePreviewFactChanged(settings_contract::PausePreviewSwitch),
    /// Владелец отверг изменение: на экране остаётся значение снимка, пользователь получает «отказ» хаптикой.
    SettingRejected(settings_contract::SettingRejected),
    /// При старте приложение вернуло запомненные поля съёмки (один раз).
    ShootingRestored(settings_contract::RestoredShooting),
    /// Строка страницы настроек открывает подстраницу.
    SettingsPagePushed(crate::settings_view::SettingsPage),
    /// Строка страницы настроек просит изменить значение (экран шлёт его владельцу и ждёт снимок).
    SettingChangeRequested(settings_contract::SettingChange),
    /// «‹» в шапке страницы: на уровень выше, с главной — к камере.
    SettingsBackRequested,
    /// Тап по интерактивному значению слайдера в настройках: открыть системную клавиатуру.
    SettingsSliderKeyboardRequested(crate::settings_page::SliderTarget),
    /// Строка в `Settings → Video` просит открыть системный Android SAF-пикер папки / USB OTG.
    SafPickerRequested(crate::settings_page::SafPickerTarget),
    /// Касание строки «Clear Journals» на странице `Debug`: первое взводит подтверждение, второе в пределах срока
    /// отправляет приложению намерение очистки (`Effect::ClearFlightRecorderJournals`).
    ClearJournalsTapped,
    /// Касание строки «Clear Scenes» на странице `Debug`: то же двойное касание, намерение —
    /// `Effect::ClearRawScenes`. Взведённая «Clear Journals» при этом отпускается.
    ClearScenesTapped,
    /// Касание тумблера «Share Scenes» на странице `Debug`: положение меняется сразу (выбор человека), приложению
    /// уходит `Effect::SetSceneSharing`. Это состояние экрана, не настройка.
    SceneSharingTapped,
    /// Приложение сообщило положение тумблера «Share Scenes», которого этот экран не выбирал: раздачу включили до
    /// экрана (закреп запуска `lan_share.start: on`) или экран поставлен заново при живой раздаче. Положение меняет
    /// только нажатие ИЛИ эта просьба приложения; эффекта она не рождает (приложение уже знает положение).
    SceneSharingSwitchRestored(crate::settings_view::SceneSharingSwitch),
    /// Приложение сообщило, что на самом деле со службой раздачи сцен. Положение тумблера факт не меняет; при
    /// выключенном тумблере он игнорируется (правило — в `settings_view::scene_sharing`).
    SceneSharingStatusChanged(crate::settings_view::SceneSharingStatus),
    /// Приложение поставило запрос SAF-пикера в очередь и выдало ему монотонный номер.
    SafDirectoryRequestIssued {
        id: SafPickRequestId,
        target: crate::settings_page::SafPickerTarget,
    },
    /// Запрос SAF-пикера не удалось отправить на платформу (нет Activity / очередь полна).
    SafDirectoryRequestNotSent,
    /// Результат выбора каталога из Android SAF-пикера (`Selected / Cancelled / Unavailable`).
    SafDirectoryPicked(SafPickResult),

    // ----- Режим VIDEO, QuickTake и пресеты выдержки (сессия 10). -----
    /// Снимок фактов видео без номера и водяного знака: верится целиком. Только для стендов и golden-кадров без
    /// службы видеозаписи; продукт шлёт [`ScreenAction::VideoRecorderUpdated`].
    VideoFactsChanged(crate::video::VideoFacts),
    /// Порция обновлений службы видеозаписи за кадр: события по порядку (исходы команд, концы записи) и свежий
    /// снимок с водяным знаком команд.
    VideoRecorderUpdated(crate::video::VideoRecorderUpdate),
    /// Исполнитель поставил видеокоманду в очередь (номер) или не смог (причина). Приходит в том же кадре, что
    /// эффект `Effect::Video`, в порядке эффектов.
    VideoCommandSubmitted {
        kind: crate::video::VideoCommandKind,
        submission: crate::video::VideoCommandSubmission,
    },
    /// Тап по верхней плашке формата видео (`4K · 60 · LOG`): открыть или закрыть поповер.
    VideoFormatPillTapped,
    /// Выбор разрешения в верхнем поповере формата.
    VideoResolutionSelected(video_contract::VideoResolution),
    /// Выбор частоты кадров в верхнем поповере формата.
    VideoFpsSelected(video_contract::VideoFps),
    /// Выбор цветового профиля в верхнем поповере формата.
    VideoColorProfileSelected(video_contract::VideoColorProfile),
    /// Переключение `View Assist` (`FlatLog ↔ Rec709Preview`) в поповере или меню Controls.
    VideoViewAssistToggled,
    /// Тап по боковой кнопке `Pause / Resume` во время записи.
    VideoPauseResumeTapped { at: MonotonicNanos },
    /// Тап по боковой кнопке `Photo` во время активной видеозаписи (`VD9`).
    VideoStillShutterTapped { at: MonotonicNanos },
    /// Выбор быстрого чипа выдержки в карточке `Выдержка + ISO` режима `VIDEO` (`A3`).
    ManualShutterPresetSelected(crate::video::ShutterPreset),
    /// Старт удержания затвора в `PHOTO` для QuickTake.
    QuickTakeBegan { at: MonotonicNanos },
    /// Горизонтальный сдвиг пальца в сторону замка во время удержания QuickTake.
    QuickTakeDragged { delta_x_pt: f64, at: MonotonicNanos },
    /// Палец отпущен после удержания QuickTake.
    QuickTakeEnded { at: MonotonicNanos },
    /// Жест QuickTake отменён системой.
    QuickTakeCancelled,
    /// Обновление флагов видео-помощников (`VA6`: MF / Zebra / Peaking).
    VideoAssistantOverlaysChanged(video_contract::VideoAssistantFlags),
    /// Факты стабилизатора для индикатора уровня в VIDEO Horizon (покадровые или при изменении). `None` — фактов
    /// больше нет (рендер потерян, превью не взведено): дебаунс сбрасывается, линия пропадает. Вне
    /// «VIDEO + Horizon» действие игнорируется. Момент `at` нужен для удержания дебаунса (часов в редьюсере нет).
    VideoHorizonFactsChanged {
        facts: Option<crate::level_horizon::VideoHorizonFacts>,
        at: MonotonicNanos,
    },
}
