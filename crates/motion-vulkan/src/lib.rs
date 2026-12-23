//! `motion-vulkan` — GPU-порт совмещения кадров по картинке (план `denoise`, сессия 05b).
//!
//! Строит пирамиду яркости, считает шум плиток и уточняет их сдвиги на GPU, а общую устойчивую
//! подгонку (перебор троек, Тьюки IRLS, выбор модели по F-критерию и неопределённость) забирает
//! у единственного владельца `camera-motion` через границу `image_align::tile_fit`.

mod aligner;
mod error;
mod histogram;
mod inline_pipelines;
mod inline_session;
#[cfg(test)]
mod inline_solver_model_tests;
mod inline_state;
mod inline_tiles;
mod inline_uniforms;
mod layout;
mod pipelines;
mod pyramid;
pub mod saturation;
mod session;
mod shaders;
mod uniforms;

pub use aligner::GpuImageAligner;
pub use error::MotionVulkanError;
pub use inline_session::{InlineAlignRequest, InlineAlignSlotReport, InlineAlignStageTimesMs, InlineAlignmentSession};
pub use inline_state::{AnchorGpuState, InlineAnchorMode};
pub use inline_tiles::{InlineTileResult, InlineTileResults, InlineTileStatus};
pub use inline_uniforms::{
    InlineAlignDiagnostics, InlineAlignModel, InlineAlignStatus, InlineModelFTest, inline_model_f_threshold,
    inline_preview_align_config,
};
pub use layout::{AlignmentSchedule, LevelLayout, MAX_PYRAMID_LEVELS, PyramidLayout, screen_preview_align_config};
pub use pyramid::{GpuLumaPyramid, PyramidInput};
pub use session::{LiveAlignmentProfile, LiveAlignmentSession, SourceQueueHandoff};
