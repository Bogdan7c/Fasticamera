//! Записи слоёв `exposure`, `white`, `focus` (сессия 05, FR38–FR40) и полоса `three_a`, по которой они едут.
//!
//! Устройство полосы повторяет `processing` и слой `stabilization`: запись — значение фиксированного размера
//! (`Copy`, без `String`/`Vec`), полоса — `sync_channel` с заранее выделенными местами, отдача — копирование без
//! аллокации и замка. На потоке записи тело упаковывается в `Box` по размеру вида, поэтому основная очередь не растёт,
//! а предыстория держит каждую запись ровно её размера.
//!
//! Записи делятся по слоям на уровне типов: `emit_exposure` принимает только [`ExposureRecord`], `emit_white` — только
//! [`WhiteRecord`], `emit_focus` — только [`FocusRecord`]. Запись физически не может попасть не в тот слой (E13).
//!
//! Правила чисел: число, которое не конечно, пишется как `null` (см. [`numbers`]); отсутствующее значение не
//! пишется вовсе. Все записи умеют читаться обратно: [`ThreeARecord::parse_line`] читает целую строку журнала.
//!
//! Карта файлов: `vocab` — общие перечни; `exposure/` — слой `exposure`; `white` — слой `white`; `focus` — слой `focus`;
//! `numbers` и `list` — вспомогательные контейнеры чисел и поправок.

mod exposure;
mod focus;
mod list;
pub(crate) mod numbers;
mod vocab;
mod white;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use exposure::{
    AE_ADJUSTMENT_CAPACITY, AdjustedParameter, AdjustmentCause, AeAdjustment, AeArea, AeAuthority, AeConvergence,
    AeFrameRecord, AeMeasurement, AeMeteringRecord, AeMeteringVerdict, AePointReleasedRecord, AeProposalNote,
    AeProposalReviewRecord, AeQuality, AeReach, AeRequestCause, AeRequestExposure, AeRequestLine, AeRequestRecord,
    AeRequestSource, AeSplit, AeStampEcho, AeStampRecord, AeStats, AeTracking, ExposureFrameRecord, ExposureRecord,
    LowLightShutter, MotionCapState, PointReleaseReason, PointReleaseResult, ProposalVerdict, ResultAnchor,
    SplitAnchorKind, StatsReason, StatsVerdict,
};
pub use focus::{
    FocusFrameRecord, FocusPlanRecord, FocusProgressRecord, FocusRecord, FocusStateCause, FocusStateRecord,
};
pub use list::InlineList;
pub use vocab::{
    AeStateReading, AfStateReading, CommandRefusal, FlickerProtectionMode, FocusFailure, FocusOutcomeKind, FollowPause,
    LensStateReading, LockState, ManualValue, NormalizedRect, ResultOrigin, SceneFlickerReading, StreamIntent,
    TorchModeRecord, TransitionKind, WhiteAxis,
};
pub use white::{
    HeldWhiteRecord, WHITE_SOURCE_NAME_CAPACITY, WhiteAppliedFrom, WhiteChromaticityRecord, WhiteFollowMode,
    WhiteFrameRecord, WhiteHintRecord, WhiteOriginRecord, WhitePointRecord, WhiteRamp, WhiteRecord,
    WhiteResumeRuleRecord, WhiteReveal, WhiteSourceName, WhiteStateCause, WhiteStateRecord,
};

use super::{CapacityExceeded, TextTooLong};

/// Запись слоя 3A не собрана: она не попадёт в журнал, а потеря будет посчитана и видна в итоге (и один раз попадёт
/// в лог).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ThreeARecordError {
    /// Имя источника белого длиннее встроенного текста.
    #[error("white source name: {0}")]
    SourceName(#[from] TextTooLong),
    /// Поправок запроса экспозиции больше ёмкости записи.
    #[error("ae_request adjustments: {0}")]
    Adjustments(#[from] CapacityExceeded),
}

/// Запись полосы `three_a`: запись одного из трёх слоёв. Вид записи — внутренний тег `k` вложенного слоя.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ThreeARecord {
    Exposure(ExposureRecord),
    White(WhiteRecord),
    Focus(FocusRecord),
}

impl ThreeARecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Exposure(record) => record.kind_name(),
            Self::White(record) => record.kind_name(),
            Self::Focus(record) => record.kind_name(),
        }
    }

    /// Читает строку журнала `{"t":..,"k":"<вид>",...}` обратно: метка времени (BOOTTIME, нс) и запись.
    ///
    /// Тело читается прямо в структуру вида (поля `t` и `k` для неё лишние и пропускаются). Числа внутри вложенных
    /// перечислений с тегом serde читает через буфер `f64`; кратчайшая запись `f32` при этом возвращается в те же биты
    /// (закреплено тестом `numbers_nested_in_tagged_enums_read_back_exactly…`). Другие виды журнала —
    /// [`ThreeAParseError::NotThreeA`].
    pub fn parse_line(line: &str) -> Result<(u64, Self), ThreeAParseError> {
        #[derive(Deserialize)]
        struct Envelope<'a> {
            t: u64,
            #[serde(borrow)]
            k: std::borrow::Cow<'a, str>,
        }
        let envelope: Envelope<'_> = serde_json::from_str(line).map_err(ThreeAParseError::Malformed)?;
        let record = match &*envelope.k {
            "ae_frame" => Self::Exposure(ExposureRecord::AeFrame(parse_body(line)?)),
            "ae_metering" => Self::Exposure(ExposureRecord::AeMetering(parse_body(line)?)),
            "ae_proposal_review" => Self::Exposure(ExposureRecord::AeProposalReview(parse_body(line)?)),
            "ae_request" => Self::Exposure(ExposureRecord::AeRequest(parse_body(line)?)),
            "ae_point_released" => Self::Exposure(ExposureRecord::AePointReleased(parse_body(line)?)),
            "exposure_frame" => Self::Exposure(ExposureRecord::ExposureFrame(parse_body(line)?)),
            "white_frame" => Self::White(WhiteRecord::WhiteFrame(parse_body(line)?)),
            "white_state" => Self::White(WhiteRecord::WhiteState(parse_body(line)?)),
            "white_hint" => Self::White(WhiteRecord::WhiteHint(parse_body(line)?)),
            "focus_frame" => Self::Focus(FocusRecord::FocusFrame(parse_body(line)?)),
            "focus_state" => Self::Focus(FocusRecord::FocusState(parse_body(line)?)),
            other => return Err(ThreeAParseError::NotThreeA(other.to_owned())),
        };
        Ok((envelope.t, record))
    }

    /// Компактная форма для потока записи: каждая запись занимает ровно свой размер. Вызывается на потоке записи, не
    /// на горячем пути.
    pub(crate) fn pack_for_writer(self) -> ThreeALine {
        match self {
            Self::Exposure(ExposureRecord::AeFrame(record)) => ThreeALine::AeFrame(Box::new(record)),
            Self::Exposure(ExposureRecord::AeMetering(record)) => ThreeALine::AeMetering(Box::new(record)),
            Self::Exposure(ExposureRecord::AeProposalReview(record)) => ThreeALine::AeProposalReview(Box::new(record)),
            Self::Exposure(ExposureRecord::AeRequest(record)) => ThreeALine::AeRequest(Box::new(record)),
            Self::Exposure(ExposureRecord::AePointReleased(record)) => ThreeALine::AePointReleased(Box::new(record)),
            Self::Exposure(ExposureRecord::ExposureFrame(record)) => ThreeALine::ExposureFrame(Box::new(record)),
            Self::White(WhiteRecord::WhiteFrame(record)) => ThreeALine::WhiteFrame(Box::new(record)),
            Self::White(WhiteRecord::WhiteState(record)) => ThreeALine::WhiteState(Box::new(record)),
            Self::White(WhiteRecord::WhiteHint(record)) => ThreeALine::WhiteHint(Box::new(record)),
            Self::Focus(FocusRecord::FocusFrame(record)) => ThreeALine::FocusFrame(Box::new(record)),
            Self::Focus(FocusRecord::FocusState(record)) => ThreeALine::FocusState(Box::new(record)),
        }
    }
}

impl From<ExposureRecord> for ThreeARecord {
    fn from(record: ExposureRecord) -> Self {
        Self::Exposure(record)
    }
}

impl From<WhiteRecord> for ThreeARecord {
    fn from(record: WhiteRecord) -> Self {
        Self::White(record)
    }
}

impl From<FocusRecord> for ThreeARecord {
    fn from(record: FocusRecord) -> Self {
        Self::Focus(record)
    }
}

/// Тело строки читается прямо в структуру вида.
fn parse_body<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, ThreeAParseError> {
    serde_json::from_str(line).map_err(ThreeAParseError::Malformed)
}

/// Строка журнала не читается как запись слоёв `exposure`, `white`, `focus`.
#[derive(Debug, Error)]
pub enum ThreeAParseError {
    /// Не JSON, нет `t`/`k` или тело не сходится со схемой вида.
    #[error("malformed journal line: {0}")]
    Malformed(serde_json::Error),
    /// Вид строки не из видов этих слоёв (основа, другой слой).
    #[error("`{0}` is not a 3A layer record")]
    NotThreeA(String),
}

/// Запись полосы вместе с меткой момента отдачи (BOOTTIME, нс). Едет по полосе целиком (`Copy`).
#[derive(Clone, Copy)]
pub(crate) struct StampedThreeA {
    pub timestamp_ns: u64,
    pub ordinal: crate::ordinal::JournalOrdinal,
    pub record: ThreeARecord,
}

impl ThreeARecord {
    /// Ключ кадра записи, если он у неё есть (для учёта потерь, E139): у заявок, состояний и решений о точке замера
    /// кадра нет.
    pub fn frame_key(&self) -> Option<crate::record::FrameKey> {
        use crate::record::FrameKey;
        match self {
            Self::Exposure(ExposureRecord::AeFrame(frame)) => Some(FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::Exposure(ExposureRecord::AeMetering(metering)) => Some(FrameKey {
                seq: metering.seq,
                sensor_ns: metering.sensor_ns,
            }),
            Self::Exposure(ExposureRecord::ExposureFrame(frame)) => Some(FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::White(WhiteRecord::WhiteFrame(frame)) => Some(FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::White(WhiteRecord::WhiteHint(hint)) => Some(FrameKey {
                seq: hint.seq,
                sensor_ns: hint.sensor_ns,
            }),
            Self::Focus(FocusRecord::FocusFrame(frame)) => Some(FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::Exposure(
                ExposureRecord::AeProposalReview(_) | ExposureRecord::AeRequest(_) | ExposureRecord::AePointReleased(_),
            )
            | Self::White(WhiteRecord::WhiteState(_))
            | Self::Focus(FocusRecord::FocusState(_)) => None,
        }
    }
}

impl crate::record::StampedLaneRecord for StampedThreeA {
    fn ordinal(&self) -> crate::ordinal::JournalOrdinal {
        self.ordinal
    }

    fn frame_key(&self) -> Option<crate::record::FrameKey> {
        self.record.frame_key()
    }
}

/// Строка полосы на стороне потока записи: тело в `Box` по размеру вида. Запись очереди остаётся прежнего размера.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub(crate) enum ThreeALine {
    AeFrame(Box<AeFrameRecord>),
    AeMetering(Box<AeMeteringRecord>),
    AeProposalReview(Box<AeProposalReviewRecord>),
    AeRequest(Box<AeRequestRecord>),
    AePointReleased(Box<AePointReleasedRecord>),
    ExposureFrame(Box<ExposureFrameRecord>),
    WhiteFrame(Box<WhiteFrameRecord>),
    WhiteState(Box<WhiteStateRecord>),
    WhiteHint(Box<WhiteHintRecord>),
    FocusFrame(Box<FocusFrameRecord>),
    FocusState(Box<FocusStateRecord>),
}

impl ThreeALine {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::AeFrame(_) => "ae_frame",
            Self::AeMetering(_) => "ae_metering",
            Self::AeProposalReview(_) => "ae_proposal_review",
            Self::AeRequest(_) => "ae_request",
            Self::AePointReleased(_) => "ae_point_released",
            Self::ExposureFrame(_) => "exposure_frame",
            Self::WhiteFrame(_) => "white_frame",
            Self::WhiteState(_) => "white_state",
            Self::WhiteHint(_) => "white_hint",
            Self::FocusFrame(_) => "focus_frame",
            Self::FocusState(_) => "focus_state",
        }
    }
}

#[cfg(test)]
mod tests;
