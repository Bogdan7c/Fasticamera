//! Контракт видеопути (D1) между приложением, ящиком и потоком рендера: команды, итоги, диагностика.
//!
//! Здесь нет Vulkan: только команды взвода цепочки и подключения `Surface` видеокодера (типы взвода и границ —
//! в [`super::video_path`]), итоги команд, диагностика счёта отправленных кадров (`SENSOR_TIMESTAMP` +
//! `present_id`) и явная классификация каждого пропуска ([`VideoProbeDropEvent`], решение V1).
//!
//! По умолчанию путь СНЯТ С ВЗВОДА: пока не пришла команда [`VideoProbeCommand::Arm`], поток рендера не
//! выделяет ресурсов видеоцепочки и кодера и не добавляет никакой работы к кадрам видоискателя.

use std::sync::{Arc, Mutex};

use camera_contract::geometry::{PixelRect, PixelSize};
use serde::{Deserialize, Serialize};
use shell_contract::video_probe::VideoProbeDropReason;
use video_contract::{HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity};
use video_stabilization::{
    HorizonLevelingCropPolicy, OisCompensationMode, StabilizationLatencyBudgets, VideoOrientationHint, WarpGrid,
};

use super::scene_boundary::{SceneMemoryResetEvent, SceneRequestId, SceneSecondaryResetEvent};
use super::video_path::{
    EncoderAttachRequest, NonMonotonicDrops, PausedOffset, RecordBoundary, VideoArmSpec, VideoPathPhase,
    VideoSpecMismatch,
};
use super::video_still::VideoStillRequest;

/// Цветовой режим цепочки видеокодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeColorMode {
    /// 10 бит HLG (`VK_FORMAT_A2B10G10R10_UNORM_PACK32` / HLG BT.2020).
    #[default]
    Hlg10,
    /// 10 бит HDR10 PQ (`VK_FORMAT_A2B10G10R10_UNORM_PACK32` / SMPTE ST 2084 BT.2020).
    Pq10 {
        /// Номинальный пик HDR в нитах (обычно `1000`).
        nominal_peak_nits: u16,
    },
    /// 10 бит LOG ACEScct (Academy S-2016-001, AP1 D60).
    LogAcescct10,
    /// 8 бит SDR (`R8G8B8A8_UNORM` / BT.709).
    Sdr8,
}

/// Режим экранного `View Assist` во время записи видео (`A1`, без второго прохода ISP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoViewAssistMode {
    /// Плоский лог без кривой (по умолчанию для `ACEScct` LOG).
    #[default]
    FlatLog,
    /// Нейтральное кино-превью в `sRGB` / `Display P3` поверх одного `VideoOutputImage`.
    Rec709Preview,
}

/// Задел настроек экранных ассистентов `VA6` поверх `ImageCompositor`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct VideoAssistantOverlayConfig {
    /// Порог «зебры» по яркости сигнала (`0.0..=1.0`, `None` — выключена).
    pub zebra_threshold: Option<f32>,
    /// Ложные цвета экспозиции (`VA6`).
    pub false_color: bool,
    /// Подсветка резкости (`VA6`).
    pub focus_peaking: bool,
}

/// Целевой размер буфера видеокодера (обычно 3840×2160 или 1920×1080).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoProbeTargetExtent {
    /// Ширина кодируемого видео, пиксели.
    pub width: u32,
    /// Высота кодируемого видео, пиксели.
    pub height: u32,
}

/// Режим конвейера видеопробы / видеозаписи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProbeChainMode {
    /// Единый видео-конвейер 16b (`VideoCrop` → `FusedDenoiser`/`FrontPass` → `VideoFastIsp`):
    /// один 4K/1080p проход питает кодер и превью без второго прохода ISP.
    #[default]
    UnifiedVideoIsp,
    /// Прежний совместимый путь (06a): `ViewfinderIsp` на экране + билинейное растяжение в кодере.
    LegacyViewfinderUpscale,
}

/// Профиль шумоподавления, выбранный для активного видеопотока (`DN117`, `16b`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoDenoiseProfile {
    Video1080p,
    Video4k30,
    Video4k60,
}

/// Снимок активной 2D-сетки варпа для точной обратной проекции тап-фокуса (`screen -> sensor`).
#[derive(Debug, Clone)]
pub struct ActiveWarpSnapshot {
    /// Сетка варпа стабилизированного кадра (`video-stabilization`).
    pub grid: Arc<WarpGrid>,
    /// Исходный прямоугольник 16:9 в буфере камеры (которым `camera-screen` переводит тап экрана).
    pub crop_rect: PixelRect,
    /// Размер активной области сенсора (`StreamPassport::sensor_area`) для нормировки `SensorPoint`.
    pub active_array_size: PixelSize,
}

/// Потокобезопасный ящик последней активной сетки стабилизации (`ActiveWarpSnapshot`).
///
/// Пишет поток рендера при каждом готовом кадре стабилизатора (или очищает при остановке);
/// читает UI/порт команд камеры только в момент тапа (`FocusAndExposeAt` / `LockFocusAndExposureAt`).
#[derive(Debug, Clone, Default)]
pub struct ActiveWarpGridSlot {
    inner: Arc<Mutex<Option<ActiveWarpSnapshot>>>,
}

impl ActiveWarpGridSlot {
    /// Читает снимок активной сетки (`None`, если стабилизатор выключен или ещё накапливает look-ahead).
    pub fn snapshot(&self) -> Option<ActiveWarpSnapshot> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Обновляет снимок активной сетки.
    pub fn set(&self, snapshot: ActiveWarpSnapshot) {
        *self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(snapshot);
    }

    /// Сбрасывает активную сетку (остановка/отключение стабилизатора).
    pub fn clear(&self) {
        *self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Диагностика планов по зуму: какой план действует и сколько раз он менялся.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoZoomPlanDiagnostics {
    /// Действующий план: широкий или чёткий.
    pub kind: crate::video_zoom_plan::PlanKind,
    /// Шаг чтения плана: пикселей сенсора на пиксель файла (`1.0` — 1:1).
    pub downscale_step: f64,
    /// Сколько раз план менялся с начала взвода (широкий ↔ чёткий).
    pub switches: u64,
}

/// Конфигурация живой GPU-стабилизации при подключении видеопотока (`VideoProbeCommand::Attach`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoStabilizationAttachConfig {
    /// Пользовательский режим стабилизации (`Off / Standard / Action / Horizon`).
    pub mode: StabilizationMode,
    /// Глубина скользящего окна `look-ahead` в кадрах (0 для `Off`): потолок очереди от пула кадров,
    /// посчитанный по `latency_budgets`, режиму и частоте съёмки.
    pub look_ahead_frames: usize,
    /// Бюджеты задержки `look-ahead` по режимам (из конфигурации запуска): задают момент выдачи кадра и
    /// ширину окна сглаживания. Обязаны быть теми же, по которым посчитан `look_ahead_frames`.
    pub latency_budgets: StabilizationLatencyBudgets,
    /// Целевое поведение горизонта (`Disabled / Leveling / Full360Lock`).
    pub horizon_behavior: HorizonBehavior,
    /// Учёт оптостаба объектива (`PureGyro` или `HybridWithOis`).
    pub ois_mode: OisCompensationMode,
    /// Политика кропа для 4K Horizon Leveling (`NoUpscale` или `FixedScale`).
    pub horizon_crop_policy: HorizonLevelingCropPolicy,
    /// Целевая ориентация ролика для верного удержания горизонта в портрете/ландшафте.
    pub orientation_hint: VideoOrientationHint,
    /// Чувствительность сглаживания (`0..=100`).
    pub sensitivity: StabilizationSensitivity,
    /// Реакция стабилизатора на быстрый панорамный поворот (`AdaptiveRelease` / `LockedHold`).
    pub pan_response: PanResponseCurve,
}

impl Default for VideoStabilizationAttachConfig {
    fn default() -> Self {
        Self {
            mode: StabilizationMode::Off,
            look_ahead_frames: 0,
            latency_budgets: StabilizationLatencyBudgets::DEFAULT,
            horizon_behavior: HorizonBehavior::Disabled,
            ois_mode: OisCompensationMode::PureGyro,
            horizon_crop_policy: HorizonLevelingCropPolicy::NoUpscale,
            orientation_hint: VideoOrientationHint::Landscape0,
            sensitivity: StabilizationSensitivity::default(),
            pan_response: PanResponseCurve::default(),
        }
    }
}

/// Команда потоку рендера для видеопути (D1): взвод цепочки, подключение кодера, пауза, ассистенты.
///
/// Не `Clone` (`AttachEncoder` владеет `NativeSurface`, `CaptureVideoStill` — одноразовым каналом ответа) и
/// не схлопывается в почтовом ящике: порядок команд сохраняется строго.
#[derive(Debug)]
pub enum VideoProbeCommand {
    /// Взвести видеопуть по спецификации (или перевзвести с новой). В записи — отказ.
    Arm(VideoArmSpec),
    /// Снять взвод: видеоцепочка уходит, экран возвращается к обычному видоискателю. Если стоп ещё дописывает
    /// хвост, команда сначала дожидается кадра границы (не дольше предела хвоста).
    Disarm,
    /// Подключить кодер к взведённому видеопути (формат — из спецификации взвода).
    AttachEncoder(EncoderAttachRequest),
    /// Отключить кодер после кадра с меткой сенсора `>= ends_at` (естественный хвост look-ahead).
    DetachEncoder { ends_at: RecordBoundary },
    /// Пауза: кадры с меткой сенсора `>= at` в файл не идут.
    Pause { at: RecordBoundary },
    /// Возобновление: кадры с меткой `>= at` идут в файл с меткой `sensor_ts − paused_offset`.
    Resume {
        at: RecordBoundary,
        paused_offset: PausedOffset,
    },
    /// Сменить экранный `View Assist` на лету (принимается в любой фазе и переживает перевзвод).
    SetViewAssist(VideoViewAssistMode),
    /// Новая ориентация телефона БЕЗ пересборки цепочки: «верх» ролика плавно переезжает за 400 мс (траектория,
    /// look-ahead и авто-зум сохраняются). Во время записи ориентация заморожена — исход
    /// [`VideoProbeCommandOutcome::DeferredWhileRecording`]: рендер запоминает последнее значение и применяет его,
    /// когда кодер закрыт. Нет взведённого пути или стабилизатора — отказ, а не молчаливый «ничего».
    SetLiveOrientation(VideoOrientationHint),
    /// Снять фото из активного `VideoFastIsp` без остановки записи и без смены режима сенсора.
    CaptureVideoStill(VideoStillRequest),
    /// Граница начала RAW-сцены (E98): рендер сбросит память алгоритмов перед первым принятым кадром с номером не
    /// меньше `from_sequence` (наш порядковый номер кадра потока, не метка времени). Ответ — сразу:
    /// [`VideoProbeCommandOutcome::SceneBoundaryArmed`] или [`VideoProbeCommandOutcome::SceneBoundaryAlreadyPast`];
    /// сам сброс — позже, событием [`VideoProbeCommandOutcome::SceneMemoryReset`]. Без взведённого видеопути — отказ.
    /// От границы до [`Self::SceneFinished`] слой стабилизации сырые отсчёты гироскопа в журнал не пишет (E80).
    SceneBoundary {
        /// Номер запроса (выдаёт приложение).
        request: SceneRequestId,
        /// Номер кадра `S`, с которого начинается сцена.
        from_sequence: u64,
    },
    /// Конец RAW-сцены: журнал снова пишет сырые отсчёты гироскопа. Рендер память на конце сцены не трогает.
    SceneFinished {
        /// Запрос, который начал сцену.
        request: SceneRequestId,
    },
}

/// Вид выполненной команды видеопути (хранится в журнале статуса потока).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoProbeCommandKind {
    Arm,
    Disarm,
    AttachEncoder,
    DetachEncoder,
    Pause,
    Resume,
    SetViewAssist,
    SetLiveOrientation,
    CaptureVideoStill,
    SceneBoundary,
    SceneFinished,
}

impl VideoProbeCommand {
    /// Возвращает вид команды до её перемещения в обработчик.
    pub fn kind(&self) -> VideoProbeCommandKind {
        match self {
            Self::Arm(_) => VideoProbeCommandKind::Arm,
            Self::Disarm => VideoProbeCommandKind::Disarm,
            Self::AttachEncoder(_) => VideoProbeCommandKind::AttachEncoder,
            Self::DetachEncoder { .. } => VideoProbeCommandKind::DetachEncoder,
            Self::Pause { .. } => VideoProbeCommandKind::Pause,
            Self::Resume { .. } => VideoProbeCommandKind::Resume,
            Self::SetViewAssist(_) => VideoProbeCommandKind::SetViewAssist,
            Self::SetLiveOrientation(_) => VideoProbeCommandKind::SetLiveOrientation,
            Self::CaptureVideoStill(_) => VideoProbeCommandKind::CaptureVideoStill,
            Self::SceneBoundary { .. } => VideoProbeCommandKind::SceneBoundary,
            Self::SceneFinished { .. } => VideoProbeCommandKind::SceneFinished,
        }
    }

    /// Корректно отклоняет команду, когда бэкенд не поддерживает камеру (`Unsupported`).
    pub fn unsupported(self) -> VideoProbeCommandOutcome {
        if let Self::CaptureVideoStill(request) = self {
            let _ = request
                .responder
                .send(Err("бэкенд рендера не поддерживает видеофото".to_owned()));
        }
        VideoProbeCommandOutcome::Unsupported
    }

    /// Корректно отклоняет команду, когда surface показа не присоединена.
    pub fn reject_without_display(self, reason: &str) -> VideoProbeCommandOutcome {
        match self {
            Self::DetachEncoder { .. } => VideoProbeCommandOutcome::NothingToDetach,
            Self::CaptureVideoStill(request) => {
                let _ = request.responder.send(Err(reason.to_owned()));
                VideoProbeCommandOutcome::Rejected {
                    reason: reason.to_owned(),
                }
            }
            Self::Arm(_)
            | Self::Disarm
            | Self::AttachEncoder(_)
            | Self::Pause { .. }
            | Self::Resume { .. }
            | Self::SetViewAssist(_)
            | Self::SetLiveOrientation(_)
            | Self::SceneBoundary { .. }
            | Self::SceneFinished { .. } => VideoProbeCommandOutcome::Rejected {
                reason: reason.to_owned(),
            },
        }
    }
}

/// Итог обработки [`VideoProbeCommand`] бэкендом.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoProbeCommandOutcome {
    /// Кодера нет, потому что его потеряли не по команде стопа ([`super::EncoderLoss`]): запись оборвана, файл
    /// закончился на последнем кадре до потери. Отличается от [`Self::NothingToDetach`] (кодера и не было): приложение
    /// обязано завершить запись событием «запись закончилась» с этой причиной и сообщить владельцу.
    EncoderLost(super::EncoderLoss),
    /// Команда выполнена: swapchain кодера подключён или отсоединен.
    Applied,
    /// Команда принята, но сейчас не применена: идёт запись, ориентация заморожена. Рендер запомнил значение и
    /// применит его после закрытия кодера. Не слито с [`Self::Applied`]: приложению важно знать, что «верх» в
    /// файле остался прежним.
    DeferredWhileRecording,
    /// Приёмник уже подключён; входящая `Surface` отпущена без замены текущего.
    AlreadyAttached,
    /// Просили `Detach`, но приёмник не был подключён.
    NothingToDetach,
    /// Бэкенд не поддерживает камеру/видеопробу или неисправен.
    Unsupported,
    /// Подключение невозможно на текущем состоянии (напр. нет surface показа) или отклонено swapchain.
    Rejected { reason: String },
    /// `AttachEncoder` принят: цель кодера строится на служебном потоке, а поток рендера всё это время показывает
    /// видоискатель. Это НЕ итог: настоящий итог (`Applied`, `Rejected` с причиной сбоя цели или [`Self::AttachCancelled`])
    /// придёт отдельной записью, см. [`VideoProbeCommandLog::attach_completions`]. В журнал команд не пишется.
    AttachInFlight,
    /// Подключение кодера отменено до готовности цели (стоп, снятие взвода): кодера нет, готовая цель отпущена.
    AttachCancelled,
    /// Кодер ждал другой формат, чем взведён: перенастройки нет, кодер не подключён.
    SpecMismatch(VideoSpecMismatch),
    /// `SceneBoundary` принята: рендер ещё не получил ни одного кадра с номером не меньше `from_sequence`, граница
    /// взведена. Сброс памяти — позже ([`Self::SceneMemoryReset`]). Заменяет прежнюю, ещё не сработавшую границу.
    SceneBoundaryArmed {
        /// Запрос, на который ответ.
        request: SceneRequestId,
        /// Номер кадра, с которого сработает сброс.
        from_sequence: u64,
    },
    /// `SceneBoundary` опоздала: рендер уже принял кадр с номером не меньше `from_sequence`. Граница не взведена,
    /// приложение выбирает новый номер впереди `last_processed`.
    SceneBoundaryAlreadyPast {
        /// Запрос, на который ответ.
        request: SceneRequestId,
        /// Номер последнего кадра, ПРИНЯТОГО рендером в видеошаг (имя `last_processed` из задания: это приём, а не
        /// выдача из очереди `look-ahead`, которая идёт на глубину окна позже). Новая граница должна быть строго больше.
        last_processed: u64,
    },
    /// `SceneFinished` или `SceneBoundary` не к месту: сцена не начата (нечего заканчивать) или уже идёт сцена другого
    /// запроса. Различие в `why`; приложению обычно достаточно факта «ничего не изменилось».
    SceneStateMismatch(SceneStateMismatch),
    /// Событие, не ответ на команду: память алгоритмов сброшена на границе сцены. Придёт позже `SceneBoundaryArmed`
    /// (когда рендер дошёл до кадра `S`) и в журнал команд как ответ на неё не засчитывается (`last` не затирает).
    SceneMemoryReset(SceneMemoryResetEvent),
    /// Событие, не ответ на команду: память второй камеры (`Dual-Cam`) сброшена перед её первым кадром сцены. Приходит
    /// позже [`Self::SceneMemoryReset`] основной камеры, лежит в своём поле журнала команд.
    SceneSecondaryMemoryReset(SceneSecondaryResetEvent),
}

/// Почему команда границы сцены не выполнена: состояние сцены в рендере не то, которого она ждала.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneStateMismatch {
    /// `SceneFinished` без начатой сцены (границы не было или сцена уже закончена).
    NoSceneToFinish,
    /// `SceneFinished` другого запроса, чем тот, что начал идущую сцену.
    FinishesAnotherRequest {
        /// Запрос идущей сцены.
        running: SceneRequestId,
    },
    /// `SceneBoundary`, пока сцена уже идёт (между сбросом и `SceneFinished`): вторая сцена внутри первой не бывает.
    SceneAlreadyRunning {
        /// Запрос идущей сцены.
        running: SceneRequestId,
    },
}

/// Запись об одной обработанной команде видеопробы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoProbeCommandRecord {
    pub kind: VideoProbeCommandKind,
    pub outcome: VideoProbeCommandOutcome,
}

/// Журнал команд видеопробы в [`crate::thread::RenderStatus`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoProbeCommandLog {
    pub applied: u64,
    /// Команды, принятые и отложенные до конца записи ([`VideoProbeCommandOutcome::DeferredWhileRecording`]).
    pub deferred_while_recording: u64,
    pub already_attached: u64,
    pub nothing_to_detach: u64,
    pub rejected: u64,
    pub unsupported: u64,
    /// Команды, которые узнали, что кодер потерян не по стопу ([`VideoProbeCommandOutcome::EncoderLost`]).
    pub encoder_lost: u64,
    pub last: Option<VideoProbeCommandRecord>,
    /// Исход ПОСЛЕДНЕЙ команды видеофото (`last` её затирает любой другой командой). `Applied` значит «рендер принял
    /// задание», а не «фото готово»: итог придёт позже в канал запроса. Нужен диагностике: «команда не дошла» и
    /// «принята, но не завершилась» на телефоне выглядят одинаково молча.
    pub last_capture_still: Option<VideoProbeCommandOutcome>,
    /// Сколько подключений кодера дошло до итога (`Applied`, отказ или отмена). Подключение занимает сотни
    /// миллисекунд, и за это время рендер успевает ответить на другие команды, затирающие `last`: поэтому итог
    /// подключения живёт в собственном поле, и ждущий его не путает чужой ответ с ответом на `AttachEncoder`.
    pub attach_completions: u64,
    /// Итог ПОСЛЕДНЕГО завершившегося подключения кодера (`None` — ещё ни одного).
    pub last_attach_encoder: Option<VideoProbeCommandOutcome>,
    /// Ответ на ПОСЛЕДНЮЮ команду границы сцены (`SceneBoundaryArmed`, `SceneBoundaryAlreadyPast`, отказ). Собственное
    /// поле: `last` затирает любая другая команда, а приложению нужен именно ответ о границе. `None` — команд не было.
    pub last_scene_boundary: Option<VideoProbeCommandOutcome>,
    /// ПОСЛЕДНЕЕ событие сброса памяти на границе сцены. Приходит позже ответа на команду и `last` не затирает.
    pub last_scene_memory_reset: Option<SceneMemoryResetEvent>,
    /// ПОСЛЕДНЕЕ событие сброса памяти второй камеры на границе сцены (своё поле: оно приходит после основного и
    /// не должно его затирать).
    pub last_scene_secondary_memory_reset: Option<SceneSecondaryResetEvent>,
    /// Сколько событий сброса памяти (основной и второй камеры) выдано на границах сцены за жизнь потока рендера.
    pub scene_memory_resets: u64,
    /// Сколько границ сцены опоздало (`SceneBoundaryAlreadyPast`).
    pub scene_boundaries_already_past: u64,
}

impl VideoProbeCommandLog {
    /// Учитывает итог выполненной команды видеопробы. [`VideoProbeCommandOutcome::AttachInFlight`] — не итог, а
    /// «принято, идёт»: он в журнал не попадает (иначе ожидающий подтверждения принял бы его за исполнение команды).
    pub fn note(&mut self, kind: VideoProbeCommandKind, outcome: VideoProbeCommandOutcome) {
        if outcome == VideoProbeCommandOutcome::AttachInFlight {
            return;
        }
        // Событие сброса — не ответ на команду: свой счёт и своё поле, `last` и счётчики исходов не трогает.
        if let VideoProbeCommandOutcome::SceneMemoryReset(event) = outcome {
            self.scene_memory_resets += 1;
            self.last_scene_memory_reset = Some(event);
            return;
        }
        if let VideoProbeCommandOutcome::SceneSecondaryMemoryReset(event) = outcome {
            self.scene_memory_resets += 1;
            self.last_scene_secondary_memory_reset = Some(event);
            return;
        }
        match &outcome {
            VideoProbeCommandOutcome::Applied => self.applied += 1,
            VideoProbeCommandOutcome::DeferredWhileRecording => self.deferred_while_recording += 1,
            VideoProbeCommandOutcome::AlreadyAttached => self.already_attached += 1,
            VideoProbeCommandOutcome::NothingToDetach => self.nothing_to_detach += 1,
            VideoProbeCommandOutcome::Rejected { .. }
            | VideoProbeCommandOutcome::SpecMismatch(_)
            | VideoProbeCommandOutcome::AttachCancelled
            | VideoProbeCommandOutcome::SceneStateMismatch(_) => {
                self.rejected += 1;
            }
            VideoProbeCommandOutcome::Unsupported => self.unsupported += 1,
            VideoProbeCommandOutcome::EncoderLost(_) => self.encoder_lost += 1,
            VideoProbeCommandOutcome::SceneBoundaryArmed { .. } => self.applied += 1,
            VideoProbeCommandOutcome::SceneBoundaryAlreadyPast { .. } => self.scene_boundaries_already_past += 1,
            // Отсечены в начале функции.
            VideoProbeCommandOutcome::AttachInFlight
            | VideoProbeCommandOutcome::SceneMemoryReset(_)
            | VideoProbeCommandOutcome::SceneSecondaryMemoryReset(_) => {}
        }
        if kind == VideoProbeCommandKind::SceneBoundary {
            self.last_scene_boundary = Some(outcome.clone());
        }
        if kind == VideoProbeCommandKind::CaptureVideoStill {
            self.last_capture_still = Some(outcome.clone());
        }
        if kind == VideoProbeCommandKind::AttachEncoder {
            self.attach_completions += 1;
            self.last_attach_encoder = Some(outcome.clone());
        }
        self.last = Some(VideoProbeCommandRecord { kind, outcome });
    }
}

/// Подтверждённая отправка кадра на входную `Surface` видеокодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoProbeSubmittedStamp {
    /// Монотонный порядковый номер события (1, 2, …) внутри жизни бэкенда: позволяет опрашивать
    /// `RenderStatus` без потери записей между кадрами.
    pub seq: u64,
    /// `present_id`, переданный в `VK_GOOGLE_display_timing`.
    pub present_id: u32,
    /// Метка времени сенсора (`CLOCK_BOOTTIME`), нс, переданная как `desiredPresentTime`.
    pub sensor_timestamp_ns: i64,
}

/// Зафиксированный пропуск или потеря кадра в активной видеопробе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VideoProbeDropEvent {
    /// Монотонный порядковый номер события пропуска внутри жизни бэкенда.
    pub seq: u64,
    /// Метка времени сенсора, если она известна для пропущенного кадра.
    pub sensor_timestamp_ns: Option<i64>,
    /// Номер кадра потока/камеры, если известен.
    pub sequence: Option<u64>,
    /// Явная причина потери (решение V1).
    pub reason: VideoProbeDropReason,
}

/// Диагностика приёмника видеопробы в [`super::ViewfinderDiagnostics`].
///
/// При выключенной пробе все счётчики равны 0, списки событий пусты.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoProbeSinkDiagnostics {
    /// Приёмник подключён и принимает кадры.
    pub active: bool,
    /// Приёмник перешёл в состояние сбоя после ошибки записи/показа (дальше кадры не шлёт, экран жив).
    pub failed: bool,
    /// Цветовой режим активного (или последнего) подключения.
    pub color_mode: Option<VideoProbeColorMode>,
    /// Целевой размер активного (или последнего) подключения.
    pub target_extent: Option<VideoProbeTargetExtent>,
    /// Поддержано ли `VK_GOOGLE_display_timing` для передачи `SENSOR_TIMESTAMP`.
    pub display_timing_supported: bool,
    /// Сколько кадров успешно скомпоновано и поставлено в `vkQueuePresentKHR` кодера.
    pub frames_composed: u64,
    /// Кадры, которые камера не донесла (дыры в метках сенсора, `CameraLossBeforeFrame`). Только то, что потеряла
    /// камера: вытеснение кадра из очереди видоискателя сюда не входит (`drops_queue_overflow`).
    pub drops_camera_lost: u64,
    /// Кадры записи, вытесненные из очереди видоискателя, потому что поток рендера не успевал её разбирать
    /// (`ViewfinderOverflow`). Кадр дошёл до потока кадров камеры целым и потерян уже после.
    pub drops_queue_overflow: u64,
    /// Кадры, вытесненные из очереди вне записи (до старта, после стопа, окно паузы): потерей файла не считаются.
    pub queue_overflow_outside_recording: u64,
    /// Кадры записи, потерянные, потому что у кодера не было картинки дольше глубины очереди (`EncoderBusy`): очередь
    /// переполнилась, пока шаг ждал. GPU на такие кадры не тратился.
    pub drops_encoder_busy: u64,
    /// Ошибки записи композиции, сабмита или `vkQueuePresentKHR` кодера (`EncoderError`).
    pub drops_encoder_error: u64,
    /// Новые кадры камеры, не попавшие в кодер из-за неготовности видоискателя (`RenderNotLive`).
    pub drops_render_not_live: u64,
    /// Текст последней ошибки приёмника (если была).
    pub last_error: Option<String>,
    /// Скользящее окно последних отправленных меток (ёмкость 512, с монотонным `seq`).
    pub submitted_stamps: Vec<VideoProbeSubmittedStamp>,
    /// Скользящее окно последних пропусков (ёмкость 512, с монотонным `seq`).
    pub drop_events: Vec<VideoProbeDropEvent>,
    /// Режим видеоцепочки активного (или последнего) подключения.
    pub chain_mode: Option<VideoProbeChainMode>,
    /// Профиль шумодава видео активного (или последнего) подключения (`1080p`/`4k30`/`4k60`).
    pub video_denoise_profile: Option<VideoDenoiseProfile>,
    /// Размер выхода единого видео-ISP (`VideoOutputImage`), пиксели.
    pub video_output_extent: Option<VideoProbeTargetExtent>,
    /// Запись на паузе: кадры видоискателя продолжают идти, но кодеру не отдаются.
    pub paused: bool,
    /// Накопленный сдвиг пауз `CLOCK_BOOTTIME` (нс), вычитаемый из меток кодера.
    pub paused_offset_ns: i64,
    /// Сколько кадров успешно дошли до сборки итогов в `VideoFastIsp`.
    pub unified_frames_rendered: u64,
    /// Последнее измеренное GPU-время `VideoFastIsp` (в микросекундах).
    pub video_isp_gpu_us_last: Option<u64>,
    /// Текущий режим экранного `View Assist` (`FlatLog` или `Rec709Preview`).
    pub view_assist: VideoViewAssistMode,
    /// Активна ли живая видеостабилизация (`look-ahead` + `WarpGrid`).
    pub stabilization_active: bool,
    /// Сколько кадров сейчас удерживается в `LookAheadQueue`.
    pub stabilizer_buffered_frames: u32,
    /// Сколько CPU-копий видеокадра было сделано при стабилизации (строго `0`).
    pub cpu_video_frame_copies: u64,
    /// Сколько кадров стабилизатор честно выдал в деградированном безопасном виде (напр. дыра гиро).
    pub stabilizer_degraded_frames: u64,
    /// Здоровье стабилизатора: запуск датчиков и счётчики урезанных кадров (читается именованными методами).
    pub stabilizer_health: super::stabilizer_health::StabilizerHealthDiagnostics,
    /// Сколько кадров фронтальной камеры записано вторично (шаг ровно в период файла) при её половинной частоте.
    pub front_doubled_frames: u64,
    /// Сколько размытых удержанных кадров записано за холодное переоткрытие `back ↔ front`.
    pub held_transition_frames: u64,
    /// Фаза видеопути (снят с взвода / взведён / запись / дописывается хвост стопа).
    pub phase: VideoPathPhase,
    /// Кадры, не записанные из-за немонотонной метки, по причинам.
    pub non_monotonic_dropped: NonMonotonicDrops,
    /// Пропуски второй копии фронтального кадра из-за занятого кодера (`EncoderBusy` дубля).
    pub encoder_busy_duplicate: u64,
    /// Стопы, у которых хвост до кадра границы не пришёл за предел ожидания (кодер отключён по сроку).
    pub stop_tail_timeouts: u64,
    /// Сколько подключений кодера закрыто полностью (swapchain кодера отпущен).
    pub encoder_sessions_closed: u64,
    /// Область обработки видео (пиксели сенсора, которые читают шумодав и ISP) по плану последнего кадра: зависит от
    /// режима стабилизации и размера файла (сессия `11a`). `None` — путь не взведён или кадр ещё не обработан.
    pub video_processed_extent: Option<VideoProbeTargetExtent>,
    /// Какой план по зуму действует у последнего обработанного кадра: широкий или чёткий, шаг чтения и число
    /// переключений (сессия `11a`, `P1b`). `None` — путь не взведён или кадр ещё не обработан.
    pub video_zoom_plan: Option<VideoZoomPlanDiagnostics>,
    /// Сколько раз видеопуть собирался заново (взвод с новой спецификацией или после пересоздания сессии).
    /// Повторный `Arm` с той же спецификацией цепочку не пересобирает и счётчик не меняет.
    pub video_path_builds: u64,
    /// Кадры, пропущенные окном паузы (не потеря: их и не должно быть в файле).
    pub paused_window_frames: u64,
    /// Итог старта текущей (или последней) записи: действующая граница, число выходов до подключения кодера и
    /// метка первого записанного кадра. `None` — кодер ни разу не подключался.
    pub recording_start: Option<super::RecordingStartReport>,
    /// Выходы цепочки, не попавшие в кодер из-за отсутствия картинки-источника (учтены, не молчаливая потеря).
    pub source_unavailable_frames: u64,
    /// Выходы до границы старта (так и задумано: файл начинается с первого кадра `>=` границы).
    pub before_start_frames: u64,
    /// Кадры look-ahead стабилизатора, сброшенные без выхода (уход потока при перевороте, снятие взвода).
    pub lookahead_frames_discarded: u64,
    /// Сколько раз часы рендера не прочитались там, где от них зависят шаги видео или срок хвоста стопа.
    pub video_clock_failures: u64,
    /// Сабмиты шагов видео, не принятые очередью (кадр возвращён камере, слот кольца остался рабочим).
    pub step_submit_failures: u64,
    /// Сколько раз шаг видео отложен до следующего пробуждения, потому что кодер не имел свободной картинки:
    /// кадр остался в очереди камеры и НЕ потерян (потеря при переполнении очереди считается `drops_encoder_busy`).
    pub steps_waited_for_encoder_image: u64,
    /// Кольца шагов видео, оставленные в утечке: GPU не освободился за срок ожидания при снятии (не уничтожаются).
    pub step_rings_leaked: u64,
    /// Видеоцепочки (`VideoFastIsp`), оставленные в утечке по той же причине: GPU не освободился при снятии, но
    /// цепочка ушла из работы, и видоискатель вернулся к обычному ISP (см. `CameraPipelines::retire_video_chain_leaking`).
    pub video_chains_leaked: u64,
    /// Дубли кадров фронтальной камеры, не записанные: следующий живой кадр пришёл раньше слота дубля (слот отдан
    /// живому кадру — живой кадр не теряется ради копии).
    pub front_duplicate_collided: u64,
    /// Дубли кадров фронтальной камеры, не записанные: следующего живого кадра в файле не было (стоп, переворот, пауза).
    pub front_duplicate_unwritten: u64,
    /// Кадры, которые экран прятал (чёрный, удержание после переворота) и вместо которых в файл записан размытый
    /// заполнитель на их метке.
    pub hidden_frame_fillers: u64,
    /// Кадры, которые экран прятал и которым нечем быть заполненными (нет показанного выхода): в файл не пошли.
    pub hidden_frames_unfilled: u64,
    /// Сколько раз снятие взвода пришлось довести с блокирующим ожиданием потока рендера (перевзвод при незаконченном
    /// снятии). Обычный `Disarm` по частям этот счётчик не трогает.
    pub teardown_blocking_fallbacks: u64,
    /// Сколько раз кодер потерян не по команде стопа (см. [`super::EncoderLossCause`]). Файл при этом обрывается:
    /// приложение обязано завершить запись с причиной, а не считать её обычным стопом.
    pub encoders_lost: u64,
    /// Последняя потеря кодера (`None` — не было). Сбрасывается только новым подключением кодера.
    pub last_encoder_loss: Option<super::EncoderLoss>,
    /// Факты о горизонте последнего кадра, записанного в цепочку (`None` — стабилизации нет или кадров ещё нет).
    pub horizon: Option<super::VideoHorizonFacts>,
    /// Поворот, который реально ушёл в компоновщик экрана на последнем показе (`None` — без поворота: горизонта нет,
    /// угол нулевой, показ удержанного кадра или Dual-Cam).
    pub display_roll: Option<super::AppliedDisplayRoll>,
    /// Показы без контр-вращения из-за `Dual-Cam`: двухслойная композиция поворот не поддерживает (открытый вопрос
    /// владельцу), каждый такой показ считается здесь, а не молча теряется.
    pub display_roll_skipped_dual_cam: u64,
    /// Кадры, чей угол контр-вращения не принят (не число или за пределом поворота показа): показаны без поворота.
    pub display_roll_rejected: u64,
    /// Ориентация «верха» ролика у стабилизатора (цель переезда); `None` — стабилизатора нет.
    pub stabilizer_orientation: Option<VideoOrientationHint>,
    /// Ориентация стабилизатора заморожена на время записи (запросы поворота откладываются).
    pub orientation_frozen: bool,
    /// Сколько плавных переездов «верха» начато (повороты телефона и применённые после записи отложенные).
    pub live_orientation_transitions: u64,
    /// Сколько запросов поворота получено во время записи и отложено до её конца.
    pub live_orientation_deferred_while_recording: u64,
}

#[cfg(test)]
mod command_log_tests {
    use super::*;

    /// Исход видеофото переживает любые другие команды: `last` их затирает, а диагностике нужен именно исход фото.
    #[test]
    fn the_last_capture_still_outcome_survives_later_commands() {
        let mut log = VideoProbeCommandLog::default();
        assert_eq!(log.last_capture_still, None, "команды видеофото не было");
        log.note(
            VideoProbeCommandKind::CaptureVideoStill,
            VideoProbeCommandOutcome::Rejected {
                reason: "слот занят".to_owned(),
            },
        );
        log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);
        assert_eq!(
            log.last_capture_still,
            Some(VideoProbeCommandOutcome::Rejected {
                reason: "слот занят".to_owned()
            })
        );
        assert_eq!(
            log.last.as_ref().map(|record| record.kind),
            Some(VideoProbeCommandKind::SetViewAssist)
        );
        log.note(
            VideoProbeCommandKind::CaptureVideoStill,
            VideoProbeCommandOutcome::Applied,
        );
        assert_eq!(log.last_capture_still, Some(VideoProbeCommandOutcome::Applied));
    }

    /// Итог подключения кодера живёт в собственном поле: чужие команды за время подключения его не затирают, а
    /// «принято, идёт» в журнал вообще не пишется.
    #[test]
    fn an_attach_outcome_is_kept_apart_from_other_commands_and_in_flight_is_not_logged() {
        let mut log = VideoProbeCommandLog::default();
        log.note(
            VideoProbeCommandKind::AttachEncoder,
            VideoProbeCommandOutcome::AttachInFlight,
        );
        assert_eq!(log.attach_completions, 0, "«идёт» не итог");
        assert_eq!(log.last, None, "«идёт» не запись журнала");

        // За время подключения рендер ответил на другую команду: `last` занят ею.
        log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);
        log.note(VideoProbeCommandKind::AttachEncoder, VideoProbeCommandOutcome::Applied);
        log.note(VideoProbeCommandKind::SetViewAssist, VideoProbeCommandOutcome::Applied);

        assert_eq!(log.attach_completions, 1);
        assert_eq!(log.last_attach_encoder, Some(VideoProbeCommandOutcome::Applied));
        assert_eq!(
            log.last.as_ref().map(|record| record.kind),
            Some(VideoProbeCommandKind::SetViewAssist),
            "`last` по-прежнему показывает последнюю команду"
        );
        assert_eq!(log.applied, 3);
    }

    /// Отмена подключения считается обработанной командой (ждущий итога не висит до срока), но отличима от успеха.
    #[test]
    fn a_cancelled_attach_counts_as_handled_and_is_distinct_from_success() {
        let mut log = VideoProbeCommandLog::default();
        log.note(
            VideoProbeCommandKind::AttachEncoder,
            VideoProbeCommandOutcome::AttachCancelled,
        );
        assert_eq!(log.rejected, 1);
        assert_eq!(log.attach_completions, 1);
        assert_eq!(log.last_attach_encoder, Some(VideoProbeCommandOutcome::AttachCancelled));
    }
}
