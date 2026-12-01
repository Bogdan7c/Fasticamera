//! `motion-vulkan` — GPU-порт совмещения кадров по картинке (план `denoise`, сессия 05b).
//!
//! Строит пирамиду яркости, считает шум плиток и уточняет их сдвиги на GPU, а общую устойчивую
//! подгонку (перебор троек, Тьюки IRLS, выбор модели по F-критерию и неопределённость) забирает
//! у единственного владельца `camera-motion` через границу `image_align::tile_fit`.

mod aligner;
mod error;
mod histogram;
mod layout;
mod pipelines;
mod pyramid;
pub mod saturation;
mod shaders;
mod uniforms;

pub use aligner::GpuImageAligner;
pub use error::MotionVulkanError;
pub use layout::{AlignmentSchedule, LevelLayout, MAX_PYRAMID_LEVELS, PyramidLayout};
pub use pyramid::{GpuLumaPyramid, PyramidInput};
