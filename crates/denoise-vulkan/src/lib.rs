//! Временной слой шумодава на GPU (план `denoise`, сессия 05): стадия шва V4 «над мозаикой»
//! (`isp_vulkan::quality::MosaicStage`), которая складывает текущий кадр с памятью прошлых кадров.
//!
//! # Кто чем владеет
//! * Этот crate — GPU-состоянием: память прошлых кадров, карта «сколько кадров сложилось» с меткой насыщения,
//!   uniform-блоки кадров, пайплайны ([`TemporalDenoiser`], раскладка — [`layout`]).
//! * [`ablation`] — опыты стенда насыщения над шейдерами слоя (свой SPIR-V у опыта, продукт их не видит;
//!   `TemporalDenoiser::new_with_ablation`).
//! * `denoise-model` — правилами: учёт памяти (`MemoryLedger`: сложить или начать заново, и почему), единицы
//!   памяти, выборка истории по своему цвету, правила кандидатов (`TemporalVariant`). Шейдеры повторяют их строка в
//!   строку и сверяются с ними паритетом (`tests/`), источник истины — CPU.
//!
//! # Кандидаты
//! [`TemporalVariant`] — семейство вариантов (перечисление, DN15/DN63), у каждого свой шейдер, свои пайплайны (все
//! созданы в `TemporalDenoiser::new`) и свой режим шва:
//! * вариант «проверка по модели шума» (`shaders/temporal_noise_check.glsl`) — `InPlace`.

pub mod ablation;
pub mod anchored;
mod denoiser;
pub mod frame;
pub mod fused;
pub mod hot_pixels;
pub mod layout;
mod pipelines;
mod shaders;
pub mod spatial;
mod uniforms;

pub use anchored::AnchoredHistoryView;
pub use anchored::uniforms::ANCHORED_FRAME_UNIFORM_BYTES;
pub use denoise_model::anchored::AlignmentReference;
pub use denoise_model::hot_pixels::HotPixelParams;
pub use denoise_model::spatial::{SpatialParams, SpatialVariant};
pub use denoise_model::{FusedSpatialMode, MemoryForm, NoiseCheckParams, TemporalParams, TemporalVariant};
pub use denoiser::{HistoryView, TemporalCreateError, TemporalDenoiser, TemporalDenoiserConfig, TemporalMemoryBytes};
pub use frame::{TemporalFrameFacts, TemporalOutcome, TemporalRefusal};
pub use fused::uniforms::{
    FUSED_UNIFORM_ANCHOR_TO_FRAME_VEC4_OFFSET, FUSED_UNIFORM_EXTENT_FLAGS_VEC4_OFFSET,
    FUSED_UNIFORM_FRAME_TO_ANCHOR_VEC4_OFFSET,
};
pub use fused::{
    CarriedFrames, CleanedRaw16Exporter, FusedCreateError, FusedDenoiser, FusedDenoiserConfig, FusedMemoryBytes,
    FusedOutcome, FusedPipelineProfile, FusedRawConfig, FusedRawFrame, FusedRawReport, FusedSpatialStage,
    GridChangePolicy, InlineAlignPatch, InlineAlignmentHook, InlineAlignmentStage, PendingCleanedRaw16,
    cleaned_dng_level_scale,
};
pub use fused::{
    DENOISE_HOT_SUMMARY_FIELD_NAMES, DENOISE_READOUT_SUMMARY_FIELD_NAMES, DENOISE_SPATIAL_SUMMARY_FIELD_NAMES,
    DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES, DenoiseStageCollect, DenoiseStageInfo, DenoiseSummaryCollect,
    DenoiseSummaryError, DenoiseSummaryReadouts, DenoiseSummaryRequest, DenoiseSummaryStage, RawFrameSummaries,
    SPATIAL_CHANGE_CAP_SIGMA, SPATIAL_FIXED_POINT_SCALE, TEMPORAL_ACCEPTED_D2_CAP, TEMPORAL_ACCEPTED_D2_SCALE,
};
pub use hot_pixels::{HotPixelConfig, HotPixelCorrector, HotPixelCreateError, HotPixelGpuOutcome, HotPixelRefusal};
pub use layout::{CountSample, HistoryPrecision};
pub use spatial::{
    SpatialCountBinding, SpatialCreateError, SpatialDenoiser, SpatialDenoiserConfig, SpatialGpuOutcome,
    SpatialMemoryBytes, SpatialRefusal,
};
pub use uniforms::FRAME_UNIFORM_BYTES;

/// Сколько пайплайнов создаёт слой в форме `FrameFollowing` (все — в `TemporalDenoiser::new`):
/// два начала памяти (по режиму шва) + варианты × способы выборки.
pub const PIPELINES_PER_DENOISER: usize = pipelines::TemporalPipelines::COUNT;

/// Сколько пайплайнов создаёт слой в форме `Anchored` (все — в `TemporalDenoiser::new`):
/// `pack` + `restart` + 3 `update` + 3 `output`.
pub const ANCHORED_PIPELINES_PER_DENOISER: usize = anchored::pipelines::AnchoredPipelines::COUNT;
