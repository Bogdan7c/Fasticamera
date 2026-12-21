//! Полоса `processing` (сессия 04, E38): записи слоёв `denoise` и `processing_zoom`.
//!
//! Устройство повторяет полосу слоя `stabilization`: запись — значение фиксированного размера (`Copy`), полоса —
//! `sync_channel` с заранее выделенными местами, отдача — копирование без аллокации и замка. На потоке записи тело
//! упаковывается в `Box` по размеру вида, поэтому основная очередь не растёт, а предыстория держит каждую запись
//! ровно её размера.

use serde::Serialize;
use thiserror::Error;

use super::denoise::{DenoiseAlignRecord, DenoiseFrameRecord, DenoiseRecord};
use super::processing::{
    ProcessingParamsRecord, ProcessingZoomRecord, StreamChangeRecord, ZoomPlanChangedRecord, ZoomPlanRecord,
};
use super::stabilization::{CapacityExceeded, TextTooLong};

/// Запись слоя `denoise` или `processing_zoom` не собрана: она не попадёт в журнал, а потеря будет посчитана и видна
/// в итоге (и попадёт один раз в лог).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ProcessingRecordError {
    /// Плиток совмещения больше ёмкости записи `denoise_align`.
    #[error("denoise_align tiles: {0}")]
    AlignTiles(#[from] CapacityExceeded),
    /// Идентификатор камеры длиннее встроенного текста.
    #[error("stream_change camera id: {0}")]
    CameraId(#[from] TextTooLong),
}

/// Запись полосы `processing`: едет значением фиксированного размера. Размер задаёт самая крупная запись
/// (`denoise_align` с 24 плитками).
#[derive(Debug, Clone, Copy, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "запись горячего пути обязана быть значением без кучи: вынос в Box добавил бы аллокацию на каждую отдачу"
)]
pub(crate) enum ProcessingLaneRecord {
    Denoise(DenoiseRecord),
    ProcessingZoom(ProcessingZoomRecord),
}

impl ProcessingLaneRecord {
    /// Компактная форма для потока записи: каждая запись занимает ровно свой размер. Вызывается на потоке записи, не
    /// на горячем пути.
    pub(crate) fn pack_for_writer(self) -> ProcessingLine {
        match self {
            Self::Denoise(DenoiseRecord::DenoiseFrame(record)) => ProcessingLine::DenoiseFrame(Box::new(record)),
            Self::Denoise(DenoiseRecord::DenoiseAlign(record)) => ProcessingLine::DenoiseAlign(Box::new(record)),
            Self::ProcessingZoom(ProcessingZoomRecord::ProcessingParams(record)) => {
                ProcessingLine::ProcessingParams(Box::new(record))
            }
            Self::ProcessingZoom(ProcessingZoomRecord::ZoomPlan(record)) => ProcessingLine::ZoomPlan(Box::new(record)),
            Self::ProcessingZoom(ProcessingZoomRecord::ZoomPlanChanged(record)) => {
                ProcessingLine::ZoomPlanChanged(Box::new(record))
            }
            Self::ProcessingZoom(ProcessingZoomRecord::StreamChange(record)) => {
                ProcessingLine::StreamChange(Box::new(record))
            }
        }
    }
}

/// Запись полосы вместе с меткой момента отдачи (BOOTTIME, нс). Едет по полосе целиком (`Copy`).
#[derive(Clone, Copy)]
pub(crate) struct StampedProcessing {
    pub timestamp_ns: u64,
    pub ordinal: crate::ordinal::JournalOrdinal,
    pub record: ProcessingLaneRecord,
}

impl ProcessingLaneRecord {
    /// Ключ кадра записи, если он у неё есть (для учёта потерь, E139).
    pub(crate) fn frame_key(&self) -> Option<crate::record::FrameKey> {
        match self {
            Self::Denoise(DenoiseRecord::DenoiseFrame(frame)) => Some(crate::record::FrameKey {
                seq: frame.seq,
                sensor_ns: frame.sensor_ns,
            }),
            Self::Denoise(DenoiseRecord::DenoiseAlign(align)) => Some(crate::record::FrameKey {
                seq: align.seq,
                sensor_ns: align.sensor_ns,
            }),
            Self::ProcessingZoom(record) => record.frame_key(),
        }
    }
}

impl crate::record::StampedLaneRecord for StampedProcessing {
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
pub(crate) enum ProcessingLine {
    DenoiseFrame(Box<DenoiseFrameRecord>),
    DenoiseAlign(Box<DenoiseAlignRecord>),
    ProcessingParams(Box<ProcessingParamsRecord>),
    ZoomPlan(Box<ZoomPlanRecord>),
    ZoomPlanChanged(Box<ZoomPlanChangedRecord>),
    StreamChange(Box<StreamChangeRecord>),
}

impl ProcessingLine {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::DenoiseFrame(_) => "denoise_frame",
            Self::DenoiseAlign(_) => "denoise_align",
            Self::ProcessingParams(_) => "processing_params",
            Self::ZoomPlan(_) => "zoom_plan",
            Self::ZoomPlanChanged(_) => "zoom_plan_changed",
            Self::StreamChange(_) => "stream_change",
        }
    }
}
