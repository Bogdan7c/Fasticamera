//! Записи слоя `processing_zoom`, добавленные сессией 04 (FR32–FR35, E35–E39): параметры ISP, план зума, смена потока.
//!
//! Все — значения фиксированного размера без кучи: едут по полосе `processing` без аллокации. Базовое событие
//! `processing_params_failed` живёт в основе (`EventRecord`), потому что сбой виден при любом наборе слоёв (FR4).
//!
//! Карта файлов: `vocab` — словари и набор изменившихся входов; `stages` — словарь стадий ISP и отпечаток вида;
//! `records` — сами записи.

mod records;
mod stages;
mod vocab;

use serde::Serialize;

pub use records::{ProcessingParamsRecord, StreamChangeRecord, ZoomPlanChangedRecord, ZoomPlanRecord};
pub use stages::{LookFingerprint, ProcessingStage, ProcessingStageSet};
pub use vocab::{
    ParamChange, ParamChangeSet, ProcessingParamsCause, ProcessingParamsEffect, ProcessingParamsFailure,
    StreamChangeCause, ZoomPlanKind, ZoomPlanSource, ZoomSampling,
};

/// Запись слоя `processing_zoom` по полосе `processing`. Вид записи — внутренний тег `k`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum ProcessingZoomRecord {
    ProcessingParams(ProcessingParamsRecord),
    ZoomPlan(ZoomPlanRecord),
    ZoomPlanChanged(ZoomPlanChangedRecord),
    StreamChange(StreamChangeRecord),
}

impl ProcessingZoomRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::ProcessingParams(_) => "processing_params",
            Self::ZoomPlan(_) => "zoom_plan",
            Self::ZoomPlanChanged(_) => "zoom_plan_changed",
            Self::StreamChange(_) => "stream_change",
        }
    }
}
