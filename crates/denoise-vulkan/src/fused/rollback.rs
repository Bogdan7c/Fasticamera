//! Снимок состояния [`super::FusedDenoiser`] для отката при отмене отправки командного буфера (бэклог № 27).

use ash::vk;
use denoise_model::MemoryLedgerSnapshot;
use denoise_model::anchored::{AnchorFrameTracker, AnchorStep};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_vulkan::plane_mapping::PlaneMapping;
use isp_vulkan::quality::StreamGeneration;

use super::FusedOutcome;
use super::grid_carry::{CarriedFrames, GridPlacement};

#[derive(Debug, Clone, Copy)]
pub(crate) struct WrittenCellOutput {
    pub stream: StreamGeneration,
    pub sequence: u64,
    pub active_extent: vk::Extent2D,
    pub origin_in_valid_area: vk::Offset2D,
    /// Как плоскость лежит на сенсоре (точное начало и шаг уменьшенной плоскости): читает хвост ISP.
    pub plane_mapping: PlaneMapping,
}

pub(crate) struct FusedRollbackSnapshot {
    pub ledger: MemoryLedgerSnapshot,
    pub tracker: AnchorFrameTracker,
    pub latest: Option<usize>,
    pub last_was_restart: bool,
    pub pending_soft_rebase: bool,
    pub last_was_soft_rebase: bool,
    pub last_carried_frames: Option<CarriedFrames>,
    pub last_step: Option<AnchorStep>,
    pub outcome: FusedOutcome,
    pub pair_prev_uses: [(StorageImagePreviousUse, StorageImagePreviousUse); 2],
    pub current_dn_prev_use: StorageImagePreviousUse,
    pub current_flags_prev_use: StorageImagePreviousUse,
    pub frame_counts_prev_use: StorageImagePreviousUse,
    pub cell_output_prev_use: StorageImagePreviousUse,
    pub last_cell_written: Option<WrittenCellOutput>,
    pub has_cell_written_ever: bool,
    pub last_preview_key: Option<GridPlacement>,
    pub awb_slot_to_clear: Option<(usize, bool)>,
}
