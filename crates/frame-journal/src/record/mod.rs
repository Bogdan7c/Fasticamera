//! Словарь записей журнала, схема v1 (ЗАМОРОЖЕНА: имена видов и полей менять нельзя).
//!
//! Одна запись — одна строка JSON. Вид записи — поле `k`, момент отдачи — поле `t` (CLOCK_BOOTTIME, нс; его
//! добавляет поток записи при записи строки, продюсер его не задаёт). Отсутствующее поле не пишется.
//!
//! Горячие виды (кадр, шаг, подача, пакет, тик, показ, события потерь) — фиксированные структуры без
//! `String`/`Vec`: создание записи не выделяет память. Строки есть только у заголовка, итога и `panic`.

mod action;
mod battery_current;
mod denoise;
mod discard;
mod encoder;
mod event;
mod frame;
mod input;
mod label;
mod lan_share;
mod line;
mod loss_detail;
mod pace;
mod power;
mod processing;
mod processing_lane;
mod scene;
mod screen;
mod screen_color;
mod speed;
mod stabilization;
mod three_a;

use serde::Serialize;

use crate::attribution::RecordOrigin;
use crate::ordinal::JournalOrdinal;
use crate::summary::ShaderSummaryLine;

pub use action::{ActionRecord, CameraFacing, ExposureTrackingPauseRecord, LensIntentGesture, LensStandbyDemand};
pub use battery_current::{BatteryCurrentRecord, CurrentSignConvention};
pub use denoise::{
    DENOISE_ALIGN_TILE_CAPACITY, DenoiseAlignModel, DenoiseAlignRecord, DenoiseAlignStatus, DenoiseAlignTile,
    DenoiseAlignTiles, DenoiseAnchorMissing, DenoiseContext, DenoiseFold, DenoiseFoldAlignment, DenoiseFrameRecord,
    DenoiseHistory, DenoiseKnobs, DenoiseLayersOn, DenoiseNoise, DenoiseNoiseSource, DenoiseOutcome,
    DenoisePlannedGpuMode, DenoisePolicy, DenoisePolicyState, DenoiseRecord, DenoiseResetCause, DenoiseRestart,
    DenoiseRestartReason, DenoiseSpatialKnobs, DenoiseSpatialMode, DenoiseStrength, DenoiseTemporalKnobs,
    DenoiseTileStatus,
};
pub use discard::{FrameDiscardCause, FrameDiscardPlace};
pub use encoder::{
    EncoderSubmitKind, EncoderSubmitOutcome, EncoderSubmitRecord, MuxerBackend, MuxerPacketOutcome, MuxerPacketRecord,
    MuxerTrack,
};
pub use event::{EventRecord, FrameLostReason, JournalOwnEvent, LossLane, StabilizationCause, ThermalLevel};
pub use frame::{CameraFrameRecord, MetaState, VideoStepGpuRecord, VideoStepOutcome, VideoStepRecord};
pub use input::{
    AnchoredAction, CameraFrameInput, ExposureBiasInput, ExposureTrackingPauseInput, FrameAnchor, InputAction,
    InputCause, InputClass, InputContext, InputKind, InputWireName, InvalidJsonPayload, LensIntentInput,
    LookRecipeInput, LookRecipeRecord, LossPlaceField, ManualExposureInput, MeteringPointInput, NoFields,
    QueueOverflowInput, RawJsonPayload, RecordBoundary, SensorConsumer, SensorDeliveryRecord, SensorWindow,
    SettingChangeEntry, SettingChangeInput, SettingsChangeInput, SettingsChangeRecord, SettingsStateInput,
    SettingsStateRecord, ThermalChangedInput, TorchInput, WhiteAdjustInput, WhiteFollowInput, WhiteFollowPauseInput,
    WhiteHeldInput, WhiteManualInput, WhiteTakeInput,
};
pub use label::StaticLabel;
pub use lan_share::{LanShareParseError, LanSharePhase, LanShareState};
pub(crate) use line::append_json_line;
pub use loss_detail::{FrameKey, LostRecordsDetail};
pub use pace::{
    AlignmentFate, AnswerFateRecord, AnswersTakenRecord, FrameSkipReason, GpuTimeFate, MeteringFate,
    PACE_RECORDS_VERSION, ShadowsFate, WhiteExchangeRecord,
};
pub use power::{ChargingState, PowerSampleRecord, PowerSource};
pub use processing::{
    LookFingerprint, ParamChange, ParamChangeSet, ProcessingParamsCause, ProcessingParamsEffect,
    ProcessingParamsFailure, ProcessingParamsRecord, ProcessingStage, ProcessingStageSet, ProcessingZoomRecord,
    StreamChangeCause, StreamChangeRecord, ZoomPlanChangedRecord, ZoomPlanKind, ZoomPlanRecord, ZoomPlanSource,
    ZoomSampling,
};
pub use processing_lane::ProcessingRecordError;
pub(crate) use processing_lane::{ProcessingLaneRecord, ProcessingLine, StampedProcessing};
pub use scene::{
    MemoryOwner, SCENE_ID_CAPACITY, SceneEndReason, SceneFrameMark, SceneFrameNotRecordedReason, SceneIdError,
    SceneJournalId, SceneJournalStream, SceneMemoryResetCause, SceneStreamChange, SceneStreamChangeCause,
};
pub use screen::{ScreenPresentedRecord, ScreenTickOutcome, ScreenTickRecord};
pub use screen_color::{ScreenColorInput, ScreenColorRecord, ScreenColorSpace};
pub use speed::{
    EncoderDrainTimings, EncoderOutputRecord, EncoderPresentOutcome, EncoderPresentRecord, EncoderWriteMode,
    HintReportOutcome, HintTargetUpdate, MuxerWriteRecord, PerformanceHintRecord, SpeedEncoderRecord,
    VideoStepCpuRecord,
};
pub use stabilization::{
    BoundedSeq, CAMERA_ID_CAPACITY, CameraOisMode, CapacityExceeded, GYRO_SAMPLES_PER_RECORD, GravityGate,
    GyroCoverage, GyroSample, GyroSamplesRecord, InlineText, OisGeometry, ParseLineError, RecordScalar,
    STAB_GRID_NODE_CAPACITY, STAB_GRID_SIDE_CAPACITY, STAB_GRID_VALUE_CAPACITY, STAB_MEMORY_WORDS, StabCameraState,
    StabConfigReason, StabConfigRecord, StabControlOp, StabControlRecord, StabDegradedReason, StabFrameRecord,
    StabGeometry, StabGeometrySource, StabGravity, StabGridRecord, StabGridSource, StabHorizon, StabHorizonBehavior,
    StabHorizonReference, StabIngest, StabInputRecord, StabLensFacing, StabLookAhead, StabMemory, StabMode,
    StabOrientation, StabOutcome, StabPushReport, StabRecordError, StabSpecJson, StabStreamKey, StabTiming,
    StabilizationRecord, TextTooLong, TimingFallback,
};
pub(crate) use stabilization::{StabilizationLine, StampedStabilization};
pub use three_a::{
    AE_ADJUSTMENT_CAPACITY, AdjustedParameter, AdjustmentCause, AeAdjustment, AeArea, AeAuthority, AeConvergence,
    AeFrameRecord, AeMeasurement, AeMeteringRecord, AeMeteringVerdict, AePointReleasedRecord, AeProposalNote,
    AeProposalReviewRecord, AeQuality, AeReach, AeRequestCause, AeRequestExposure, AeRequestLine, AeRequestRecord,
    AeRequestSource, AeSplit, AeStampEcho, AeStampRecord, AeStateReading, AeStats, AeTracking, AfStateReading,
    CommandRefusal, ExposureFrameRecord, ExposureRecord, FlickerProtectionMode, FocusFailure, FocusFrameRecord,
    FocusOutcomeKind, FocusPlanRecord, FocusProgressRecord, FocusRecord, FocusStateCause, FocusStateRecord,
    FollowPause, HeldWhiteRecord, InlineList, LensStateReading, LockState, LowLightShutter, ManualValue,
    MotionCapState, NormalizedRect, PointReleaseReason, PointReleaseResult, ProposalVerdict, ResultAnchor,
    ResultOrigin, SceneFlickerReading, SplitAnchorKind, StatsReason, StatsVerdict, StreamIntent, ThreeAParseError,
    ThreeARecord, ThreeARecordError, TorchModeRecord, TransitionKind, WHITE_SOURCE_NAME_CAPACITY, WhiteAppliedFrom,
    WhiteAxis, WhiteChromaticityRecord, WhiteFollowMode, WhiteFrameRecord, WhiteHintRecord, WhiteOriginRecord,
    WhitePointRecord, WhiteRamp, WhiteRecord, WhiteResumeRuleRecord, WhiteReveal, WhiteSourceName, WhiteStateCause,
    WhiteStateRecord,
};
pub(crate) use three_a::{StampedThreeA, ThreeALine};

/// Запись слоя «основа»: пишется всегда, пока журнал включён (E12). Вид — внутренний тег `k`.
///
/// С схемы 3 запись не `Copy`: записи-входы с произвольной JSON-нагрузкой (настройки, рецепт вида) держат её в куче за
/// указателем. Горячие виды (кадр, шаг, подача, пакет, тик, показ) по-прежнему значения фиксированного размера: их
/// создание не выделяет память.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum BaseRecord {
    CameraFrame(CameraFrameRecord),
    VideoStep(VideoStepRecord),
    VideoStepGpu(VideoStepGpuRecord),
    EncoderSubmit(EncoderSubmitRecord),
    MuxerPacket(MuxerPacketRecord),
    ScreenTick(ScreenTickRecord),
    ScreenPresented(ScreenPresentedRecord),
    Event(EventRecord),
    Action(ActionRecord),
    PowerSample(PowerSampleRecord),
    /// Ток и напряжение батареи раз в секунду (отдельный вид, не `power_sample`; схема остаётся 2).
    BatteryCurrent(BatteryCurrentRecord),
    /// Действие с привязкой к кадру и причиной записи (схема 3, E135/E136). В строке — тот же `k = "action"`, что у
    /// [`BaseRecord::Action`]: читатель различия не видит, а прежние места, пишущие действие без привязки, не меняются.
    #[serde(rename = "action")]
    AnchoredAction(AnchoredAction),
    /// Изменение настроек приложения (схема 3).
    SettingsChange(Box<SettingsChangeRecord>),
    /// Действующие настройки целиком, повторяются в начале файла журнала (схема 3, E136/E137).
    SettingsState(Box<SettingsStateRecord>),
    /// Рецепт вида картинки (схема 3).
    LookRecipe(Box<LookRecipeRecord>),
    /// Доставка датчиков потребителю на кадре (схема 3, E143).
    SensorDelivery(SensorDeliveryRecord),
    /// Ответы видеокарты слота дошли до решений на названном кадре (sim-11, вход).
    AnswersTaken(AnswersTakenRecord),
    /// Обмен «вопрос о белой — ответ — указание» между движком и рендером (sim-11, вход).
    WhiteExchange(WhiteExchangeRecord),
    /// Что стало с ответами видеокарты слота (sim-11, не вход).
    AnswerFate(AnswerFateRecord),
    /// Цветовое пространство экрана, в котором считается картинка (sim-11, вход).
    ScreenColor(ScreenColorRecord),
}

impl BaseRecord {
    /// Вид входа у НОВОЙ записи-входа: повтор состояния в начале файла (`cause = journal_file_start`) и не-входы —
    /// `None`. По нему приёмник решает, чью отметку происхождения забрать.
    pub(crate) fn new_input_kind(&self) -> Option<InputKind> {
        let repeated = match self {
            Self::AnchoredAction(anchored) => !anchored.cause.is_command(),
            Self::SettingsState(state) => !state.cause.is_command(),
            Self::LookRecipe(look) => !look.cause.is_command(),
            Self::ScreenColor(color) => !color.cause.is_command(),
            _ => false,
        };
        if repeated {
            return None;
        }
        self.input_class().input_kind()
    }

    /// Вход это или нет (E133). Исчерпывающий `match` без `_ =>`: новый вид основы не соберётся, пока ему не сказали.
    pub fn input_class(&self) -> InputClass {
        match self {
            Self::CameraFrame(_) => InputClass::Input(InputKind::CameraFrame),
            Self::PowerSample(_) => InputClass::Input(InputKind::PowerSample),
            Self::BatteryCurrent(_) => InputClass::Input(InputKind::BatteryCurrent),
            Self::SettingsChange(_) => InputClass::Input(InputKind::SettingsChange),
            Self::SettingsState(_) => InputClass::Input(InputKind::SettingsState),
            Self::LookRecipe(_) => InputClass::Input(InputKind::LookRecipe),
            Self::SensorDelivery(_) => InputClass::Input(InputKind::SensorDelivery),
            Self::AnswersTaken(_) => InputClass::Input(InputKind::AnswersTaken),
            Self::WhiteExchange(_) => InputClass::Input(InputKind::WhiteExchange),
            Self::ScreenColor(_) => InputClass::Input(InputKind::ScreenColor),
            Self::Action(action) => action.input_class(),
            Self::AnchoredAction(anchored) => anchored.action.input_class(),
            Self::Event(event) => event.input_class(),
            // Измерения конвейера и показа: наблюдения за решениями, не входы.
            Self::VideoStep(_) => InputClass::NotInput,
            Self::VideoStepGpu(_) => InputClass::NotInput,
            Self::EncoderSubmit(_) => InputClass::NotInput,
            Self::MuxerPacket(_) => InputClass::NotInput,
            Self::ScreenTick(_) => InputClass::NotInput,
            Self::ScreenPresented(_) => InputClass::NotInput,
            // Судьба ответа — решение телефона: порт считает своё и только сверяется.
            Self::AnswerFate(_) => InputClass::NotInput,
        }
    }

    /// Ключ кадра записи, если он у неё есть: по нему потерянная запись называет кадр (E139).
    pub fn frame_key(&self) -> Option<FrameKey> {
        match self {
            Self::CameraFrame(frame) => Some(FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::VideoStep(step) => Some(FrameKey {
                seq: step.seq,
                sensor_ns: step.sensor_ns,
            }),
            Self::VideoStepGpu(step) => Some(FrameKey {
                seq: step.seq,
                sensor_ns: step.sensor_ns,
            }),
            Self::EncoderSubmit(submit) => submit.seq.map(|seq| FrameKey {
                seq,
                sensor_ns: submit.sensor_ns,
            }),
            Self::SensorDelivery(delivery) => Some(FrameKey {
                seq: delivery.seq,
                sensor_ns: delivery.sensor_ns,
            }),
            Self::Event(event) => event.frame_key(),
            Self::ScreenColor(color) => Some(FrameKey {
                seq: color.seq,
                sensor_ns: color.sensor_ns,
            }),
            // Обе записи об ответах называют кадр, чья работа эти ответы дала.
            Self::AnswersTaken(answers) => Some(answers.source),
            Self::AnswerFate(fate) => Some(fate.source),
            // Обмен действует с кадра, на котором указание увидел рендер.
            Self::WhiteExchange(exchange) => Some(exchange.seen_on),
            // Привязка действия — кадр, который владелец успел обработать; нужен и `seq`, и время.
            Self::AnchoredAction(anchored) => anchored.after.and_then(|anchor| {
                anchor.seq.map(|seq| FrameKey {
                    seq,
                    sensor_ns: anchor.sensor_ns,
                })
            }),
            Self::MuxerPacket(_)
            | Self::ScreenTick(_)
            | Self::ScreenPresented(_)
            | Self::Action(_)
            | Self::PowerSample(_)
            | Self::BatteryCurrent(_)
            | Self::SettingsChange(_)
            | Self::SettingsState(_)
            | Self::LookRecipe(_) => None,
        }
    }
}

/// Запись пробного слоя: только для тестов механизма слоёв.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProbeRecord {
    pub value: u64,
}

/// Содержимое очереди: запись основы, запись слоя, запись пробного слоя (в тестах), событие самого журнала или
/// сводка шейдера.
///
/// Сериализуется «прозрачно»: у каждого варианта свой тег `k`, лишнего уровня вложенности нет.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum QueuedRecord {
    Base(BaseRecord),
    /// Запись основы с названным происхождением (`origin`): действия прогона на ПК и правки агента. Телефон таких не
    /// создаёт; тело в `Box`, поэтому запись очереди не растёт.
    Attributed(Box<AttributedRecord>),
    /// Запись слоя «Скорость и кодер».
    SpeedEncoder(SpeedEncoderRecord),
    /// Запись слоя «Stabilization & Gyro»: с полосы слоя (упакована потоком записи) или редкая `stab_config`
    /// из основной очереди. Тело в `Box`, поэтому запись очереди не растёт.
    Stabilization(StabilizationLine),
    /// Запись слоя `denoise` или `processing_zoom` с полосы `processing` (упакована потоком записи).
    Processing(ProcessingLine),
    /// Запись слоя `exposure`, `white` или `focus` с полосы `three_a` (упакована потоком записи).
    ThreeA(ThreeALine),
    #[cfg(test)]
    Probe(ProbeLine),
    Journal(JournalOwnLine),
    /// Сводка шейдера. Приходит с полосы сводок и упаковывается потоком записи (`Box` держит запись очереди
    /// того же размера, что и раньше: сами числа лежат в куче и только в занятой части).
    Summary(Box<ShaderSummaryLine>),
}

/// Запись основы вместе с тем, кто её вход подал: в строке те же поля и ещё `origin`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct AttributedRecord {
    pub origin: RecordOrigin,
    #[serde(flatten)]
    pub record: BaseRecord,
}

/// Строка пробного слоя `{"k":"probe",...}`.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub(crate) enum ProbeLine {
    Probe(ProbeRecord),
}

/// Строка события журнала `{"k":"event","event":"panic",...}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub(crate) enum JournalOwnLine {
    Event(JournalOwnEvent),
}

/// Запись полосы приёмника вместе с меткой: то, что нужно приёмнику, когда полоса не приняла запись (E139). Запись
/// возвращается из отказавшей очереди целиком, поэтому номер и ключ кадра берутся без копирования на горячем пути.
pub(crate) trait StampedLaneRecord {
    /// Сквозной номер записи.
    fn ordinal(&self) -> JournalOrdinal;
    /// Ключ кадра записи, если он есть.
    fn frame_key(&self) -> Option<FrameKey>;
}

/// Запись очереди вместе с меткой момента отдачи (BOOTTIME, нс) и сквозным номером `n` (E134).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StampedRecord {
    pub timestamp_ns: u64,
    pub ordinal: JournalOrdinal,
    pub record: QueuedRecord,
}

impl StampedLaneRecord for StampedRecord {
    fn ordinal(&self) -> JournalOrdinal {
        self.ordinal
    }

    fn frame_key(&self) -> Option<FrameKey> {
        self.record.frame_key()
    }
}

impl StampedRecord {
    /// Событие `journal_records_lost` самого журнала: сколько записей потеряно в полосе `lane` и что о них известно.
    /// Номер берёт поток записи в момент создания события, как у любой записи.
    pub(crate) fn records_lost(
        tally: crate::loss::LossTally,
        lane: LossLane,
        timestamp_ns: u64,
        ordinal: JournalOrdinal,
    ) -> Self {
        Self {
            timestamp_ns,
            ordinal,
            record: QueuedRecord::journal_event(JournalOwnEvent::JournalRecordsLost {
                count: tally.count,
                lane,
                detail: Box::new(tally.detail),
            }),
        }
    }
}

impl QueuedRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::Base(record) => base_kind_name(record),
            Self::Attributed(attributed) => base_kind_name(&attributed.record),
            Self::SpeedEncoder(record) => record.kind_name(),
            Self::Stabilization(line) => line.kind_name(),
            Self::Processing(line) => line.kind_name(),
            Self::ThreeA(line) => line.kind_name(),
            #[cfg(test)]
            Self::Probe(_) => "probe",
            Self::Journal(_) => "event",
            Self::Summary(_) => "shader_summary",
        }
    }

    /// Имя события, если это событие (ключ карты `footer.events`).
    pub(crate) fn event_name(&self) -> Option<&'static str> {
        match self {
            Self::Base(BaseRecord::Event(event)) => Some(event.name()),
            Self::Attributed(attributed) => match &attributed.record {
                BaseRecord::Event(event) => Some(event.name()),
                _ => None,
            },
            Self::Journal(JournalOwnLine::Event(event)) => Some(event.name()),
            _ => None,
        }
    }

    /// Событие самого журнала (потери, паника).
    pub(crate) fn journal_event(event: JournalOwnEvent) -> Self {
        Self::Journal(JournalOwnLine::Event(event))
    }

    /// Ключ кадра записи для учёта потерь. Записи слоёв (кроме `stab_config` и пробной) сюда не попадают: они едут своими
    /// полосами и называют кадр по сырой записи до упаковки (`StampedLaneRecord`).
    pub(crate) fn frame_key(&self) -> Option<FrameKey> {
        match self {
            Self::Base(record) => record.frame_key(),
            Self::Attributed(attributed) => attributed.record.frame_key(),
            Self::SpeedEncoder(record) => record.frame_key(),
            Self::Stabilization(_) | Self::Processing(_) | Self::ThreeA(_) | Self::Journal(_) | Self::Summary(_) => {
                None
            }
            #[cfg(test)]
            Self::Probe(_) => None,
        }
    }

    /// Вход это или нет (E133). Записи слоёв и события самого журнала — решения и наблюдения, не входы; запись основы
    /// решает своя исчерпывающая функция. Нужна тестам, которые сверяют разметку с тем, что реально пишется в файл.
    #[cfg(test)]
    pub fn input_class(&self) -> InputClass {
        match self {
            Self::Base(record) => record.input_class(),
            Self::Attributed(attributed) => attributed.record.input_class(),
            Self::SpeedEncoder(_)
            | Self::Stabilization(_)
            | Self::Processing(_)
            | Self::ThreeA(_)
            | Self::Journal(_)
            | Self::Summary(_) => InputClass::NotInput,
            #[cfg(test)]
            Self::Probe(_) => InputClass::NotInput,
        }
    }

    /// Паника: после неё поток записи сбрасывает буфер на диск в ближайший такт.
    pub(crate) fn is_panic(&self) -> bool {
        matches!(
            self,
            Self::Journal(JournalOwnLine::Event(JournalOwnEvent::Panic { .. }))
        )
    }
}

fn base_kind_name(record: &BaseRecord) -> &'static str {
    match record {
        BaseRecord::CameraFrame(_) => "camera_frame",
        BaseRecord::VideoStep(_) => "video_step",
        BaseRecord::VideoStepGpu(_) => "video_step_gpu",
        BaseRecord::EncoderSubmit(_) => "encoder_submit",
        BaseRecord::MuxerPacket(_) => "muxer_packet",
        BaseRecord::ScreenTick(_) => "screen_tick",
        BaseRecord::ScreenPresented(_) => "screen_presented",
        BaseRecord::Event(_) => "event",
        BaseRecord::Action(_) => "action",
        BaseRecord::PowerSample(_) => "power_sample",
        BaseRecord::BatteryCurrent(_) => "battery_current",
        BaseRecord::AnchoredAction(_) => "action",
        BaseRecord::SettingsChange(_) => "settings_change",
        BaseRecord::SettingsState(_) => "settings_state",
        BaseRecord::LookRecipe(_) => "look_recipe",
        BaseRecord::SensorDelivery(_) => "sensor_delivery",
        BaseRecord::AnswersTaken(_) => "answers_taken",
        BaseRecord::WhiteExchange(_) => "white_exchange",
        BaseRecord::AnswerFate(_) => "answer_fate",
        BaseRecord::ScreenColor(_) => "screen_color",
    }
}

impl From<StabConfigRecord> for QueuedRecord {
    fn from(record: StabConfigRecord) -> Self {
        Self::Stabilization(StabilizationLine::StabConfig(Box::new(record)))
    }
}

impl From<SpeedEncoderRecord> for QueuedRecord {
    fn from(record: SpeedEncoderRecord) -> Self {
        Self::SpeedEncoder(record)
    }
}

impl From<BaseRecord> for QueuedRecord {
    fn from(record: BaseRecord) -> Self {
        Self::Base(record)
    }
}

#[cfg(test)]
mod battery_current_tests;
#[cfg(test)]
mod input_record_tests;
#[cfg(test)]
mod speed_tests;
#[cfg(test)]
mod tests;
