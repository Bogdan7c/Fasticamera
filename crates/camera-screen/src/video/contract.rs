//! Контракт управления видеозаписью «экран ↔ рекордер» (переделка сессии 11).
//!
//! Экран не вызывает рекордер напрямую и не узнаёт результат «в момент постановки в очередь». Контракт такой:
//! 1. Экран отдаёт намерение ([`crate::VideoScreenIntent`]); приложение ставит его в очередь долгоживущей службы и
//!    сразу возвращает [`VideoCommandSubmission`]: команда получила номер [`VideoCommandId`] или отклонена
//!    (служба закрыта, рекордера нет). Это НЕ «исполнено».
//! 2. Служба исполняет команды по порядку и сообщает исход каждой событием [`VideoRecorderEvent::CommandFinished`]
//!    с тем же номером: принято / отказ / сбой с типизированной причиной [`VideoCommandProblem`].
//! 3. Конец записи (по кнопке или автоматически: USB выдернули, место кончилось, перегрев, уход в фон) — отдельное
//!    событие [`VideoRecorderEvent::RecordingEnded`] с причиной [`RecordingEndCause`] и итогом сохранения.
//! 4. События идут упорядоченным потоком, никогда не схлопываются и не теряются. Отдельно от них — последний
//!    снимок состояния [`VideoFactsSnapshot`] с номером последовательности и «водяным знаком» последней учтённой
//!    команды: экран не даёт устаревшему снимку перебить оптимистичную паузу или остановку.
//!
//! 5. «Взведённое превью» (D1, пакет P2): `ArmPreview` / `DisarmPreview` — такие же команды с номером и исходом.
//!    Экран просит взвод при входе в `VIDEO`, при смене влияющей на файл настройки в покое, перевороте и `Dual-Cam`;
//!    снимает — при выходе из `VIDEO`. Уход в фон и возврат служба обрабатывает сама (экран в фоне не работает):
//!    сначала стоп записи, потом снятие взвода, потом камера отпускается; по возврату — взвод по последней просьбе.

use super::facts::VideoFacts;
use super::raw_scene::RawSceneEndReason;

/// Монотонный номер команды видеорекордеру. Выдаёт долгоживущая служба приложения (не экран), поэтому номера
/// не повторяются и после переустановки экрана. Нумерация начинается с `1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VideoCommandId(u64);

impl VideoCommandId {
    /// Номер из счётчика службы (`0` зарезервирован под «ни одной команды», см. [`VideoCommandWatermark`]).
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Сырое значение (для журналов и счётчиков).
    pub const fn as_raw(self) -> u64 {
        self.0
    }
}

/// «Водяной знак» снимка: номер последней команды, которую служба уже исполнила к моменту снимка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct VideoCommandWatermark(u64);

impl VideoCommandWatermark {
    /// Служба ещё не исполнила ни одной команды.
    pub const NOTHING_PROCESSED: Self = Self(0);

    /// Снимок отражает все команды до `id` включительно.
    pub const fn through(id: VideoCommandId) -> Self {
        Self(id.0)
    }

    /// Учитывает ли снимок команду `id` (то есть снят ПОСЛЕ её исполнения).
    pub const fn covers(self, id: VideoCommandId) -> bool {
        self.0 >= id.0
    }
}

/// Номер снимка состояния: растёт с каждым опубликованным снимком службы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct VideoSnapshotSequence(u64);

impl VideoSnapshotSequence {
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Следующий номер (служба публикует снимки строго по возрастанию).
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Вид команды (без данных): по нему экран понимает, чей исход пришёл.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCommandKind {
    StartRecording,
    PauseRecording,
    ResumeRecording,
    StopRecording,
    CaptureVideoStill,
    SetViewAssist,
    SetTorch,
    SetAssistantOverlays,
    /// (Пере)взвести превью видео под текущие настройки (превью = будущий файл).
    ArmPreview,
    /// Снять взвод превью видео и вернуть камеру к состоянию до режима `VIDEO`.
    DisarmPreview,
}

impl VideoCommandKind {
    /// Меняет ли команда состояние затвора (старт, пауза, продолжение, стоп).
    pub const fn drives_shutter(self) -> bool {
        matches!(
            self,
            Self::StartRecording | Self::PauseRecording | Self::ResumeRecording | Self::StopRecording
        )
    }
}

/// Почему команду не удалось даже поставить в очередь.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoSubmitRejection {
    /// Видеорекордера в этой сборке/окружении нет.
    NoRecorder,
    /// Служба управления закрыта (завершение приложения).
    PortClosed,
    /// Поток службы упал (паника): рекордер недоступен до перезапуска приложения.
    WorkerStopped,
    /// Этот экран уже заменён свежим (переустановка): команды принимает только текущий экран.
    ScreenDetached,
}

/// Итог постановки команды в очередь. НЕ итог исполнения: исход придёт событием с тем же номером.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCommandSubmission {
    Submitted { id: VideoCommandId },
    Rejected { reason: VideoSubmitRejection },
}

/// Типизированная причина отказа или сбоя команды: из неё экран выбирает текст баннера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoCommandProblem {
    /// USB OTG накопитель отключён или не отвечает.
    UsbStorageMissing,
    /// Выбранная SAF-папка недоступна.
    FolderUnavailable,
    /// Свободного места не больше порога автостопа.
    StorageFull,
    /// Платформа не смогла сообщить свободное место.
    StorageCheckFailed,
    /// Кодер или муксер не открылся.
    EncoderFailed { detail: String },
    /// Видеоцепочка рендера не приняла поверхность кодера.
    PreviewChainFailed { detail: String },
    /// Запись не идёт (стоп/пауза без активной записи) — безвредно, баннер не нужен.
    NotRecording,
    /// Рекордер занят (финализация предыдущей записи ещё не закончилась).
    RecorderBusy,
    /// Приложение в фоне: старт запрещён, чтобы не писать видео со свёрнутого экрана.
    AppInBackground,
    /// Прочая платформенная ошибка (пауза, фонарик, `View Assist`, фото в видео).
    PlatformFailed { detail: String },
    /// Старт записи: превью видео не взведено (взвод не удался или ещё не исполнен). Перенастраивать камеру
    /// на нажатии нельзя (решение владельца), поэтому — честный отказ.
    PreviewNotArmed,
    /// Старт записи: взведённое превью не совпадает с форматом кодера (размер, цвет, частота). Обычно значит,
    /// что перевзвод по свежей настройке ещё в пути; повторное нажатие пройдёт.
    PreviewSpecMismatch { detail: String },
    /// Взвод превью не удался (камера, рендер). Баннера нет: экран не пишет; честный отказ покажет старт.
    PreviewArmFailed { detail: String },
    /// Взвод или снятие превью отложены: идёт запись и держит спецификацию файла до стопа. Не сбой и не повод
    /// для баннера: желание экрана исполнится сразу после конца записи.
    PreviewLockedByRecording,
    /// Служба выключается (выход из приложения): новых записей и взводов она не начинает. Баннера нет.
    ShuttingDown,
}

/// Исход команды, исполненной службой.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoCommandOutcome {
    /// Команда исполнена (для старта — запись реально пошла).
    Accepted,
    /// Предусловие не выполнено, ничего не начиналось (нет носителя, не та фаза).
    Refused(VideoCommandProblem),
    /// Попытка была, но сломалась (кодер, рендер).
    Failed(VideoCommandProblem),
}

/// Почему запись закончилась.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingEndCause {
    /// Пользователь нажал стоп.
    UserStop,
    /// USB OTG накопитель отключился во время записи.
    UsbDisconnected,
    /// Кончилось место (порог автостопа).
    StorageFull,
    /// Критический перегрев (`VD2`).
    ThermalCritical,
    /// Приложение ушло в фон или его вытеснили (`A2`).
    AppBackground,
    /// Сбой кодера или муксера.
    EncoderError { detail: String },
    /// Потеряна камера.
    CameraLost { detail: String },
    /// Приложение завершается: служба сохранила запись перед выходом.
    AppShutdown,
    /// Служба видеозаписи упала (паника потока) посреди записи: файл дописать некому.
    ControlLost,
}

impl RecordingEndCause {
    /// Закончилась ли запись не по воле пользователя (тогда экран обязан честно сказать причину).
    pub const fn is_automatic(&self) -> bool {
        !matches!(self, Self::UserStop)
    }
}

/// Итог сохранения закончившейся записи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingEndResult {
    /// Файл финализирован; `media_uri` — адрес в галерее, если платформа его сообщила.
    Saved { media_uri: Option<String> },
    /// Файл не сохранён (контейнер не закрылся, кодер упал).
    Lost { detail: String },
}

/// Событие службы видеозаписи. Поток событий упорядочен, не схлопывается и не теряется.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoRecorderEvent {
    /// Команда с номером `id` исполнена с исходом `outcome`.
    CommandFinished {
        id: VideoCommandId,
        kind: VideoCommandKind,
        outcome: VideoCommandOutcome,
    },
    /// Запись закончилась (по кнопке или автоматически).
    RecordingEnded {
        cause: RecordingEndCause,
        result: RecordingEndResult,
    },
    /// Служба управления видео перестала работать (паника потока): записи больше не будет.
    ControlLost,
    /// RAW-сцена кончилась (по кнопке или автоматически). Отдельное событие, а не `RecordingEnded`: у сцены нет
    /// файла, который «сохранён» или «потерян», и баннер даёт сама причина (`RawSceneEndReason::alert`).
    RawSceneEnded { reason: RawSceneEndReason },
}

/// Последний снимок состояния видеоподсистемы с номером и водяным знаком команд.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFactsSnapshot {
    pub sequence: VideoSnapshotSequence,
    pub processed_through: VideoCommandWatermark,
    pub facts: VideoFacts,
}

/// Порция обновлений за кадр: сначала события (по порядку), затем — последний снимок, если он новый.
///
/// События и снимок забираются у службы под одной блокировкой, поэтому снимок никогда не «опережает» событие
/// об исходе команды, которую он уже отражает.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoRecorderUpdate {
    pub events: Vec<VideoRecorderEvent>,
    /// Свежий снимок; отсутствует, если с прошлого кадра служба ничего нового не публиковала.
    pub snapshot: Option<VideoFactsSnapshot>,
}

impl VideoRecorderUpdate {
    /// Нечего передавать экрану.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.snapshot.is_none()
    }
}

/// Тема баннера видео: причина отказа, сбоя или автоматической остановки. Каждый показ — новый баннер, даже
/// если причина та же (номер баннера растёт).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoAlert {
    /// Старт невозможен: USB накопитель не подключён.
    UsbStorageMissing,
    /// Старт невозможен: папка сохранения недоступна.
    FolderUnavailable,
    /// Старт невозможен: место кончилось.
    StorageFull,
    /// Проверка носителя ещё идёт (USB): старт вслепую запрещён.
    StorageChecking,
    /// Платформа не ответила о свободном месте.
    StorageCheckFailed,
    /// Кодер или рендер не запустили запись.
    RecordingFailed,
    /// Рекордер недоступен (нет в сборке, служба закрыта или упала).
    RecorderUnavailable,
    /// Рекордер ещё сохраняет предыдущий ролик.
    RecorderBusy,
    /// Старт отклонён: приложение было свёрнуто.
    AppInBackground,
    /// Запись остановлена: отключился USB (файл сохранён, если удалось).
    StoppedUsbDisconnected,
    /// Запись остановлена: кончилось место.
    StoppedStorageFull,
    /// Запись остановлена: перегрев.
    StoppedThermal,
    /// Запись остановлена: приложение ушло в фон.
    StoppedAppBackground,
    /// Запись остановлена сбоем кодера или камеры.
    StoppedByError,
    /// Запись закончилась, но файл не сохранён.
    RecordingLost,
    /// Выбранный формат (`4K` на `50/60 к/с`) не держит `Horizon`: режим стабилизации сам перешёл на `Standard`
    /// (решение 10.12.2026). Это не сбой, а сообщение об автоматической поправке настройки.
    HorizonUnavailableUsingStandard,
    /// RAW-сцена дошла до предела объёма: нормальный конец, сцена целая.
    RawSceneSizeLimit,
    /// RAW-сцена остановлена: кончилось место.
    RawSceneOutOfSpace,
    /// RAW-сцена остановлена: рекордер потерял кадр (первая потеря кончает сцену).
    RawSceneFramesLost,
    /// RAW-сцена остановлена: ошибка записи на накопитель.
    RawSceneWriteFailed,
    /// RAW-сцена остановлена: камера прервалась.
    RawSceneCameraLost,
    /// RAW-сцена остановлена: приложение ушло в фон.
    RawSceneAppInBackground,
    /// RAW-сцена не началась.
    RawSceneNotStarted,
}

impl VideoCommandProblem {
    /// Баннер для этой причины; `None` — причина безвредна и баннер не нужен (стоп без записи).
    pub const fn alert(&self) -> Option<VideoAlert> {
        match self {
            Self::UsbStorageMissing => Some(VideoAlert::UsbStorageMissing),
            Self::FolderUnavailable => Some(VideoAlert::FolderUnavailable),
            Self::StorageFull => Some(VideoAlert::StorageFull),
            Self::StorageCheckFailed => Some(VideoAlert::StorageCheckFailed),
            Self::EncoderFailed { .. }
            | Self::PreviewChainFailed { .. }
            | Self::PlatformFailed { .. }
            | Self::PreviewNotArmed
            | Self::PreviewSpecMismatch { .. } => Some(VideoAlert::RecordingFailed),
            Self::PreviewArmFailed { .. } | Self::PreviewLockedByRecording | Self::ShuttingDown => None,
            Self::RecorderBusy => Some(VideoAlert::RecorderBusy),
            Self::AppInBackground => Some(VideoAlert::AppInBackground),
            Self::NotRecording => None,
        }
    }
}

impl RecordingEndCause {
    /// Баннер автоматической остановки; у остановки пользователем баннера нет.
    pub const fn alert(&self) -> Option<VideoAlert> {
        match self {
            // У потери службы баннер даёт итог `Lost` (файл не сохранён), а не причина.
            Self::UserStop | Self::AppShutdown | Self::ControlLost => None,
            Self::UsbDisconnected => Some(VideoAlert::StoppedUsbDisconnected),
            Self::StorageFull => Some(VideoAlert::StoppedStorageFull),
            Self::ThermalCritical => Some(VideoAlert::StoppedThermal),
            Self::AppBackground => Some(VideoAlert::StoppedAppBackground),
            Self::EncoderError { .. } | Self::CameraLost { .. } => Some(VideoAlert::StoppedByError),
        }
    }
}
