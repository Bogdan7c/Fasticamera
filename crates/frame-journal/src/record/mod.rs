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
mod label;
mod lan_share;
mod line;
mod power;
mod processing;
mod processing_lane;
mod scene;
mod screen;
mod speed;
mod stabilization;
mod three_a;

use serde::Serialize;

use crate::summary::ShaderSummaryLine;

pub use action::{ActionRecord, CameraFacing};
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
pub use label::StaticLabel;
pub use lan_share::{LanShareParseError, LanSharePhase, LanShareState};
pub(crate) use line::append_json_line;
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
pub use speed::{
    EncoderOutputRecord, EncoderPresentOutcome, EncoderPresentRecord, EncoderWriteMode, HintReportOutcome,
    HintTargetUpdate, MuxerWriteRecord, PerformanceHintRecord, SpeedEncoderRecord, VideoStepCpuRecord,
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
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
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

/// Запись очереди вместе с меткой момента отдачи (BOOTTIME, нс).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StampedRecord {
    pub timestamp_ns: u64,
    pub record: QueuedRecord,
}

impl QueuedRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::Base(record) => base_kind_name(record),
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
            Self::Journal(JournalOwnLine::Event(event)) => Some(event.name()),
            _ => None,
        }
    }

    /// Событие самого журнала (потери, паника).
    pub(crate) fn journal_event(event: JournalOwnEvent) -> Self {
        Self::Journal(JournalOwnLine::Event(event))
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
mod speed_tests;
#[cfg(test)]
mod tests;
