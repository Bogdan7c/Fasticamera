//! Команды движку (intent-методы [`crate::CameraHandle`]) и их явные итоги.

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::catalog::TargetUnavailable;
use camera_contract::control::{
    CaptureIntent, ExposureBias, ExposureTime, ManualControl, ManualExposureAdjustment, OpticalStabilizationControl,
    WhiteBalanceSetting,
};
use camera_contract::dual_cam::DualCamCommandRequest;
use camera_contract::flash::{FlashShotId, VideoRecordingActivity, VideoTorchMode};
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::stream::StreamMode;
use camera_contract::three_a::{
    ExposureBracket, FlickerProtectionSetting, LowLightPriority, MotionShutterCap, SensorPoint, ThreeAProfile,
    VideoAutoLowLightFps,
};
use camera_contract::white::{WhiteAdjustment, WhiteSourceId, WhiteTransition};
use camera_contract::zoom::{StandbyPolicy, VideoLensLockPolicy};

use serde::Serialize;

use crate::backend::UnsupportedStream;
use crate::streaming_pause::StreamingPause;
use crate::white::{WhiteFollowPause, WhiteFollowSpeed, WhiteResumeRule};

/// Номер команды: выдаётся при отправке, по нему итог находится в событиях.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct CommandId(pub u64);

/// Команда движку. Каждая меняет **желаемое** состояние; движок сам доводит до него
/// реальное, в том числе после вытеснения (решение 39).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CameraCommand {
    /// Хотим эту камеру открытой.
    Open {
        target: CameraTarget,
    },
    /// Хотим этот режим потока на желаемой камере.
    Configure {
        mode: StreamMode,
    },
    /// Хотим, чтобы шёл повторяющийся запрос.
    StartStreaming {
        intent: CaptureIntent,
    },
    StopStreaming,
    /// Перейти на камеру другой роли, сохранив режим и поток.
    SwitchTo {
        role: LensRole,
    },
    /// Ручные параметры целиком (домен 08). Диапазоны проверяются по текущей камере; поправки —
    /// событием `ControlsAdjusted` и в снимке, а не молча.
    ApplyControls {
        controls: ManualControl,
    },
    /// Точечная правка выдержки или ISO (сессия 08e): меняет только одну ось (или сбрасывает обе в `Auto`),
    /// не трогая фокус, EV и вторую ось.
    AdjustExposure {
        adjustment: ManualExposureAdjustment,
    },
    /// Тап: однократный фокус и замер в точке (iOS: жёлтый квадрат). Номер тапа — номер
    /// этой команды (`PointRequestId` = `CommandId`). Снимает блокировку AE/AF.
    FocusAndExposeAt {
        point: SensorPoint,
    },
    /// Долгий тап: фокус и замер в точке, затем блокировка AE/AF до снятия или смены камеры.
    LockFocusAndExposureAt {
        point: SensorPoint,
    },
    /// Вернуться к непрерывному фокусу и замеру по всему кадру, сняв блокировку.
    ResetPointOfInterest,
    /// Компенсация экспозиции (iOS: ползунок «солнце» рядом с точкой).
    SetExposureBias {
        bias: ExposureBias,
    },
    /// Профиль автоматики (V6).
    SetThreeAProfile {
        profile: ThreeAProfile,
    },
    /// Серия с брекетингом поверх идущего потока (V10). Итог — событие `BracketCaptured`.
    CaptureBracket {
        bracket: ExposureBracket,
    },
    /// Снимок со вспышкой `shot` (14d): предвспышка, пауза, разовый запрос со вспышкой.
    /// Итог — ровно одно событие `FlashStillFinished` на каждую команду, дошедшую до движка
    /// (в том числе на отказ: он приходит и как `CommandHandled`, и как итог снимка).
    CaptureFlashStill {
        shot: FlashShotId,
    },
    /// Белая рукой (кнопка света, шкала). Рука сильнее источника: ожидающая заявка отменяется. Белая живёт
    /// вне желаемого состояния: `Close`, `ApplyControls` и `SwitchTo` её не трогают. Прижим к пределам виден
    /// событием `ControlsAdjusted` и статусом.
    SetWhite {
        setting: WhiteBalanceSetting,
        transition: WhiteTransition,
    },
    /// Правка ОДНОЙ оси белой рукой (шкала под пальцем, WB31). Вторую ось владелец берёт у **своей** действующей
    /// белой в момент применения, а не у экрана: экран, чьи факты отстали на кадр, не затрёт её старым числом.
    /// Дальше всё как у `SetWhite`: происхождение «ручное», прижим к пределам, отмена ожидающей заявки.
    AdjustWhite {
        adjustment: WhiteAdjustment,
        transition: WhiteTransition,
    },
    /// Взять белую у источника (долгое нажатие, кнопка «Телефон»). Нужен идущий поток. Итог заявки — событие
    /// `WhiteRequestFinished`, белая прежняя до принятия ответа.
    TakeWhite {
        source: WhiteSourceId,
        transition: WhiteTransition,
    },
    /// Правило возобновления белого (WB36): выбор человека, который сильнее умолчания конфига и запоминается
    /// между запусками. Работает без потока и в фоне; белую, переход и ожидающую заявку не трогает, действует со
    /// следующего возобновления. Итог: `Accepted` или `AlreadyInState` (именно это правило человек уже выбирал).
    SetWhiteResumeRule {
        rule: WhiteResumeRule,
    },
    /// Следить за белым источника (кнопка «Auto», WB44). Работает без потока и в фоне: следить начнёт первый кадр.
    /// Выключают слежение `SetWhite`, `AdjustWhite` и принятая `TakeWhite`. Выбор запоминается. Итог: `Accepted`
    /// или `AlreadyInState` (за этим источником уже следим).
    FollowWhite {
        source: WhiteSourceId,
    },
    /// Скорость слежения за белым (WB45, WB56): выбор человека, сильнее конфига и запоминается. Сам режим не
    /// включает; действует со следующего переезда белой. Итог: `Accepted` или `AlreadyInState`.
    SetWhiteFollowSpeed {
        speed: WhiteFollowSpeed,
    },
    /// Пауза слежения за белым (14n, решение 289): экран ставит её, пока открыта секция CALIBRATE, и снимает при
    /// закрытии. Уровневая команда: повтор того же значения безвреден. Работает без потока и в фоне; режим «Auto»
    /// остаётся включённым и запомненным, память не пишется, уже начатый переезд заканчивается. Не зависит от
    /// блокировки AE/AF. Не запоминается между запусками. Итог: `Accepted` (значение сменилось) или
    /// `AlreadyInState`.
    SetWhiteFollowPause {
        pause: WhiteFollowPause,
    },
    /// Тёплая пауза потока (решение 350): пока открыта страница настроек, повторяющийся запрос стоит, а
    /// устройство и сессия остаются открытыми. Уровневая команда. Желаемое намерение потока, белую и точку
    /// интереса не трогает; не закрывает устройство (в отличие от `EnterBackground`) и не забывает намерение
    /// (в отличие от `StopStreaming`). Работает без потока и в фоне: значение запоминается, и открытая позже
    /// камера не начнёт стримить, пока паузу не снимут. Не запоминается между запусками. Итог: `Accepted`
    /// (значение сменилось) или `AlreadyInState`.
    SetStreamingPause {
        pause: StreamingPause,
    },
    /// Защита от мерцания ламп (решения 67, 77): «Выкл / 50 Гц / 60 Гц» на лету. Уровневая команда, работает
    /// без потока и в фоне; желаемое состояние камеры не меняет, но следующий запрос строится по новой защите
    /// (наш AE — кратность выдержки, вендорский — режим ANTIBANDING). Итог: `Accepted` или `AlreadyInState`.
    SetFlickerProtection {
        setting: FlickerProtectionSetting,
    },
    /// Политика снижения частоты кадров в темноте (сессия 08d): держать 60 к/с до порога ISO или
    /// раньше удлинять выдержку. Уровневая команда, работает без потока и в фоне. Итог: `Accepted` или `AlreadyInState`.
    SetLowLightPriority {
        priority: LowLightPriority,
    },
    /// Потолок авто-выдержки в фото-режиме (до какого значения автоэкспозиция имеет право растягивать кадр
    /// в темноте; не влияет на видео-режим). Значение ограничивается сверху `MAX_PHOTO_AUTO_SHUTTER_MS`.
    SetPhotoAutoMaxShutter {
        max_shutter: ExposureTime,
    },
    /// Пауза слежения нашего AE (сессия 08d): экран ставит её, пока открыта секция CALIBRATE, и снимает
    /// при закрытии. Уровневая команда, работает без потока и в фоне; выдержка и ISO держатся замороженными.
    SetExposurePause {
        pause: ExposureTrackingPause,
    },
    /// Автоматическое снижение частоты кадров в темноте для видео (`Off` по умолчанию).
    SetVideoAutoLowLightFps {
        setting: VideoAutoLowLightFps,
    },
    /// Потолок авто-выдержки видео ради резкости при движении (режимы стабилизации `Action` / `Horizon`).
    /// Уровневая команда, работает без потока и в фоне. Итог: `Accepted` или `AlreadyInState`.
    SetVideoMotionShutterCap {
        cap: MotionShutterCap,
    },
    /// Режим фонарика для видеозаписи (`Off` / `On` / `Auto` с защёлкой A3 на старте ролика).
    SetVideoTorchMode {
        mode: VideoTorchMode,
    },
    /// Идёт ли сейчас активная видеозапись (для оценки и удержания `VideoTorchMode::Auto`).
    SetVideoRecordingActivity {
        activity: VideoRecordingActivity,
    },
    /// Явное управление OIS объектива (`VendorDefault` / `Off` / `On`, сессия `video 07`).
    SetOpticalStabilization {
        control: OpticalStabilizationControl,
    },
    /// Блокировка переключения задних объективов во время активной видеозаписи (`Lock Camera`, `VD16`).
    SetVideoLensLock {
        policy: VideoLensLockPolicy,
    },
    /// Когда соседнюю камеру можно держать тёплой (RAW-сцена на высокой частоте это запрещает).
    SetStandbyPolicy {
        policy: StandbyPolicy,
    },
    /// Включить или выключить одновременную вторичную камеру для `Dual-Cam` (`VD17`).
    SetDualCam {
        request: DualCamCommandRequest,
    },
    /// Камера не нужна: закрыть и забыть желаемое.
    Close,
    /// Приложение ушло с переднего плана: отпустить камеру, желаемое сохранить.
    EnterBackground,
    /// Приложение снова на переднем плане: восстановить желаемое, счётчик попыток с нуля.
    EnterForeground,
    /// Пересоздать сессию потока (и тёплые/вторичную) при **неизменном** желаемом состоянии.
    /// Нужна, когда решение о потоке (CPU-чтение кадров) меняется, а режим камеры тот же. Запрещена
    /// во время видеозаписи; закрытая камера — `InvalidState(NothingToRestart)`.
    RestartStream,
}

impl CameraCommand {
    pub fn name(&self) -> &'static str {
        match self {
            CameraCommand::Open { .. } => "open",
            CameraCommand::Configure { .. } => "configure",
            CameraCommand::StartStreaming { .. } => "start_streaming",
            CameraCommand::StopStreaming => "stop_streaming",
            CameraCommand::SwitchTo { .. } => "switch_to",
            CameraCommand::ApplyControls { .. } => "apply_controls",
            CameraCommand::AdjustExposure { .. } => "adjust_exposure",
            CameraCommand::FocusAndExposeAt { .. } => "focus_and_expose_at",
            CameraCommand::LockFocusAndExposureAt { .. } => "lock_focus_and_exposure_at",
            CameraCommand::ResetPointOfInterest => "reset_point_of_interest",
            CameraCommand::SetExposureBias { .. } => "set_exposure_bias",
            CameraCommand::SetThreeAProfile { .. } => "set_three_a_profile",
            CameraCommand::CaptureBracket { .. } => "capture_bracket",
            CameraCommand::CaptureFlashStill { .. } => "capture_flash_still",
            CameraCommand::SetWhite { .. } => "set_white",
            CameraCommand::AdjustWhite { .. } => "adjust_white",
            CameraCommand::TakeWhite { .. } => "take_white",
            CameraCommand::SetWhiteResumeRule { .. } => "set_white_resume_rule",
            CameraCommand::FollowWhite { .. } => "follow_white",
            CameraCommand::SetWhiteFollowSpeed { .. } => "set_white_follow_speed",
            CameraCommand::SetWhiteFollowPause { .. } => "set_white_follow_pause",
            CameraCommand::SetStreamingPause { .. } => "set_streaming_pause",
            CameraCommand::SetFlickerProtection { .. } => "set_flicker_protection",
            CameraCommand::SetLowLightPriority { .. } => "set_low_light_priority",
            CameraCommand::SetPhotoAutoMaxShutter { .. } => "set_photo_auto_max_shutter",
            CameraCommand::SetExposurePause { .. } => "set_exposure_pause",
            CameraCommand::SetVideoAutoLowLightFps { .. } => "set_video_auto_low_light_fps",
            CameraCommand::SetVideoMotionShutterCap { .. } => "set_video_motion_shutter_cap",
            CameraCommand::SetVideoTorchMode { .. } => "set_video_torch_mode",
            CameraCommand::SetVideoRecordingActivity { .. } => "set_video_recording_activity",
            CameraCommand::SetOpticalStabilization { .. } => "set_optical_stabilization",
            CameraCommand::SetVideoLensLock { .. } => "set_video_lens_lock",
            CameraCommand::SetStandbyPolicy { .. } => "set_standby_policy",
            CameraCommand::SetDualCam { .. } => "set_dual_cam",
            CameraCommand::Close => "close",
            CameraCommand::EnterBackground => "enter_background",
            CameraCommand::EnterForeground => "enter_foreground",
            CameraCommand::RestartStream => "restart_stream",
        }
    }
}

/// Почему команда противоречит текущему желаемому состоянию.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InvalidStateReason {
    /// Нужна желаемая камера (`open`), а её нет.
    NoCameraRequested,
    /// Нужен режим потока (`configure`), а его нет.
    NoStreamModeRequested,
    /// Движок в окончательной ошибке и команд не исполняет.
    EngineFailed,
    /// Нужен идущий поток (тап, серия), а его нет.
    NotStreaming,
    /// Предыдущая серия ещё не завершена.
    BracketInProgress,
    /// Предыдущий снимок со вспышкой ещё не завершён.
    FlashInProgress,
    /// Задний объектив заблокирован политикой `Lock Camera` на время активной видеозаписи (`VD16`).
    RearLensLockedDuringRecording,
    /// Перезапускать нечего: сессии нет (камера закрыта, в фоне или режим не задан).
    NothingToRestart,
    /// Идёт видеозапись: пересоздание сессии оборвало бы кадры файла.
    RestartForbiddenDuringRecording,
}

/// Почему команду нельзя исполнить на этом телефоне.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum UnsupportedCommand {
    Target(TargetUnavailable),
    Stream(UnsupportedStream),
    /// Камера не умеет то, что нужно команде (фиксированный фокус для тапа, нет ручного
    /// сенсора для серии, нет блокировки AE…).
    ThreeA(UnsupportedThreeA),
}

/// Какой возможности 3A у текущей камеры нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedThreeA {
    /// Фокус фиксированный: тап меняет только замер, но фокусироваться нечем.
    FixedFocusLens,
    /// Нет `AF_MODE_AUTO` — однократный фокус по тапу невозможен.
    SingleShotFocus,
    /// Нет `aeLockAvailable`.
    ExposureLock,
    /// Нет ручного сенсора (`MANUAL_SENSOR`) — серия с экспозициями невозможна.
    ManualSensor,
    /// Полуавтомат (одна из ISO/выдержки ручная, другая авто) требует нашего AE — сессия 08a
    /// (решения 63, 66). До неё честный отказ, а не подмена «всё авто» или «всё вручную».
    SemiAutomaticExposure,
    /// В серии больше кадров, чем разрешает конфиг (`three_a.max_bracket_frames` — бюджет пула
    /// RAW-кадров). Добавлено сессией 08 к границе: честного другого варианта в итогах нет.
    BracketTooLong,
    /// У активной камеры нет вспышки (14d).
    FlashUnit,
    /// Снимок со вспышкой считается только нашим AE (решения 63, 158); при вендорском AE — отказ.
    FlashNeedsOwnExposure,
}

/// Итог команды. Не `bool`: «уже так», «невозможно» и «не в том состоянии» —
/// разные ответы для вызывающего (правило 6 `AGENTS.md`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CommandOutcome {
    /// Желаемое состояние изменено; движок доводит до него реальное.
    Accepted,
    /// Желаемое уже такое (например, повторный `open` той же камеры) — ничего не менялось.
    AlreadyInState,
    /// На этом телефоне невозможно (нет роли, формат не предлагается…). Желаемое не менялось.
    Unsupported(UnsupportedCommand),
    /// Противоречит текущему желаемому состоянию. Желаемое не менялось.
    InvalidState(InvalidStateReason),
}

/// Команду не удалось даже отправить. Тоже не `bool`: очередь полна (подождать)
/// и движок остановлен (бесполезно ждать) — разные ситуации.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CommandRejected {
    #[error("очередь команд камеры полна")]
    QueueFull,
    #[error("движок камеры остановлен")]
    EngineStopped,
}
