//! Граница движка с платформой: трейт [`CameraBackend`] и события бэкенда.
//!
//! Правило потоков: бэкенд создаётся фабрикой **на потоке камеры** и живёт только там, поэтому
//! трейт не требует `Send` (объекты NDK не обязаны быть переносимыми). Методы вызывает только
//! движок и только с этого потока; они могут блокировать (NDK `openCamera` и
//! `createCaptureSession` синхронны и занимают сотни миллисекунд) — это допустимо, потому что
//! поток камеры никто не ждёт (инвариант 4 README).
//!
//! Асинхронное (отключение устройства, ошибки HAL, результаты запросов, свобода камеры)
//! бэкенд отдаёт через [`BackendEventSink`]. Колбэки NDK приходят на чужих потоках binder,
//! поэтому `deliver` никогда не блокирует и ничего не ждёт.
//!
//! Поколения ([`DeviceGeneration`], [`SessionGeneration`]) выдаёт движок при каждом открытии
//! и конфигурации. Бэкенд ставит их на события, а движок отбрасывает события прошлых
//! устройств и сессий (и считает их): запоздалое «отключено» от закрытого устройства
//! не должно убить новое.

use std::sync::Arc;

use camera_contract::availability::CameraUnavailableReason;
use camera_contract::capabilities::CameraDescriptor;
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber};
use camera_contract::control::CaptureIntent;
use camera_contract::flash::FlashShotId;
use camera_contract::ids::CameraId;
use camera_contract::raw_format::RawFormat;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ConfiguredStream, ReadoutAspect, ResolvedStream, TargetFrameRate};
use camera_contract::three_a::{BurstId, ExposureBracket, FlickerProtectionSetting, PointRequestId, RequestOrigin};
use serde::Serialize;

use crate::backend_secondary::SecondarySupport;
use crate::backend_standby::StandbySupport;
use crate::request_controls::{AfTrigger, RequestControls};

/// Поколение открытого устройства. Растёт на каждое `open_device`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct DeviceGeneration(pub u64);

/// Поколение сессии. Растёт на каждое `configure_session`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct SessionGeneration(pub u64);

/// Сбой вызова платформы, который не укладывается в смысловые варианты: код и контекст
/// сохраняются для отчёта, а не теряются.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{operation}: код {code}: {detail}")]
pub struct BackendFailure {
    /// Что вызывали (например, `ACameraManager_getCameraIdList`).
    pub operation: &'static str,
    /// Код платформы (`camera_status_t`, `media_status_t`); 0, если кода нет.
    pub code: i32,
    pub detail: String,
}

/// Почему не открылось устройство.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum OpenFailure {
    /// Камера недоступна по понятной причине (занята, нет разрешения, запрещена политикой…).
    #[error("камера недоступна: {}", reason.name())]
    Unavailable { reason: CameraUnavailableReason },
    #[error(transparent)]
    Backend(BackendFailure),
}

/// Что из режима потока бэкенд не может дать на этой камере.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum UnsupportedStream {
    #[error("формат {} не предлагается камерой", format.name())]
    FormatNotOffered { format: RawFormat },
    #[error("вырезка {readout:?} недоступна на этой камере")]
    ReadoutNotAvailable { readout: ReadoutAspect },
    #[error("частота {} к/с недостижима известными рычагами", requested.frames_per_second())]
    FrameRateNotAchievable { requested: TargetFrameRate },
}

impl UnsupportedStream {
    /// Метка причины для журнала («чёрного ящика»): `snake_case`, значения стабильны (схема v1).
    pub fn journal_label(&self) -> &'static str {
        match self {
            UnsupportedStream::FormatNotOffered { .. } => "format_not_offered",
            UnsupportedStream::ReadoutNotAvailable { .. } => "readout_not_available",
            UnsupportedStream::FrameRateNotAchievable { .. } => "frame_rate_not_achievable",
        }
    }
}

/// Почему не сконфигурировалась сессия.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ConfigureFailure {
    /// Устройство отключилось во время конфигурации (вытеснение на `Configuring`).
    #[error("устройство отключилось во время конфигурации")]
    DeviceDisconnected,
    /// Бэкенд заранее знает, что режим невозможен.
    #[error(transparent)]
    Unsupported(UnsupportedStream),
    /// HAL отверг комбинацию потоков (`ACAMERA_ERROR_STREAM_CONFIGURE_FAIL`).
    #[error("HAL отверг конфигурацию потоков: {detail}")]
    RejectedByHal { detail: String },
    #[error(transparent)]
    Backend(BackendFailure),
}

impl ConfigureFailure {
    /// Метка причины для журнала («чёрного ящика»): `snake_case`, значения стабильны (схема v1).
    /// Подробности (`detail` HAL, коды бэкенда) в журнал не идут: метка — `&'static str`, без аллокаций.
    pub fn journal_label(&self) -> &'static str {
        match self {
            ConfigureFailure::DeviceDisconnected => "device_disconnected",
            ConfigureFailure::Unsupported(unsupported) => unsupported.journal_label(),
            ConfigureFailure::RejectedByHal { .. } => "rejected_by_hal",
            ConfigureFailure::Backend(_) => "backend_failure",
        }
    }
}

/// Почему не принят повторяющийся запрос.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RequestFailure {
    #[error("устройство отключилось")]
    DeviceDisconnected,
    /// Сессии нет или она уже закрыта (вызов не в том состоянии — ошибка движка).
    #[error("нет активной сессии")]
    NoSession,
    #[error(transparent)]
    Backend(BackendFailure),
}

/// Может ли бэкенд прямо сейчас исполнить снимок со вспышкой ([`CameraBackend::flash_still_support`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlashStillSupport {
    /// Может: идёт обычная последовательность (предвспышка, пауза, разовый запрос).
    Supported,
    /// Не может, и ждать нечего. `reason` — объяснение бэкенда для лога: итог снимка несёт только
    /// [`camera_contract::flash::FlashStillFailure::RefusedByBackend`].
    Refused { reason: String },
}

/// Код ошибки устройства из `ACameraDevice_ErrorStateCallback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "code")]
pub enum DeviceErrorKind {
    CameraInUse,
    MaxCamerasInUse,
    CameraDisabled,
    CameraDevice,
    CameraService,
    Unknown(i32),
}

/// Свободна ли камера для открытия (`ACameraManager_AvailabilityCallbacks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraAvailability {
    Available,
    Unavailable,
}

/// Почему запрос кадра провалился (`ACameraCaptureFailure::reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFailureReason {
    /// Ошибка HAL на этом кадре.
    Error,
    /// Запрос сброшен (`abortCaptures`, остановка сессии).
    Flushed,
}

/// Асинхронное событие бэкенда.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum BackendEvent {
    /// `onDisconnected`: камеру отняли (вытеснение), отозвали разрешение или её отключили.
    DeviceDisconnected { device: DeviceGeneration },
    /// `onError`: серьёзная ошибка устройства или службы.
    DeviceError {
        device: DeviceGeneration,
        error: DeviceErrorKind,
    },
    /// Сессия закрыта (своим закрытием, новой сессией или отключением устройства).
    SessionClosed { session: SessionGeneration },
    /// Результат запроса пришёл целиком (`onCaptureCompleted`).
    CaptureCompleted {
        session: SessionGeneration,
        result: CaptureResultMeta,
    },
    /// Запрос кадра провалился (`onCaptureFailed`).
    CaptureFailed {
        session: SessionGeneration,
        frame_number: FrameNumber,
        reason: CaptureFailureReason,
    },
    /// Тёплая камера отдала первый результат кадра: она готова к повышению (13b). Редкое событие
    /// (один раз на сессию), не событие потока кадров. Результатов кадров тёплой бэкенд не шлёт.
    StandbyStreaming { session: SessionGeneration },
    /// Вторичная камера (`Dual-Cam`) отдала первый результат кадра (редкое событие раз на сессию).
    SecondaryStreaming { session: SessionGeneration },
    /// Камера стала свободной или занятой для приложения.
    CameraAvailability {
        camera: CameraId,
        availability: CameraAvailability,
    },
}

impl BackendEvent {
    /// Частое событие потока (результаты **повторяющегося** запроса), а не редкое событие.
    ///
    /// Получатель вправе вытеснять частые события при переполнении (со счётчиком), а редкие —
    /// никогда. Результаты разовых запросов (триггер фокуса, кадры серии) —
    /// **редкие**: такой результат единственный на свой запрос, его потеря ломает тап или
    /// серию без возможности понять почему (сессия 08). Их мало: десятки, а не 60 в секунду.
    pub fn is_capture_stream_event(&self) -> bool {
        match self {
            BackendEvent::CaptureCompleted { result, .. } => matches!(
                result.three_a.origin,
                // `Unknown` — тоже частое: если бэкенд не опознаёт запросы вообще, поток таких
                // результатов шёл бы 60 раз в секунду в ящик без лимита.
                RequestOrigin::Repeating | RequestOrigin::Unknown
            ),
            BackendEvent::CaptureFailed { .. } => true,
            _ => false,
        }
    }
}

/// Получатель событий бэкенда. Реализует движок (почтовый ящик потока камеры)
/// или тест. `deliver` обязан вернуться сразу: его зовут колбэки NDK на потоках binder.
pub trait BackendEventListener: Send + Sync {
    fn deliver(&self, event: BackendEvent);
}

/// Ручка, через которую бэкенд отдаёт события. Дёшево клонируется.
#[derive(Clone)]
pub struct BackendEventSink {
    listener: Arc<dyn BackendEventListener>,
}

impl BackendEventSink {
    pub fn new(listener: Arc<dyn BackendEventListener>) -> Self {
        Self { listener }
    }

    pub fn deliver(&self, event: BackendEvent) {
        self.listener.deliver(event);
    }
}

impl std::fmt::Debug for BackendEventSink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("BackendEventSink")
    }
}

/// Фабрика бэкенда: вызывается один раз **на потоке камеры** с ручкой событий.
pub type BackendFactory =
    Box<dyn FnOnce(BackendEventSink) -> Result<Box<dyn CameraBackend>, BackendFailure> + Send + 'static>;

/// Платформенная реализация камеры: Camera2 NDK (`camera-android`) или fake для тестов.
///
/// Контракт для реализаций:
/// * вызовы приходят только с потока камеры, по одному;
/// * `open_device` при уже открытом устройстве сначала закрывает старое (движок так не делает,
///   но реализация не должна течь);
/// * `close_session` и `close_device` идемпотентны: без сессии/устройства — no-op;
///   `close_device` закрывает и сессию;
/// * после `close_device` события этого поколения больше не приходят или приходят
///   с прежним поколением (движок их отбросит);
/// * ни один метод не паникует на отказе платформы — отказ возвращается вариантом.
pub trait CameraBackend {
    /// Каталог камер, видимых приложению, с возможностями. Роли назначает движок.
    fn load_catalog(&mut self) -> Result<Vec<CameraDescriptor>, BackendFailure>;

    /// Открыть устройство; события устройства помечать `generation`.
    fn open_device(&mut self, camera: &CameraId, generation: DeviceGeneration) -> Result<(), OpenFailure>;

    /// Создать сессию под поток на открытом устройстве; события помечать `generation`.
    /// Возвращает, каким рычагом бэкенд просил частоту.
    fn configure_session(
        &mut self,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure>;

    /// Поставить (или заменить) повторяющийся запрос с этими намерением и планом управления.
    /// Результаты его кадров помечаются `RequestOrigin::Repeating`.
    ///
    /// `ticket` — номер запроса (FR40), присвоенный движком только для этой отправки. Бэкенд запоминает его рядом
    /// с меткой экспозиции и возвращает эхом в `ThreeAResultState::request_ticket` каждого кадра этого запроса.
    /// Номер не входит в сам запрос к платформе и не меняет её поведения; при отказе бэкенд его не запоминает.
    fn set_repeating_request(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure>;

    /// Отправить **один** запрос с триггером автофокуса поверх идущего повторяющегося
    /// (`ACameraCaptureSession_capture`). Тот же рычаг частоты и вендорские ключи, что у потока.
    /// Результат этого кадра помечается `RequestOrigin::FocusTrigger { request }`.
    fn submit_focus_trigger(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        trigger: AfTrigger,
        request: PointRequestId,
    ) -> Result<(), RequestFailure>;

    /// Отправить серию запросов (`ACameraCaptureSession_capture` с N запросами) поверх
    /// повторяющегося: кадр `i` — с экспозицией `bracket.frames()[i]` (`ExposurePlan::Sensor`),
    /// фокус — из `base`. Результаты помечаются `RequestOrigin::Burst { burst, index }`.
    fn submit_bracket(
        &mut self,
        intent: CaptureIntent,
        base: &RequestControls,
        bracket: &ExposureBracket,
        burst: BurstId,
    ) -> Result<(), RequestFailure>;

    /// Сможет ли бэкенд исполнить снимок со вспышкой на идущем потоке. Движок спрашивает при принятии команды,
    /// ДО фонарика предвспышки: при отказе снимок получает итог сразу, а не после замеров впустую.
    /// Метод ничего не отправляет и не меняет. Камера телефона исполняет всегда (умолчание); отказывает тот,
    /// кому взять кадр со вспышкой неоткуда (проигрыватель записи).
    fn flash_still_support(&mut self) -> FlashStillSupport {
        FlashStillSupport::Supported
    }

    /// Отправить ОДИН разовый запрос со вспышкой поверх повторяющегося (14d):
    /// `controls.flash` = [`FlashControl::Single`], экспозиция — `ExposurePlan::Sensor`.
    /// Ключи частоты и вендорские — как в любом запросе (ключи HAL липкие). Результат
    /// помечается `RequestOrigin::FlashStill { shot }`.
    fn submit_flash_still(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        shot: FlashShotId,
    ) -> Result<(), RequestFailure>;

    /// Остановить повторяющийся запрос; сессия остаётся.
    fn stop_repeating(&mut self) -> Result<(), RequestFailure>;

    /// Сбросить все поставленные в очередь и выполняющиеся запросы сессии (`ACameraCaptureSession_abortCaptures`),
    /// чтобы последующий `set_repeating_request` пошёл в освободившийся конвейер без ожидания длинных кадров.
    fn abort_captures(&mut self) -> Result<(), RequestFailure>;

    /// Защита от мерцания для следующих запросов: бэкенд строит по ней режим подавления полос HAL
    /// (ANTIBANDING). Движок зовёт перед каждым `set_repeating_request`, поэтому метод идемпотентен и
    /// ничего не отправляет сам. По умолчанию (бэкенды без такого ключа) — ничего.
    fn set_flicker_protection(&mut self, _setting: FlickerProtectionSetting) {}

    /// Закрыть сессию, если есть.
    fn close_session(&mut self);

    /// Закрыть устройство (и сессию), если открыто.
    fn close_device(&mut self);

    /// Тёплая камера (13b). По умолчанию — [`StandbySupport::Unsupported`]: бэкенды без неё
    /// (`DeadBackend`, Android до своей очереди) остаются как были.
    fn standby(&mut self) -> StandbySupport<'_> {
        StandbySupport::Unsupported
    }

    /// Одновременная вторичная камера для `Dual-Cam` (`VD17`). По умолчанию не поддерживается.
    fn secondary(&mut self) -> SecondarySupport<'_> {
        SecondarySupport::Unsupported
    }
}
