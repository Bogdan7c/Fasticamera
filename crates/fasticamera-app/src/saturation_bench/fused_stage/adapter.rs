//! Адаптер слитого шумодава [`denoise_vulkan::FusedDenoiser`] под контракт [`BenchMosaicStage`]
//! (сессия `08b`: работа над `f32`-плоскостью в `InPlace`-шве и паритет на устройстве).

use ash::vk;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{
    AccumulationLimit, AlignmentTolerance, FusedSpatialMode, HistorySampler, MemoryResetCause, NoiseCheckParams,
    SaturationLevel, TemporalParams,
};
use denoise_vulkan::{FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile};
use gpu_vulkan::kit_test_support::read_storage_image_bytes;
use gpu_vulkan::saturation::{DigestPart, Fnv1a64};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use isp_vulkan::saturation::{BenchMosaicStage, SequenceFrameFacts};

use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageId, BenchStageSetup};
use crate::saturation_bench::temporal_stage::adapter::{HISTORY_COUNTS_PART_LABEL, HISTORY_VALUES_PART_LABEL};
use crate::saturation_bench::temporal_stage::facts::temporal_facts;

/// Слитый шумодав в шве `MosaicStage::InPlace`.
pub struct FusedBenchStage {
    id: BenchStageId,
    denoiser: FusedDenoiser,
}

impl std::fmt::Debug for FusedBenchStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "FusedBenchStage({}, {:?})",
            self.id.0,
            self.denoiser.spatial_mode()
        )
    }
}

/// Базовые временные параметры слитого шумодава на стенде (`16` кадров, выбранный сэмплер).
pub(crate) fn bench_temporal_params(sampler: HistorySampler) -> Result<TemporalParams, String> {
    let limit = AccumulationLimit::new(16.0).map_err(|error| error.to_string())?;
    Ok(TemporalParams {
        limit,
        sampler,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    })
}

impl FusedBenchStage {
    /// Создаёт [`FusedDenoiser`] без RAW-пути (`raw_support: None`) с заданным сэмплером и пространственным режимом.
    pub fn new(
        id: BenchStageId,
        sampler: HistorySampler,
        spatial_mode: FusedSpatialMode,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Self, BenchStageError> {
        let temporal_params =
            bench_temporal_params(sampler).map_err(|reason| BenchStageError::CreateFailed { id: id.0, reason })?;
        let denoiser = FusedDenoiser::new(
            setup.context,
            &FusedDenoiserConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                hot_enabled: true,
                hot_params: HotPixelParams::default(),
                static_defect_map: None,
                temporal_knobs: NoiseCheckParams::default(),
                temporal_params,
                spatial_mode,
                spatial_params: SpatialParams::default(),
                raw_support: None,
                pipeline_profile: FusedPipelineProfile::All,
            },
        )
        .map_err(|error| BenchStageError::CreateFailed {
            id: id.0,
            reason: error.to_string(),
        })?;
        Ok(Self { id, denoiser })
    }

    /// Ссылка на внутренний [`FusedDenoiser`] (инспекция исхода и опорной памяти в паритете).
    pub fn denoiser(&self) -> &FusedDenoiser {
        &self.denoiser
    }
}

impl MosaicStage for FusedBenchStage {
    fn access(&self) -> MosaicStageAccess {
        self.denoiser.access()
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.denoiser.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.denoiser.record(command_buffer, frame)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.denoiser.release_slot_after_fence(frame_slot)
    }
}

impl BenchMosaicStage for FusedBenchStage {
    fn label(&self) -> &'static str {
        self.id.0
    }

    fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        let temporal = temporal_facts(facts).map_err(|error| QualityError::InvalidInput {
            what: error.to_string(),
        })?;
        self.denoiser.prepare_frame(&temporal);
        Ok(())
    }

    fn reset_for_digest(&mut self) {
        self.denoiser.reset(MemoryResetCause::Explicit);
    }

    fn memory_bytes(&self) -> u64 {
        self.denoiser.memory_bytes().total()
    }

    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        let anchored = self
            .denoiser
            .latest_anchored_history()
            .ok_or_else(|| QualityError::InvalidInput {
                what: format!(
                    "стадия {}: опорной памяти нет (итог последнего кадра {:?})",
                    self.id.0,
                    self.denoiser.last_outcome()
                ),
            })?;
        let mut values_hash = Fnv1a64::new();
        values_hash.update(&read_storage_image_bytes(anchored.values_dn, anchored.current_use)?);
        let mut counts_hash = Fnv1a64::new();
        counts_hash.update(&anchored.counts.read_bytes_blocking(anchored.current_use)?);
        Ok(vec![
            DigestPart {
                label: HISTORY_VALUES_PART_LABEL,
                digest: values_hash.finish(),
            },
            DigestPart {
                label: HISTORY_COUNTS_PART_LABEL,
                digest: counts_hash.finish(),
            },
        ])
    }
}
