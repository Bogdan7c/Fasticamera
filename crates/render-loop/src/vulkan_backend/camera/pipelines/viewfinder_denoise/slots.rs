//! Данные, которые живой шумодав видоискателя держит между подготовкой кадра, записью команд и отправкой.

use ash::vk;
use camera_motion::StreamKey;
use denoise_model::{ActiveDenoiseLayers, FrameExposure, MemoryResetCause, NoiseThresholds};
use denoise_vulkan::{FusedDenoiser, FusedOutcome};

use super::journal_facts::{PreparedFrameFacts, RecordedFrameFacts};
use crate::vulkan_backend::camera::pipelines::motion_bridge::PreparedMotion;

/// Действующий набор `FusedDenoiser` со слотами кольца кадров, которые его ещё читают.
pub(super) struct DenoiserSet {
    pub(super) denoiser: FusedDenoiser,
    pub(super) extent: vk::Extent2D,
    pub(super) slots_in_use: Vec<bool>,
}

impl DenoiserSet {
    pub(super) fn is_in_flight(&self) -> bool {
        self.slots_in_use.iter().any(|&used| used)
    }

    pub(super) fn total_bytes(&self) -> u64 {
        self.denoiser.memory_bytes().total()
    }
}

/// Факты кадра, подготовленные ДО записи команд, для связи `prepare` → `record` → `submit`.
pub(in crate::vulkan_backend::camera) struct PreparedDenoiseFrame {
    pub sequence: u64,
    pub layers: ActiveDenoiseLayers,
    pub needed_extent: vk::Extent2D,
    pub noise: NoiseThresholds,
    pub exposure: FrameExposure,
    pub stream_key: StreamKey,
    pub motion: PreparedMotion,
    pub explicit_reset: Option<MemoryResetCause>,
    /// Что о кадре знает только подготовка (для журнала, на решения не влияет).
    pub journal: PreparedFrameFacts,
}

#[derive(Clone)]
pub(super) struct InFlightRecord {
    pub(super) outcome: FusedOutcome,
    pub(super) explicit_reset: Option<MemoryResetCause>,
}

pub(super) struct PendingSlotCommit {
    pub(super) in_flight: InFlightRecord,
    pub(super) target_stamp: Option<camera_motion::FrameStamp>,
    pub(super) sensor_to_anchor: Option<camera_motion::TargetToReference>,
    pub(super) recorded_anchor: bool,
    pub(super) promoted_keyframe: bool,
    /// Память шумодава на этом кадре перенесена в новую сетку превью (смена плана зума), а не сброшена.
    pub(super) memory_carried_to_new_grid: bool,
    /// Факты записи кадра для журнала: снимаются вместе с командами, поэтому откат неотправленного кадра их не
    /// оставляет (запись журнала пишется только при отправке, E35).
    pub(super) journal: RecordedFrameFacts,
}
