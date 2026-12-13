//! Слитый GPU-шумодав `HotPixels → Anchored CR5 → {Off | Bilateral 5×5 | ChromaOnlyHalfRes}`
//! под Adreno 740 (`FusedDenoiser`, сессия `08b`, решения `DN81`–`DN82`).

pub(crate) mod denoise_summary;
mod export_pipeline;
mod grid_carry;
pub(crate) mod inline_align;
mod levels_summary;
pub(crate) mod pipelines;
mod plane_path;
mod raw_path;
mod resources;
mod rollback;
mod spatial_pipelines;
mod still_path;
pub mod uniforms;

use ash::vk;
use camera_contract::geometry::PixelSize;
use denoise_model::hot_pixels::{DefectMapError, HotPixelParams, StaticDefectMap};
use denoise_model::spatial::SpatialParams;
use denoise_model::{
    ActiveDenoiseLayers, BayerLayout, FoldAlignment, FrameDecision, FusedSpatialMode, LayerState, LedgerAccounting,
    MemoryLedger, MemoryResetCause, NoiseCheckParams, NoiseThresholds, PlaneGeometry, PlaneOrigin, RestartReason,
    TemporalParams,
};
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::compute::{BindingWrite, DescriptorResource};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use isp_vulkan::lens_shading_map::LensShadingMapBufferError;
use isp_vulkan::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicFrame};
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::ViewfinderError;

use self::denoise_summary::DenoiseSummaryState;
use self::grid_carry::GridCarry;
use self::pipelines::FusedPipelines;
use self::raw_path::RawState;
use self::resources::FusedResources;
use self::rollback::FusedRollbackSnapshot;
use self::uniforms::{FUSED_UNIFORM_BYTES, FusedUniformInput, FusedUniformStep, RebasedMemory, fused_uniform_bytes};
use crate::anchored::AnchoredHistoryView;
use crate::frame::{TemporalFrameFacts, TemporalRefusal};
use crate::layout::ExtentError;

pub use self::denoise_summary::{
    DENOISE_HOT_SUMMARY_FIELD_NAMES, DENOISE_READOUT_SUMMARY_FIELD_NAMES, DENOISE_SPATIAL_SUMMARY_FIELD_NAMES,
    DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES, DenoiseStageCollect, DenoiseStageInfo, DenoiseSummaryCollect,
    DenoiseSummaryError, DenoiseSummaryReadouts, DenoiseSummaryRequest, DenoiseSummaryStage, RawFrameSummaries,
    SPATIAL_CHANGE_CAP_SIGMA, SPATIAL_FIXED_POINT_SCALE, TEMPORAL_ACCEPTED_D2_CAP, TEMPORAL_ACCEPTED_D2_SCALE,
};
pub use self::export_pipeline::{CleanedRaw16Exporter, PendingCleanedRaw16, cleaned_dng_level_scale};
pub use self::grid_carry::{CarriedFrames, GridChangePolicy};
pub use self::inline_align::{InlineAlignPatch, InlineAlignmentHook, InlineAlignmentStage};
pub use self::raw_path::{FusedRawConfig, FusedRawFrame, FusedRawReport};
pub use self::still_path::FusedSpatialStage;

/// Профиль набора компилируемых compute-пайплайнов [`FusedDenoiser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FusedPipelineProfile {
    /// Все 32 пайплайна (плоскостной путь стенда, `Nearest`/`Bilinear`/`CatmullRom`, 5×5 и 3×3).
    #[default]
    All,
    /// Только прямой путь живого видоискателя `RAW -> CellImageDn` с `CatmullRom` и 5×5 (`Bilateral5x5` /
    /// `ChromaOnlyHalfRes`): 18 пайплайнов вместо 32 для ускорения холодного старта на Adreno 740.
    ViewfinderRaw,
}

/// Конфигурация [`FusedDenoiser`].
#[derive(Debug, Clone, PartialEq)]
pub struct FusedDenoiserConfig {
    /// Полезная область мозаики (чётные стороны ≥ 2).
    pub extent: vk::Extent2D,
    /// Количество слотов кадров в полёте.
    pub frame_slots: usize,
    /// Включена ли коррекция горячих/холодных/статических пикселей.
    pub hot_enabled: bool,
    /// Параметры горячих/холодных пикселей.
    pub hot_params: HotPixelParams,
    /// Статическая карта дефектов (опционально).
    pub static_defect_map: Option<StaticDefectMap>,
    /// Ручки проверки по модели шума (`Anchored`).
    pub temporal_knobs: NoiseCheckParams,
    /// Общие параметры временного слоя (`Anchored`).
    pub temporal_params: TemporalParams,
    /// Пространственный режим (может переключаться на лету через [`FusedDenoiser::set_spatial_mode`]).
    pub spatial_mode: FusedSpatialMode,
    /// Параметры пространственного фильтра.
    pub spatial_params: SpatialParams,
    /// Включить прямой вход `RAW10`/`RAW16` + выход `CellImageDn` + AWB.
    pub raw_support: Option<FusedRawConfig>,
    /// Какие пайплайны создавать при старте ([`FusedPipelineProfile::All`] для стенда, `ViewfinderRaw` для продукта).
    pub pipeline_profile: FusedPipelineProfile,
}

/// Ошибка создания [`FusedDenoiser`].
#[derive(Debug, thiserror::Error)]
pub enum FusedCreateError {
    #[error(transparent)]
    Extent(#[from] ExtentError),
    #[error("слитому шумодаву нужен хотя бы один слот кадра")]
    NoFrameSlots,
    #[error("карта статических дефектов: {0}")]
    StaticMap(#[from] DefectMapError),
    #[error("настройки AWB/виньетирования: {0}")]
    RawConfig(#[from] ViewfinderError),
    #[error("карта виньетирования: {0}")]
    LensShading(#[from] LensShadingMapBufferError),
    #[error(transparent)]
    Quality(#[from] QualityError),
    #[error("GPU: {0}")]
    Gpu(#[from] GpuError),
}

/// Байты GPU, выделенные слитым шумодавом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FusedMemoryBytes {
    /// Пары опорной памяти, буферы упаковки, карта счёта, маска дефектов и выход `CellImageDn`.
    pub images_and_masks: u64,
    /// Host-visible uniform- и AWB-буферы.
    pub host_buffers: u64,
}

impl FusedMemoryBytes {
    pub const fn total(&self) -> u64 {
        self.images_and_masks + self.host_buffers
    }
}

/// Итог последнего записанного кадра [`FusedDenoiser`].
#[derive(Debug, Clone, PartialEq)]
pub enum FusedOutcome {
    NoFrameYet,
    Restarted {
        reason: RestartReason,
        hot_enabled: bool,
        spatial_mode: FusedSpatialMode,
    },
    Folded {
        alignment: FoldAlignment,
        skipped_frames: u64,
        hot_enabled: bool,
        spatial_mode: FusedSpatialMode,
    },
    Refused(TemporalRefusal),
    Failed,
}

/// Слитый шумодав: `MosaicStage::InPlace` над `f32`-плоскостью ИЛИ прямой путь `RAW → CellImageDn`.
pub struct FusedDenoiser {
    pub(super) context: GpuContext,
    pub(super) extent: vk::Extent2D,
    pub(super) hot_enabled: bool,
    pub(super) hot_params: HotPixelParams,
    pub(super) temporal_enabled: bool,
    pub(super) temporal_knobs: NoiseCheckParams,
    pub(super) temporal_params: TemporalParams,
    pub(super) spatial_mode: FusedSpatialMode,
    pub(super) spatial_params: SpatialParams,
    pub(super) ledger: MemoryLedger,
    pub(super) tracker: denoise_model::anchored::AnchorFrameTracker,
    pub(super) resources: FusedResources,
    pub(super) pipelines: FusedPipelines,
    pub(super) fused_uniforms: Vec<HostBuffer>,
    pub(super) raw: Option<RawState>,
    pub(super) pending: Option<TemporalFrameFacts>,
    pub(super) latest: Option<usize>,
    pub(super) last_was_restart: bool,
    pub(super) pending_soft_rebase: bool,
    pub(super) last_was_soft_rebase: bool,
    /// Что делать с памятью при смене сетки превью (задаёт владелец потока кадров; по умолчанию — начать заново).
    pub(super) grid_change_policy: GridChangePolicy,
    /// Перенос памяти в новую сетку на ТЕКУЩЕМ кадре (решается при записи кадра, живёт только до его конца).
    pub(super) grid_carry: Option<GridCarry>,
    /// На последнем записанном кадре память перенесена из прежней сетки (не сброшена и не сложена обычным шагом).
    /// Сколько кадров накопления сохранила память, перенесённая из прежней сетки на ПОСЛЕДНЕМ записанном кадре
    /// (`None` — перенос не выполнялся): предел веса перенесённой памяти.
    pub(super) last_carried_frames: Option<CarriedFrames>,
    pub(super) last_step: Option<denoise_model::anchored::AnchorStep>,
    pub(super) outcome: FusedOutcome,
    pub(super) last_rollback: Option<FusedRollbackSnapshot>,
    /// Близнецы и решение кадра для сводок стадий шумодава (слой `denoise` журнала); без запроса пусто.
    pub(in crate::fused) denoise_summary: DenoiseSummaryState,
}

impl FusedDenoiser {
    /// Создаёт ресурсы и все пайплайны слитого шумодава заранее.
    pub fn new(context: &GpuContext, config: &FusedDenoiserConfig) -> Result<Self, FusedCreateError> {
        let even = |side: u32| side >= 2 && side.is_multiple_of(2);
        if !even(config.extent.width) || !even(config.extent.height) {
            return Err(ExtentError::NotWholeCells {
                width: config.extent.width,
                height: config.extent.height,
            }
            .into());
        }
        if config.frame_slots == 0 {
            return Err(FusedCreateError::NoFrameSlots);
        }
        if config.pipeline_profile == FusedPipelineProfile::ViewfinderRaw && config.raw_support.is_none() {
            return Err(FusedCreateError::Quality(QualityError::InvalidConfig {
                what: "профиль FusedPipelineProfile::ViewfinderRaw требует raw_support".to_owned(),
            }));
        }

        let slots = config.frame_slots;
        let raw_state = if let Some(raw_cfg) = config.raw_support {
            Some(RawState::new(context, raw_cfg, slots)?)
        } else {
            None
        };
        let resources = FusedResources::new(
            context,
            config.extent,
            config.static_defect_map.as_ref(),
            config.raw_support.is_some(),
        )?;
        let pipelines = FusedPipelines::new(context, slots, config.raw_support.is_some(), config.pipeline_profile)?;
        let fused_uniforms = (0..slots)
            .map(|_| HostBuffer::new(context, FUSED_UNIFORM_BYTES, HostBufferUsage::UniformAndStorage))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            context: context.clone(),
            extent: config.extent,
            hot_enabled: config.hot_enabled,
            hot_params: config.hot_params,
            temporal_enabled: true,
            temporal_knobs: config.temporal_knobs,
            temporal_params: config.temporal_params,
            spatial_mode: config.spatial_mode,
            spatial_params: config.spatial_params,
            ledger: MemoryLedger::new(),
            tracker: denoise_model::anchored::AnchorFrameTracker::new(),
            resources,
            pipelines,
            fused_uniforms,
            raw: raw_state,
            pending: None,
            latest: None,
            last_was_restart: false,
            pending_soft_rebase: false,
            last_was_soft_rebase: false,
            grid_change_policy: GridChangePolicy::default(),
            grid_carry: None,
            last_carried_frames: None,
            last_step: None,
            outcome: FusedOutcome::NoFrameYet,
            last_rollback: None,
            denoise_summary: DenoiseSummaryState::default(),
        })
    }

    pub fn prepare_frame(&mut self, facts: &TemporalFrameFacts) {
        self.pending = Some(facts.clone());
    }

    pub fn set_spatial_mode(&mut self, mode: FusedSpatialMode) {
        self.spatial_mode = mode;
    }

    pub const fn spatial_mode(&self) -> FusedSpatialMode {
        self.spatial_mode
    }

    pub fn set_hot_enabled(&mut self, enabled: bool) {
        self.hot_enabled = enabled;
    }

    /// Управляет слоем горячих/холодных пикселей без перекомпиляции шейдеров.
    pub fn set_hot_layer(&mut self, state: LayerState) {
        self.hot_enabled = state.is_enabled();
    }

    /// Включает или отключает временной слой (`Anchored CR5`) без перекомпиляции шейдеров.
    ///
    /// При отключении сбрасывает накопление; при обратном включении гарантирует чистый рестарт памяти.
    pub fn set_temporal_enabled(&mut self, state: LayerState) {
        let enabled = state.is_enabled();
        if self.temporal_enabled == enabled {
            return;
        }
        self.temporal_enabled = enabled;
        self.pending_soft_rebase = false;
        self.last_was_soft_rebase = false;
        self.last_carried_frames = None;
        self.tracker.reset();
        self.ledger.request_reset(if enabled {
            MemoryResetCause::Reenabled
        } else {
            MemoryResetCause::ModeChanged
        });
    }

    /// Активен ли временной слой (`Anchored CR5`).
    pub const fn temporal_enabled(&self) -> bool {
        self.temporal_enabled
    }

    /// Применяет итоговый набор активных слоёв шумодава за один вызов без позиционных флагов.
    pub fn set_active_layers(&mut self, layers: ActiveDenoiseLayers) {
        self.set_hot_layer(layers.hot_pixels);
        self.set_temporal_enabled(layers.temporal);
        self.set_spatial_mode(layers.spatial);
    }

    pub fn set_hot_params(&mut self, params: HotPixelParams) {
        self.hot_params = params;
    }

    pub fn set_temporal_knobs(&mut self, knobs: NoiseCheckParams) {
        self.temporal_knobs = knobs;
    }

    pub fn set_temporal_params(&mut self, params: TemporalParams) {
        self.temporal_params = params;
    }

    pub fn set_spatial_params(&mut self, params: SpatialParams) {
        self.spatial_params = params;
    }

    /// Обновляет коэффициенты всех стадий по выбранному пресету (`Light / Standard / Strong`)
    /// на лету без перекомпиляции шейдеров и без сброса накопленной памяти `Anchored CR5`.
    pub fn apply_preset_params(&mut self, preset: &denoise_model::preset::DenoisePreset) {
        self.hot_params = preset.hot_pixels;
        self.temporal_knobs = preset.temporal_knobs;
        self.temporal_params = preset.temporal_params;
        self.spatial_params = preset.spatial_params;
    }

    pub fn reset(&mut self, cause: MemoryResetCause) {
        self.last_rollback = None;
        self.pending_soft_rebase = false;
        self.last_was_soft_rebase = false;
        self.last_carried_frames = None;
        self.ledger.request_reset(cause);
        if let Some(raw) = self.raw.as_mut() {
            raw.last_cell_written = None;
            raw.last_preview_key = None;
        }
    }

    pub fn last_outcome(&self) -> &FusedOutcome {
        &self.outcome
    }

    /// Нужно ли на следующем кадре перевязать якорь из-за накопленного крена/масштаба.
    pub fn needs_reanchor(&self) -> bool {
        self.last_step.is_some_and(|step| step.needs_reanchor())
    }

    /// Попросить мягкую перевязку якоря (`SoftRebase`) на следующем кадре `Fold`: память переедет
    /// в сетку нового кадра с сохранением до 4 эффективных кадров без сбрасывающей вспышки шума.
    pub fn request_soft_rebase(&mut self) {
        if self.latest.is_some() {
            self.pending_soft_rebase = true;
        }
    }

    /// Выполнилась ли на последнем записанном кадре мягкая перевязка якоря (`SoftRebase`).
    pub fn last_was_soft_rebase(&self) -> bool {
        self.last_was_soft_rebase
    }

    /// Что делать с временной памятью, когда сетка превью сменилась между кадрами (по умолчанию — начать заново).
    /// Намерение задаёт владелец потока кадров: видео с планами по зуму разрешает перенос
    /// ([`GridChangePolicy::CarryHistory`]), видоискатель, у которого сетка меняется вместе с кадрированием, — нет.
    pub fn set_grid_change_policy(&mut self, policy: GridChangePolicy) {
        self.grid_change_policy = policy;
    }

    /// Перенесена ли на последнем записанном кадре память из прежней сетки превью (а не сброшена).
    pub fn last_was_grid_carry(&self) -> bool {
        self.last_carried_frames.is_some()
    }

    /// Предел веса накопления, с которым память перенесена из прежней сетки на последнем записанном кадре (`None` —
    /// на этом кадре перенос не выполнялся). Снимок на момент записи кадра; откат отправки возвращает прежнее значение.
    pub fn last_grid_carry_frames(&self) -> Option<CarriedFrames> {
        self.last_carried_frames
    }

    /// Кадров в временной памяти с её начала (0 — памяти нет: сброс или рестарт ещё не записан). Для записи журнала:
    /// сколько истории держал шумодав, когда принял решение по кадру.
    pub fn frames_held(&self) -> u64 {
        self.ledger.frames_held()
    }

    /// Предел накопления кадров, который шумодав ФАКТИЧЕСКИ передаёт шейдеру (предел ручки, ограниченный тем, что
    /// кодирует карта счёта): та же формула, что у упаковки `FusedFrame`.
    pub fn accumulation_limit_frames(&self) -> f32 {
        uniforms::effective_accumulation_limit(&self.temporal_params)
    }

    pub fn accounting(&self) -> &LedgerAccounting {
        self.ledger.accounting()
    }

    /// Карта накопления в координатах текущего кадра (`R8_UINT`, `W/2 × H/2`).
    pub fn latest_frame_counts(&self) -> Option<&ByteStorageImage> {
        self.latest.map(|_| &self.resources.frame_counts)
    }

    /// Последняя опорная память (в координатах якоря).
    pub fn latest_anchored_history(&self) -> Option<AnchoredHistoryView<'_>> {
        self.latest.map(|index| {
            let pair = &self.resources.pairs[index];
            AnchoredHistoryView {
                values_dn: &pair.values_dn,
                counts: &pair.counts,
                plane_extent: self.resources.plane_extent,
                cell_extent: self.resources.cell_extent,
                current_use: pair.values_prev_use,
                origin_cells: self.tracker.origin_cells(),
                last_step: self.last_step,
            }
        })
    }

    /// Актуальная очищенная мозаика (`CellImageDn`) на прямом RAW-пути.
    pub fn current_cleaned_mosaic(&self) -> CleanedMosaic<'_> {
        let Some(raw) = self.raw.as_ref() else {
            return CleanedMosaic::Absent;
        };
        let Some(img) = self.resources.cell_output.as_ref() else {
            return CleanedMosaic::Absent;
        };
        if !raw.has_written_ever {
            return CleanedMosaic::Absent;
        }
        let Some(written) = raw.last_cell_written else {
            return CleanedMosaic::NotReady;
        };
        CleanedMosaic::Ready(CleanedMosaicFrame::from_cell_image(
            CleanedCellImage::with_origin_in_valid_area(img, written.active_extent, written.origin_in_valid_area)
                .with_plane_mapping(written.plane_mapping),
            written.stream,
            written.sequence,
        ))
    }

    pub fn memory_bytes(&self) -> FusedMemoryBytes {
        let fused_u: u64 = self.fused_uniforms.iter().map(HostBuffer::size_bytes).sum();
        let raw_b = self.raw.as_ref().map_or(0, RawState::host_bytes);
        FusedMemoryBytes {
            images_and_masks: self.resources.image_bytes(),
            host_buffers: fused_u + raw_b,
        }
    }

    /// Откат учёта, трекера и GPU-раскладок при отмене отправки командного буфера (бэклог № 27).
    pub fn note_frame_not_submitted(&mut self) {
        self.pending = None;
        let Some(snap) = self.last_rollback.take() else {
            return;
        };
        self.ledger.restore(snap.ledger);
        self.tracker.restore(snap.tracker);
        self.latest = snap.latest;
        self.last_was_restart = snap.last_was_restart;
        self.pending_soft_rebase = snap.pending_soft_rebase;
        self.last_was_soft_rebase = snap.last_was_soft_rebase;
        self.last_carried_frames = snap.last_carried_frames;
        self.last_step = snap.last_step;
        self.outcome = snap.outcome;
        self.resources.pairs[0].values_prev_use = snap.pair_prev_uses[0].0;
        self.resources.pairs[0].counts_prev_use = snap.pair_prev_uses[0].1;
        self.resources.pairs[1].values_prev_use = snap.pair_prev_uses[1].0;
        self.resources.pairs[1].counts_prev_use = snap.pair_prev_uses[1].1;
        self.resources.current_dn_prev_use = snap.current_dn_prev_use;
        self.resources.current_flags_prev_use = snap.current_flags_prev_use;
        self.resources.frame_counts_prev_use = snap.frame_counts_prev_use;
        self.resources.cell_output_prev_use = snap.cell_output_prev_use;
        if let Some(raw) = self.raw.as_mut() {
            raw.last_cell_written = snap.last_cell_written;
            raw.has_written_ever = snap.has_cell_written_ever;
            raw.last_preview_key = snap.last_preview_key;
            if let Some((slot, prev_pending)) = snap.awb_slot_to_clear
                && let Some(entry) = raw.awb_pending.get_mut(slot)
            {
                *entry = prev_pending;
            }
        }
        // Сводка уровней слота записанного кадра не будет записана GPU: ожидание снимается (как у AWB выше).
        if let Some((slot, _)) = snap.awb_slot_to_clear {
            self.discard_raw_levels_summary_pending(slot);
            // Сводки стадий слота (слой `denoise`) тоже не будут записаны GPU.
            self.discard_denoise_summaries_pending(slot);
        }
    }

    pub(super) fn effective_spatial_mode(&self, noise: &NoiseThresholds) -> FusedSpatialMode {
        if matches!(noise, NoiseThresholds::Unavailable(_)) || self.spatial_params.is_zero_strength() {
            return FusedSpatialMode::Off;
        }
        self.spatial_mode
    }

    pub(super) fn take_rollback(&self, awb_slot_to_clear: Option<(usize, bool)>) -> FusedRollbackSnapshot {
        let last_cell_written = self.raw.as_ref().and_then(|r| r.last_cell_written);
        let has_cell_written_ever = self.raw.as_ref().is_some_and(|r| r.has_written_ever);
        let last_preview_key = self.raw.as_ref().and_then(|r| r.last_preview_key);
        FusedRollbackSnapshot {
            ledger: self.ledger.snapshot(),
            tracker: self.tracker.snapshot(),
            latest: self.latest,
            last_was_restart: self.last_was_restart,
            pending_soft_rebase: self.pending_soft_rebase,
            last_was_soft_rebase: self.last_was_soft_rebase,
            last_carried_frames: self.last_carried_frames,
            last_step: self.last_step,
            outcome: self.outcome.clone(),
            pair_prev_uses: [
                (
                    self.resources.pairs[0].values_prev_use,
                    self.resources.pairs[0].counts_prev_use,
                ),
                (
                    self.resources.pairs[1].values_prev_use,
                    self.resources.pairs[1].counts_prev_use,
                ),
            ],
            current_dn_prev_use: self.resources.current_dn_prev_use,
            current_flags_prev_use: self.resources.current_flags_prev_use,
            frame_counts_prev_use: self.resources.frame_counts_prev_use,
            cell_output_prev_use: self.resources.cell_output_prev_use,
            last_cell_written,
            has_cell_written_ever,
            last_preview_key,
            awb_slot_to_clear,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "упаковка FusedFrame с активным размером и шумом"
    )]
    pub(super) fn resolve_step_and_uniforms(
        &mut self,
        slot: usize,
        active_extent: vk::Extent2D,
        cell_origin_in_valid_px: [u32; 2],
        noise_override: &NoiseThresholds,
        static_map_active: bool,
        facts: &TemporalFrameFacts,
        decision: &FrameDecision,
    ) -> Result<(Option<denoise_model::anchored::AnchorStep>, DescriptorResource), QualityError> {
        let (is_soft_rebase, fold_info) = match decision {
            FrameDecision::Restart(_) => {
                self.tracker.reset();
                self.pending_soft_rebase = false;
                (false, None)
            }
            FrameDecision::Fold(plan) => {
                let geom = PlaneGeometry::new(
                    PixelSize::new(active_extent.width, active_extent.height),
                    PlaneOrigin { left: 0, top: 0 },
                    BayerLayout::Bggr,
                )
                .map_err(|err| QualityError::InvalidInput {
                    what: format!("слитый шумодав: геометрия: {err}"),
                })?;
                if self.pending_soft_rebase || self.grid_carry.is_some() {
                    let step = self
                        .tracker
                        .rebase_onto_current_frame(&geom, plan.alignment, facts.alignment_reference)
                        .map_err(|err| QualityError::InvalidInput {
                            what: format!("слитый шумодав: перевязка якоря: {err}"),
                        })?;
                    self.ledger.rebase_reference_exposure(facts.exposure);
                    self.pending_soft_rebase = false;
                    (true, Some((plan, step)))
                } else {
                    let step = self
                        .tracker
                        .advance(&geom, plan.alignment, facts.alignment_reference)
                        .map_err(|err| QualityError::InvalidInput {
                            what: format!("слитый шумодав: шаг якоря: {err}"),
                        })?;
                    (false, Some((plan, step)))
                }
            }
        };
        self.last_was_soft_rebase = is_soft_rebase;
        // Память перенесена из прежней сетки только если кадр действительно сложен (а не начат заново по другой причине).
        let carry = self.grid_carry.filter(|_| is_soft_rebase);
        self.last_carried_frames = carry.map(|carry| carry.carried);
        // Что лежит в памяти, которую переносит шаг: размер прежней сетки и предел веса накопления.
        let rebased_memory = match carry {
            Some(carry) => RebasedMemory {
                active_cells: carry.previous_cells,
                carried: carry.carried,
            },
            None => RebasedMemory {
                active_cells: (active_extent.width / 2, active_extent.height / 2),
                carried: CarriedFrames::SOFT_REBASE,
            },
        };

        let uniform_step = match (&fold_info, is_soft_rebase) {
            (None, _) => FusedUniformStep::Restart,
            (Some((plan, step)), true) => FusedUniformStep::SoftRebase {
                plan,
                step,
                memory: rebased_memory,
            },
            (Some((plan, step)), false) => FusedUniformStep::Fold { plan, step },
        };
        let bytes = fused_uniform_bytes(&FusedUniformInput {
            extent: active_extent,
            texture_cells: self.resources.cell_extent,
            cell_origin_in_valid_px,
            step: uniform_step,
            noise: noise_override,
            hot_enabled: self.hot_enabled,
            static_map_active,
            write_frame_counts: true,
            temporal_knobs: &self.temporal_knobs,
            temporal_params: &self.temporal_params,
            hot_params: &self.hot_params,
            spatial_params: &self.spatial_params,
        });
        self.fused_uniforms[slot].write_bytes(0, &bytes)?;
        Ok((fold_info.map(|(_, s)| s), self.fused_uniforms[slot].binding()))
    }

    pub(super) fn clear_state_on_failure(&mut self) {
        self.latest = None;
        self.last_was_restart = false;
        self.pending_soft_rebase = false;
        self.last_was_soft_rebase = false;
        self.last_carried_frames = None;
        self.grid_carry = None;
        self.last_step = None;
        self.tracker.reset();
        self.outcome = FusedOutcome::Failed;
        if let Some(raw) = self.raw.as_mut() {
            raw.last_cell_written = None;
            raw.last_preview_key = None;
        }
    }
}

pub(super) fn write(binding: u32, resource: DescriptorResource) -> BindingWrite {
    BindingWrite { binding, resource }
}

pub(super) fn fused_outcome_of(
    decision: &FrameDecision,
    hot_enabled: bool,
    spatial_mode: FusedSpatialMode,
) -> FusedOutcome {
    match decision {
        FrameDecision::Restart(reason) => FusedOutcome::Restarted {
            reason: reason.clone(),
            hot_enabled,
            spatial_mode,
        },
        FrameDecision::Fold(plan) => FusedOutcome::Folded {
            alignment: plan.alignment,
            skipped_frames: plan.skipped_frames,
            hot_enabled,
            spatial_mode,
        },
    }
}
