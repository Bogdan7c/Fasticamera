//! Записи слоя `exposure` (сессия 05, FR38–FR40): покадровая цепочка «измерено → предложено → запрошено →
//! применено» и точка замера.
//!
//! Кто что пишет:
//! - поток рендера: `ae_frame`, `ae_metering` (модуль `frame`);
//! - движок камеры: `ae_proposal_review`, `ae_request`, `ae_point_released` (модуль `engine`);
//! - поток камеры: `exposure_frame` (модуль `result`).
//!
//! Плитки статистики AE (`shader_summary`, стадия `ae_tiles`) идут не здесь, а по полосе сводок.

mod engine;
mod frame;
mod result;
mod vocab;

use serde::Serialize;

pub use engine::{
    AePointReleasedRecord, AeProposalReviewRecord, AeRequestRecord, PointReleaseReason, PointReleaseResult,
};
pub use frame::{AeFrameRecord, AeMeteringRecord};
pub use result::ExposureFrameRecord;
pub use vocab::{
    AE_ADJUSTMENT_CAPACITY, AdjustedParameter, AdjustmentCause, AeAdjustment, AeArea, AeAuthority, AeConvergence,
    AeMeasurement, AeMeteringVerdict, AeProposalNote, AeQuality, AeReach, AeRequestCause, AeRequestExposure,
    AeRequestLine, AeRequestSource, AeSplit, AeStampEcho, AeStampRecord, AeStats, AeTracking, LowLightShutter,
    MotionCapState, ProposalVerdict, ResultAnchor, SplitAnchorKind, StatsReason, StatsVerdict,
};

/// Запись слоя `exposure`. Вид записи — внутренний тег `k`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum ExposureRecord {
    AeFrame(AeFrameRecord),
    AeMetering(AeMeteringRecord),
    AeProposalReview(AeProposalReviewRecord),
    AeRequest(AeRequestRecord),
    AePointReleased(AePointReleasedRecord),
    ExposureFrame(ExposureFrameRecord),
}

impl ExposureRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::AeFrame(_) => "ae_frame",
            Self::AeMetering(_) => "ae_metering",
            Self::AeProposalReview(_) => "ae_proposal_review",
            Self::AeRequest(_) => "ae_request",
            Self::AePointReleased(_) => "ae_point_released",
            Self::ExposureFrame(_) => "exposure_frame",
        }
    }
}
