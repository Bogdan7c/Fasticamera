//! Намерения экрана наружу. Экран ничего не вызывает — эффекты исполняет приложение
//! (`fasticamera-app`): камеру, сервис снимка, хаптику, галерею и рендер.

use camera_contract::control::{ExposureBias, ManualExposureAdjustment, WhiteBalanceSetting};
use camera_contract::three_a::SensorPoint;
use camera_contract::white::{WhiteAdjustment, WhiteSourceId};
use camera_contract::zoom::LensIntent;
use look_contract::{CleanView, LookIntent};
use scope_contract::ScopeIntent;
use shell_contract::haptics::HapticPattern;
use shell_contract::text_input::TextPurpose;

use crate::layout::FramingIntent;
use crate::mode_behaviour::{ExposureTrackingHold, WhiteTrackingHold};
use crate::shutter::ShotRequest;

/// Команда композиции `Dual-Cam` PiP для потока рендера (платформенно-нейтральная).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DualCamRenderIntent {
    /// Включена ли одновременная композиция обеих камер.
    pub enabled: bool,
    /// Текущая геометрия, соотношение сторон и активный источник окна PiP.
    pub pip: video_contract::PipGeometry,
    /// Зеркалить ли фронтальную камеру по горизонтали в выходном файле (`FrontMirror::LikePreview`).
    pub mirror_front_in_output: bool,
}

/// Тип запускаемой видеозаписи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoRecordingKind {
    /// Обычная запись из режима `VIDEO`.
    Standard,
    /// Быстрая видеозапись удержанием из режима `PHOTO`.
    QuickTake,
}

/// Намерения экрана видеоподсистеме (исполняются адаптером приложения).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoScreenIntent {
    /// Начать запись видео (обычную или QuickTake).
    StartRecording(VideoRecordingKind),
    /// Поставить активную запись на паузу.
    PauseRecording,
    /// Возобновить запись после паузы.
    ResumeRecording,
    /// Остановить запись с явной причиной.
    StopRecording(video_contract::VideoStopReason),
    /// Сделать фото во время активной видеозаписи (`VD9`).
    CaptureVideoStill,
    /// Переключить превью `View Assist` для `ACEScct LOG`.
    SetViewAssist(video_contract::ViewAssistMode),
    /// Включить или выключить фонарик видео.
    SetTorch(video_contract::TorchVideoMode),
    /// Обновить слоты видео-помощников (`VA6`: MF / Zebra / Peaking).
    SetAssistantOverlays(video_contract::VideoAssistantFlags),
    /// (Пере)взвести превью видео под текущие настройки и сторону камеры (D1, P2): превью = будущий файл.
    /// Спецификацию служба собирает сама из контекста экрана; причина задаёт срочность (см. `PreviewArmCause`).
    ArmPreview(crate::video::PreviewArmCause),
    /// Снять взвод превью видео (выход из `VIDEO`): камера возвращается к состоянию до режима.
    DisarmPreview,
}

/// Кто породил видеокоманду: человек своим действием или автоматика экрана (сверка взвода, фоновая остановка).
///
/// Служба видеозаписи по нему решает, можно ли считать приложение видимым: только действие человека доказывает,
/// что экран перед глазами; автоматическая команда может прийти и в момент ухода в фон.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCommandOrigin {
    /// Действие человека (затвор, пауза, фото в видео, `View Assist`).
    UserAction,
    /// Команду выдала автоматика экрана: взвод превью, фонарик/помощники по настройкам, аварийная остановка.
    Automatic,
}

impl VideoScreenIntent {
    /// Источник команды (см. [`VideoCommandOrigin`]).
    pub const fn origin(&self) -> VideoCommandOrigin {
        match self {
            Self::StartRecording(_)
            | Self::PauseRecording
            | Self::ResumeRecording
            | Self::CaptureVideoStill
            | Self::SetViewAssist(_) => VideoCommandOrigin::UserAction,
            // Стоп по нажатию — действие человека; стоп по потере камеры и прочим причинам выдаёт сам экран.
            Self::StopRecording(video_contract::VideoStopReason::UserStopped) => VideoCommandOrigin::UserAction,
            Self::StopRecording(_)
            | Self::SetTorch(_)
            | Self::SetAssistantOverlays(_)
            | Self::ArmPreview(_)
            | Self::DisarmPreview => VideoCommandOrigin::Automatic,
        }
    }

    /// Вид команды без данных: по нему экран сопоставляет номер и исход с отправленным намерением.
    pub const fn kind(&self) -> crate::video::VideoCommandKind {
        use crate::video::VideoCommandKind;
        match self {
            Self::StartRecording(_) => VideoCommandKind::StartRecording,
            Self::PauseRecording => VideoCommandKind::PauseRecording,
            Self::ResumeRecording => VideoCommandKind::ResumeRecording,
            Self::StopRecording(_) => VideoCommandKind::StopRecording,
            Self::CaptureVideoStill => VideoCommandKind::CaptureVideoStill,
            Self::SetViewAssist(_) => VideoCommandKind::SetViewAssist,
            Self::SetTorch(_) => VideoCommandKind::SetTorch,
            Self::SetAssistantOverlays(_) => VideoCommandKind::SetAssistantOverlays,
            Self::ArmPreview(_) => VideoCommandKind::ArmPreview,
            Self::DisarmPreview => VideoCommandKind::DisarmPreview,
        }
    }
}

/// Намерение камере. Имена совпадают с методами `CameraHandle` (`camera-core/src/handle.rs`),
/// чтобы проводка в приложении была прямой.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScreenCameraIntent {
    /// `focus_and_expose_at`: тап. Снимает блокировку AE/AF сам (док `CameraCommand::FocusAndExposeAt`),
    /// поэтому отдельный сброс экрану не нужен.
    FocusAndExposeAt(SensorPoint),
    /// `lock_focus_and_exposure_at`: долгий тап.
    LockFocusAndExposureAt(SensorPoint),
    /// `reset_point_of_interest`: вернуть фокус и замер на весь кадр, сняв блокировку.
    ResetPointOfInterest,
    /// `set_exposure_bias`.
    SetExposureBias(ExposureBias),
    /// `set_white`: белое целиком рукой (кнопка света). Переход всегда мгновенный (`WhiteTransition::Immediate`).
    SetWhite(WhiteBalanceSetting),
    /// `adjust_white`: одна ось белого рукой (шкала); вторую ось держит движок.
    AdjustWhite(WhiteAdjustment),
    /// `take_white`: взять белое у источника (кнопка «Телефон», долгое нажатие по значку).
    TakeWhite(WhiteSourceId),
    /// `follow_white`: следить за белым источника (кнопка «Auto», WB44). Включённость слежения экран берёт из
    /// фактов; любое другое действие человека с белым выключает его на стороне движка.
    FollowWhite(WhiteSourceId),
    /// `set_white_follow_pause`: пауза слежения за белым на время раздела калибровки (решение 289). Экран эту
    /// команду НЕ выдаёт эффектом: он отвечает на запрос `ScreenState::white_tracking_hold()`, а приложение каждый
    /// кадр сверяет желание с принятым движком и строит это намерение само, пока разница не принята (уровень, а не
    /// событие). Вариант здесь лишь для того, чтобы порт камеры нёс его тем же словарём, что остальные намерения.
    HoldWhiteTracking(WhiteTrackingHold),
    /// `set_exposure_pause`: пауза автоэкспозиции на время CALIBRATE (08d). Та же модель уровня через
    /// `ScreenState::exposure_tracking_hold()`, не одноразовое событие.
    HoldExposureTracking(ExposureTrackingHold),
    /// `adjust_exposure`: точечная правка выдержки, ISO или сброс обеих осей в `Auto` (08e).
    AdjustExposure(ManualExposureAdjustment),
}

/// Намерение наружу. С сессии 13 не `Copy`: кадрирование несёт общий каталог зума (`Arc`).
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Команда камере.
    Camera(ScreenCameraIntent),
    /// Запрос снимка сервису съёмки.
    Capture(ShotRequest),
    /// Звук затвора: выдаётся в момент снимка вместе с `Capture` (при таймере — в момент срабатывания),
    /// а не при нажатии кнопки таймера. Исполняет приложение; отказ платформы — счётчик, не ошибка экрана.
    PlayShutterSound,
    /// Хаптика по таблице `haptics.md` (тики шкал играют сами элементы, не редьюсер).
    Haptic(HapticPattern),
    /// Открыть системную галерею.
    OpenSystemGallery,
    /// Где и какую часть сенсора рисовать видоискателем (решение 93). Рендер получает это
    /// через приложение.
    Viewfinder(FramingIntent),
    /// Какой объектив показывать (сессия 13): направление + коэффициент. Приложение кладёт намерение в ящик
    /// «последнее побеждает» (`LensIntentChannel`), а НЕ в очередь команд камеры: промежуточные значения колеса
    /// и щипка не должны копиться. Экран не выбирает камеру — это делает движок с гистерезисом.
    Lens(LensIntent),
    /// Намерение по виду картинки и пресетам (решение 178). Исполнитель эффектов на потоке рендера отдаёт его
    /// библиотеке пресетов, шлёт новый вид рендеру и просит записать файл; экран к ним не прикасается.
    Look(LookIntent),
    /// Показать или скрыть цветовой прибор (решения 183, 188–190). Исполнитель шлёт его рендеру командой
    /// видоискателя; экран приборы не считает и не рисует, а запрос держит, пока открыт его раздел (виджет — 14b).
    Scopes(ScopeIntent),
    /// «Чистяк»: показать основу без вида или вернуть правки (решение 189). Идемпотентно: экран шлёт только
    /// смену, повторных `ShowBase` без `ShowEdited` между ними не бывает.
    CleanView(CleanView),
    /// Попросить у оболочки короткий текст (имя пресета, решение 197). Номер запроса выдаёт приложение (брокер
    /// ввода) и возвращает экрану действием `TextRequestIssued`; ответ придёт действием `TextInputFinished`.
    /// Если запрос не удалось отправить — действие `TextRequestNotSent`.
    /// Изменение настройки: владелец (приложение) проверит, применит и пришлёт новый снимок (решение 346).
    Settings(settings_contract::SettingChange),
    /// Живое состояние съёмки (aspect, RAW, EV) изменил пользователь: приложение сохранит только те поля, у которых
    /// включено «Сохранять …» (решение 348).
    RememberShooting(settings_contract::ShootingMemory),
    /// Открыть системный SAF-пикер папки или съёмного USB OTG накопителя (`VD15`).
    RequestSafDirectory {
        target: crate::settings_page::SafPickerTarget,
        initial_tree_uri: Option<String>,
    },
    /// Очистить закрытые журналы «чёрного ящика» (подтверждено двойным касанием на странице `Debug`). Исполняет
    /// приложение (владелец журнала); идущий журнал очистка не трогает (FR19). Ответа экран не ждёт.
    ClearFlightRecorderJournals,
    /// Очистить записанные RAW-сцены (подтверждено двойным касанием «Clear Scenes» на странице `Debug`). Исполняет
    /// приложение (владелец сцен); идущая сцена очисткой не трогается. Ответа экран не ждёт.
    ClearRawScenes,
    /// Включить или выключить раздачу RAW-сцен по сети: просьба приложению (владельцу службы). Ответ придёт фактом
    /// `ScreenAction::SceneSharingStatusChanged`, ждать его экран не обязан.
    SetSceneSharing(crate::settings_view::SceneSharingSwitch),
    /// Отпустить постоянное право SAF на каталог: он перестал быть местом записи или выбран и не принят.
    /// Адрес — `String`, а не `UriRef`: право нужно отпустить и у адреса, который экран не смог разобрать.
    /// Исполнитель ставит команду платформе и повторяет её, если очередь была занята; экран исхода не ждёт.
    ReleaseSafGrant { tree_uri: String },
    /// Обновить геометрию, свап, форму и зеркалирование `Dual-Cam` PiP в рендере (живой канал геометрии:
    /// включение и выключение режима идёт только взводом превью — `ArmPreview` с `Dual-Cam` в спецификации).
    UpdateDualCamRender(DualCamRenderIntent),
    /// Намерение видеорежима и QuickTake (рекордер, фонарик, View Assist, VA6).
    Video(VideoScreenIntent),
    RequestText {
        /// Для чего текст (платформа выбирает заголовок диалога).
        purpose: TextPurpose,
        /// Что подставить в поле при показе (пусто — пустое поле).
        initial_text: String,
    },
}
