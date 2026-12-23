//! Эталон временного слоя шумодава на CPU — общий скелет для кандидатов сессии 05 и для
//! GPU-crate-а шумодава (как `isp-model` для `isp-vulkan`).
//!
//! Временной слой складывает текущий кадр мозаики с памятью прошлых кадров (рекурсивное
//! накопление с переносом по движению камеры). Этот crate владеет тем, что у всех кандидатов
//! общее, и ничего не знает о GPU:
//!
//! * факты кадра с различимым «нет данных»: [`NoiseThresholds`] (модель шума кадра),
//!   [`FrameAlignment`] (перенос модуля движения в координатах плоскости), [`FrameExposure`] и
//!   [`ExposureRatio`] (чтобы смена экспозиции не выглядела движением);
//! * [`MemoryLedger`] — единственный владелец правила «сложить кадр или начать память заново, и
//!   почему» ([`FrameDecision`], [`RestartReason`], [`MemoryResetCause`]), со счётчиками;
//! * плоскости ([`MosaicPlane`], [`GainPlane`], [`CountPlane`]) и их геометрия в буфере;
//! * выборка истории только по своему цвету ([`sample_history`], [`HistorySampler`]);
//! * рамка сложения по кадру ([`run_frame`]) и шов правила отсчёта ([`TemporalRule`]), который
//!   реализуют кандидаты; рамка по ячейкам 2×2 ([`run_frame_by_cells`], [`CellRule`]) — для кандидатов,
//!   решающих по ячейке;
//! * кандидаты сессии 05 и схема их ручек ([`candidates`], [`TemporalVariant`]) — источник истины
//!   для шейдеров `denoise-vulkan`.
//!
//! # Единицы памяти
//! Память хранится как линейный сигнал сенсора при ОПОРНОЙ экспозиции (кадр начала памяти, её
//! держит учёт): `m = плоскость / (g · r)`, где `g` — виньетирование × баланс отсчёта, а
//! `r = текущая / опорная` экспозиция. История в единицах текущего кадра — `m · g · r`. Смена
//! экспозиции, баланса белого и виньетирования поэтому не выглядит движением ([`exposure`]).
//!
//! # Инварианты
//! * Отрицательные значения после чёрного нигде не зажимаются (инвариант 1 плана).
//! * Начало памяти: выход = вход бит-в-бит.
//! * «Нет ответа» модуля движения или модели шума никогда не превращается в «движения нет» или
//!   «порог по умолчанию»: кадр начинает память заново с названной причиной.
//! * Цвета (включая два зелёных) не смешиваются ни при каком переносе.

/// Номер версии алгоритма шумодава: решения (что складывать, когда начинать память заново) и совмещение кадров.
/// Пишется в сцену (`config-versions.json`); сверка сцены с прогоном при несовпадении отказывает.
///
/// Когда растить: правка, после которой на ТЕХ ЖЕ входах меняются решения или числа шумодава, — в этом crate, в
/// `denoise-vulkan`, в модуле движения (`camera-motion`, `motion-vulkan`) или в мосте движения `render-loop`. Чистый
/// перенос кода и диагностика номер не меняют.
pub const ALGORITHM_VERSION: u32 = 1;

pub mod alignment;
pub mod anchored;
pub mod candidates;
pub mod cell_driver;
pub mod clip;
pub mod driver;
pub mod exposure;
pub mod fused_reference;
pub mod hot_pixels;
pub mod ledger;
pub mod memory;
pub mod memory_form;
pub mod noise_thresholds;
pub mod params;
pub mod plane;
pub mod policy;
pub mod preset;
pub mod preview_resample;
pub mod rule;
pub mod sampler;
pub mod spatial;
pub mod strength;

pub use alignment::{FrameAlignment, PlanePoint, PlaneTransform};
pub use anchored::{
    AlignmentReference, AnchorFrameTracker, AnchorStep, AnchorTrackerError, AnchoredError, AnchoredFrameResult,
    AnchoredMemory, ByteCount, CellGrid, CellRgba, DN_SCALE, MAX_ENCODABLE_COUNT, REANCHOR_CORNER_DRIFT_PX,
    reconstruct_anchored_frame_counts, reconstruct_anchored_output, run_anchored_frame,
};
pub use candidates::{
    FoldStrength, InvalidNoiseCheckKnob, KnobRange, NoiseCheckKnob, NoiseCheckParams, NoiseCheckRule, ShadowLevel,
    ShadowStrictness, Strictness, TemporalVariant,
};
pub use cell_driver::{CellContext, CellFold, CellRule, CellSlot, run_frame_by_cells};
pub use clip::{ClipLevel, InvalidClipLevel, InvalidSaturationLevel, SampleClip, SaturationLevel, SensorSaturation};
pub use driver::{DriverError, FrameInput, FrameResult, RuleViolation, run_frame};
pub use exposure::{ExposureRatio, FrameExposure};
pub use fused_reference::{
    FusedReferenceConfig, FusedReferenceError, FusedReferenceResult, FusedSpatialMode, run_fused_reference_frame,
    run_fused_spatial_frame,
};
pub use ledger::{
    FoldAlignment, FoldPlan, FrameDecision, FrameFacts, LedgerAccounting, MemoryLedger, MemoryLedgerSnapshot,
    MemoryResetCause, RestartKind, RestartReason,
};
pub use memory::{FramePart, GeometryMismatch, SaturationLengthMismatch, SaturationMap, TemporalMemory};
pub use memory_form::MemoryForm;
pub use noise_thresholds::{NoiseThresholds, SampleNoise, ShaderChannelNoise};
pub use params::{
    AccumulationLimit, AlignmentTolerance, AlignmentUse, HistorySampler, InvalidAccumulationLimit,
    InvalidAlignmentTolerance, TemporalParams,
};
pub use plane::{
    BayerLayout, ClipPlane, CountPlane, GainPlane, MosaicColour, MosaicPlane, PlaneError, PlaneGeometry,
    PlaneGeometryError, PlaneOrigin, PlaneValueRule, UnsupportedLayout,
};
pub use policy::{
    ActiveDenoiseLayers, AutoPolicyPreset, AutoPresetThresholds, DenoiseContext, DenoisePolicyConfig,
    DenoisePolicyMode, LayerState, ManualDenoiseLayers, PolicyConfigError, PolicyFrameFacts, ShadowHistogramSummary,
    ShadowObservation, ViewfinderPolicyDecision, ViewfinderPolicyState, ViewfinderPolicyTracker, VramRetention,
    resolve_context_layers,
};
pub use preset::{DenoisePreset, DenoisePresetError, PRESET_FORMAT, PRESET_VERSION, PresetAlignment};
pub use rule::{
    FoldedSample, NeighbourStep, PlaneVariance, SameColourNeighbourhood, SampleContext, TemporalRule, WarpedHistory,
};
pub use sampler::{HistorySample, HistoryWarp, sample_history};
pub use strength::{DenoisePresetBank, DenoisePresetBankError, DenoiseStrength};
