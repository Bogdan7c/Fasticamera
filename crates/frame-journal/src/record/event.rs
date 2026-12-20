//! События (`k = "event"`): сбои и странности, которые их владелец пишет сам, в момент сбоя (FR4).
//!
//! Все события — слой «основа»: они пишутся при любом наборе слоёв.

use serde::Serialize;

use super::denoise::{DenoiseResetCause, DenoiseRestartReason};
use super::discard::{FrameDiscardCause, FrameDiscardPlace};
use super::label::StaticLabel;
use super::lan_share::LanSharePhase;
use super::processing::{ProcessingParamsEffect, ProcessingParamsFailure};
use super::scene::{
    MemoryOwner, SceneEndReason, SceneFrameNotRecordedReason, SceneJournalId, SceneJournalStream,
    SceneMemoryResetCause, SceneStreamChange,
};
use super::three_a::{CommandRefusal, FocusFailure, ResultOrigin};

/// Причина потери кадра (`frame_lost.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameLostReason {
    CameraLost,
    QueueOverflow,
    EncoderBusy,
    EncoderError,
    RenderNotLive,
    NonMonotonic,
}

/// Уровень нагрева по шкале Android (`thermal_changed`); имена совпадают со шкалой `ThermalStatus` проекта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalLevel {
    None,
    Light,
    Moderate,
    Severe,
    Critical,
    Emergency,
    Shutdown,
}

/// Причина деградации стабилизатора на кадре (`stabilization_degraded.cause`, E31).
///
/// Пять значений описывают, почему кадр не получил полной стабилизации: кадр не дошёл до стабилизатора
/// (`no_geometry`, `bad_timing`) или гироскоп не покрыл окно кадра (`gyro_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizationCause {
    /// У кадра нет геометрии камеры.
    NoGeometry,
    /// Время кадра негодно.
    BadTiming,
    /// В окне кадра нет отсчётов гироскопа.
    GyroNoSamples,
    /// В окне кадра дыра в отсчётах гироскопа.
    GyroGap,
    /// В окне кадра нечисловые отсчёты гироскопа.
    GyroNonFinite,
}

/// События, которые отдают системы-владельцы сбоев. Вложенный тег — поле `event`.
///
/// События самого журнала (`journal_records_lost`, `panic`) отдаёт только журнал: см. [`super::JournalOwnEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventRecord {
    /// Кадр потерян. Ключи `seq`/`sensor_ns`/`pts_ns` пишутся только те, что реально известны владельцу.
    FrameLost {
        reason: FrameLostReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sensor_ns: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pts_ns: Option<i64>,
        /// Сколько кадров потеряно этим событием, если больше одного или кадры не имеют своих ключей:
        /// камера сообщает о потере пачкой (разрыв номеров кадров), а не по кадру.
        #[serde(skip_serializing_if = "Option::is_none")]
        lost_frames: Option<u32>,
        /// Номер кадра Camera2 (`frame_number`), на котором владелец заметил потерю, если он известен.
        #[serde(skip_serializing_if = "Option::is_none")]
        frame_number: Option<i64>,
    },
    /// Кадр выброшен сознательно, без шага видео (sim-04d): сменилась камера, закрылся путь, кадр опоздал. Не потеря
    /// скорости — та остаётся `frame_lost`. [`EventRecord::frame_discarded`].
    FrameDiscarded {
        seq: u64,
        sensor_ns: i64,
        place: FrameDiscardPlace,
        cause: FrameDiscardCause,
    },
    /// Состояние раздачи сцен по Wi-Fi (sim-05): фаза, открытые соединения и отданные байты. Раздача грузит процессор,
    /// сеть и накопитель во время видео и RAW-сцены, поэтому журнал называет её. [`EventRecord::lan_share`].
    LanShare {
        phase: LanSharePhase,
        connections: u32,
        bytes_sent: u64,
    },
    /// Хвост стопа не дождался кадра границы за срок. Поля (sim-04d) говорят, чего не хватило файлу: граница стопа и
    /// последний записанный кадр (метки сенсора); неизвестное не пишется.
    StopTailTimeout {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_written_sensor_ns: Option<i64>,
    },
    VideoChainLeaked,
    StepRingLeaked,
    TeardownBlockingFallback,
    EncoderLost,
    StepSubmitFailed,
    VideoClockFailed,
    IspRecordFailed,
    ImportCacheReimport,
    /// Стабилизация деградировала на кадре (E31): ключ кадра и причина. На проводе — событие
    /// `stabilization_degraded`. Прежнее событие без ключа кадра и причины удалено: все владельцы отдают этот вид.
    /// Ключи `seq`/`sensor_ns` пишутся только те, что известны владельцу (кадр, не дошедший до подачи, может их не
    /// иметь).
    #[serde(rename = "stabilization_degraded")]
    StabilizationDegradedAt {
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sensor_ns: Option<i64>,
        cause: StabilizationCause,
    },
    /// Память шумодава начата заново (сессия 04, E36): пишется при отправке шага на каждый CPU-перезапуск памяти,
    /// при любом наборе слоёв. `cause` — причина, известная владельцу кадра: запрос сброса или пересоздание
    /// шумодава (`recreated_*` при `reason = first_frame`); нет — причины снаружи не было.
    DenoiseReset {
        seq: u64,
        sensor_ns: i64,
        reason: DenoiseRestartReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        cause: Option<DenoiseResetCause>,
    },
    /// GPU не принял решение совмещения и потребовал сброс памяти (сессия 04, E36): пишется после забега шага.
    /// Числа — то, на чём решал решатель.
    DenoiseGpuReset {
        seq: u64,
        sensor_ns: i64,
        usable_tiles: u32,
        inlier_tiles: u32,
        required_inliers: u32,
    },
    /// Параметры ISP кадра не посчитаны (сессия 04). `effect` отличает «взяты прежние, кадр обработан» от «параметров
    /// нет, кадр не показан»: счётчики старой диагностики их различают, и журналу это различие нужно тоже.
    ProcessingParamsFailed {
        seq: u64,
        sensor_ns: i64,
        reason: ProcessingParamsFailure,
        effect: ProcessingParamsEffect,
    },
    /// Фокусировка по тапу не удалась (сессия 05): камера не нашла фокус, срок вышел или триггер не дошёл. Пишется при
    /// любом наборе слоёв (FR4); удачный исход в события не идёт (он виден в записях слоя `focus`).
    FocusFailed {
        request: u64,
        outcome: FocusFailure,
    },
    /// Команда «взять белое у источника» отклонена до отправки заявки (сессия 05): белое не менялось.
    WhiteTakeRefused {
        reason: CommandRefusal,
    },
    /// Замер AE не получил результата (сессия 05): ошибка исполнителя замера. Ключи кадра пишутся те, что известны.
    /// `reason` — метка из словаря владельца замера (`snake_case`).
    AeMeasurementFailed {
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sensor_ns: Option<i64>,
        reason: StaticLabel,
    },
    /// Метка экспозиции запроса не вернулась с результатом кадра (сессия 05, 14q): замер этого кадра невозможен.
    /// `origin` отличает «нет контекста запроса» (`unknown`) от «запись вытеснена из таблицы» (`repeating`).
    ExposureStampLost {
        seq: u64,
        sensor_ns: i64,
        origin: ResultOrigin,
    },
    StreamDegraded {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<StaticLabel>,
    },
    ArmFailed {
        reason: StaticLabel,
    },
    AttachTimeout,
    /// Старт записи не удался после того, как журнал уже открыт (носитель, кодер, прогрев превью и т. п.).
    /// `reason` — метка причины из словаря владельца старта записи (`snake_case`).
    StartFailed {
        reason: StaticLabel,
    },
    ThermalChanged {
        from: ThermalLevel,
        to: ThermalLevel,
    },
    AutoStop {
        reason: StaticLabel,
    },
    MuxerFailure {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<StaticLabel>,
    },
    /// Сводка шейдера стадии `stage` недоступна, хотя её слой включён (двойники шейдеров не построены, чтение сводки
    /// отказало): кадры идут без сводки, картинка не меняется. Пишется один раз за взвод (FR4: сбой виден всегда).
    /// `reason` — метка из словаря владельца стадии (`snake_case`), полный текст ошибки — в текстовом логе.
    ShaderSummaryUnavailable {
        stage: StaticLabel,
        reason: StaticLabel,
    },
    /// Сцена началась (sim-04, FR85): номер сцены, первый записываемый кадр и длина разгона. Строится
    /// [`EventRecord::scene_started`].
    SceneStarted {
        scene_id: SceneJournalId,
        first_sequence: u64,
        warm_up_ns: u64,
    },
    /// Разгон сцены кончился на кадре `seq`: с него сцена «готова» (FR85). [`EventRecord::scene_warm_up_ended`].
    SceneWarmUpEnded {
        seq: u64,
        sensor_ns: i64,
    },
    /// Рекордер не записал кадр (очередь полна или буфер не читается): это конец сцены (FR69). Потеря кадра камерой — не
    /// это событие, а `frame_lost` (E68). `stream` — какой камеры кадр: у второй камеры номера свои.
    /// [`EventRecord::scene_frame_not_recorded`].
    SceneFrameNotRecorded {
        stream: SceneJournalStream,
        seq: u64,
        sensor_ns: i64,
        reason: SceneFrameNotRecordedReason,
    },
    /// Рекордер выбросил кадры, уже принятые от камеры (при смене потока: объектив, перезапуск сессии). Это НЕ конец
    /// сцены, но пропуск назван: меток времени у выброшенных кадров рекордер не видит, поэтому событие одно на весь
    /// отрезок номеров, а не по событию на кадр. [`EventRecord::scene_frames_discarded`].
    SceneFramesDiscarded {
        stream: SceneJournalStream,
        first_seq: u64,
        last_seq: u64,
        count: u64,
        reason: SceneFrameNotRecordedReason,
    },
    /// Посреди сцены сменился поток камеры (переворот, объектив, пересборка сессии), сцена продолжается. Событие есть на
    /// каждую смену, даже если рекордер не выбросил ни кадра: иначе пауза в кадрах осталась бы в журнале без причины.
    /// [`EventRecord::scene_stream_changed`].
    SceneStreamChanged(SceneStreamChange),
    /// Поток второй камеры кончился и за срок не вернулся, сцена идёт дальше с одной основной (переворот на
    /// фронтальную закрывает вторую камеру). `last_*` — последний записанный кадр потока; нет — не было ни одного.
    /// [`EventRecord::scene_stream_ended`].
    SceneStreamEnded {
        stream: SceneJournalStream,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_sensor_ns: Option<i64>,
    },
    /// Сцена кончилась. `last_seq` — последний записанный кадр; нет — не записано ни одного. [`EventRecord::scene_ended`].
    SceneEnded {
        reason: SceneEndReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_seq: Option<u64>,
    },
    /// Память алгоритма сброшена перед кадром `seq` потока `stream` на старте сцены (E91, E99): по записи на каждого
    /// владельца. Номера и метки кадров у потоков свои, поэтому поток назван всегда. [`EventRecord::memory_reset`].
    MemoryReset {
        stream: SceneJournalStream,
        seq: u64,
        sensor_ns: i64,
        owner: MemoryOwner,
        cause: SceneMemoryResetCause,
    },
}

impl EventRecord {
    /// Имя события, как оно записано в поле `event` (ключ карты `footer.events`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::FrameLost { .. } => "frame_lost",
            Self::FrameDiscarded { .. } => "frame_discarded",
            Self::LanShare { .. } => "lan_share",
            Self::StopTailTimeout { .. } => "stop_tail_timeout",
            Self::VideoChainLeaked => "video_chain_leaked",
            Self::StepRingLeaked => "step_ring_leaked",
            Self::TeardownBlockingFallback => "teardown_blocking_fallback",
            Self::EncoderLost => "encoder_lost",
            Self::StepSubmitFailed => "step_submit_failed",
            Self::VideoClockFailed => "video_clock_failed",
            Self::IspRecordFailed => "isp_record_failed",
            Self::ImportCacheReimport => "import_cache_reimport",
            Self::StabilizationDegradedAt { .. } => "stabilization_degraded",
            Self::DenoiseReset { .. } => "denoise_reset",
            Self::DenoiseGpuReset { .. } => "denoise_gpu_reset",
            Self::ProcessingParamsFailed { .. } => "processing_params_failed",
            Self::FocusFailed { .. } => "focus_failed",
            Self::WhiteTakeRefused { .. } => "white_take_refused",
            Self::AeMeasurementFailed { .. } => "ae_measurement_failed",
            Self::ExposureStampLost { .. } => "exposure_stamp_lost",
            Self::StreamDegraded { .. } => "stream_degraded",
            Self::ArmFailed { .. } => "arm_failed",
            Self::AttachTimeout => "attach_timeout",
            Self::StartFailed { .. } => "start_failed",
            Self::ThermalChanged { .. } => "thermal_changed",
            Self::AutoStop { .. } => "auto_stop",
            Self::MuxerFailure { .. } => "muxer_failure",
            Self::ShaderSummaryUnavailable { .. } => "shader_summary_unavailable",
            Self::SceneStarted { .. } => "scene_started",
            Self::SceneWarmUpEnded { .. } => "scene_warm_up_ended",
            Self::SceneFrameNotRecorded { .. } => "scene_frame_not_recorded",
            Self::SceneFramesDiscarded { .. } => "scene_frames_discarded",
            Self::SceneStreamChanged(_) => "scene_stream_changed",
            Self::SceneStreamEnded { .. } => "scene_stream_ended",
            Self::SceneEnded { .. } => "scene_ended",
            Self::MemoryReset { .. } => "memory_reset",
        }
    }
}

/// Какая полоса приёмника потеряла записи (поле `lane` события `journal_records_lost`).
///
/// Основная полоса — прежний вид события без поля: старые журналы и инструмент на ПК не меняются.
/// Потеря полосы сводок пишется тем же событием с `"lane":"summary"`, потеря широкой полосы слоя `stabilization` —
/// с `"lane":"stabilization"`, потеря полосы `processing` — с `"lane":"processing"`, потеря полосы `three_a` — с `"lane":"three_a"` (расширения
/// схемы 1 без смены версии).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LossLane {
    /// Основная очередь записей.
    Base,
    /// Полоса сводок шейдера.
    Summary,
    /// Широкая полоса слоя `stabilization`.
    Stabilization,
    /// Полоса `processing` слоёв `denoise` и `processing_zoom`.
    Processing,
    /// Полоса `three_a` слоёв `exposure`, `white` и `focus`.
    ThreeA,
}

impl LossLane {
    fn is_base(&self) -> bool {
        *self == Self::Base
    }
}

/// События, которые пишет только сам журнал. Строки допустимы: это редкие записи, не горячий путь.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum JournalOwnEvent {
    /// Столько записей журнала потеряно (очередь или полоса сводок полна, предыстория вытеснена, запись на диск
    /// не удалась).
    JournalRecordsLost {
        count: u64,
        /// Откуда потеря; для основной очереди поле не пишется.
        #[serde(skip_serializing_if = "LossLane::is_base")]
        lane: LossLane,
    },
    /// Паника в потоке приложения.
    Panic { thread: String, message: String },
}

impl JournalOwnEvent {
    /// Имя события в поле `event`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::JournalRecordsLost { .. } => "journal_records_lost",
            Self::Panic { .. } => "panic",
        }
    }
}
