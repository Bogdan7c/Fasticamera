//! Адаптер полной связки `Hot pixels -> Temporal Anchored CR5 -> Spatial` на стенде насыщения
//! (`BenchMosaicStage`): без лишних полноразмерных плоскостей памяти (пинг-понг через `scratch`).

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::{SpatialParams, SpatialVariant};
use denoise_model::{
    AccumulationLimit, AlignmentTolerance, HistorySampler, MemoryForm, MemoryResetCause, NoiseCheckParams,
    NoiseThresholds, SaturationLevel, TemporalParams, TemporalVariant,
};
use denoise_vulkan::{
    HistoryPrecision, HotPixelConfig, HotPixelCorrector, SpatialCountBinding, SpatialDenoiser, SpatialDenoiserConfig,
    TemporalDenoiser, TemporalDenoiserConfig,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use gpu_vulkan::kit_test_support::read_storage_image_bytes;
use gpu_vulkan::saturation::{DigestPart, Fnv1a64};
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, QualityError,
};
use isp_vulkan::saturation::{BenchMosaicStage, SequenceFrameFacts};

use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageId, BenchStageSetup};
use crate::saturation_bench::temporal_stage::adapter::{HISTORY_COUNTS_PART_LABEL, HISTORY_VALUES_PART_LABEL};
use crate::saturation_bench::temporal_stage::facts::{noise_thresholds, temporal_facts};

/// Связка `HotPixels + Anchored CR5 + Spatial` как одна `MosaicStage` (`ReadNeighbours`).
pub struct DenoisePairBenchStage {
    id: BenchStageId,
    context: GpuContext,
    hot_pixels: HotPixelCorrector,
    temporal: TemporalDenoiser,
    spatial: SpatialDenoiser,
    last_noise: Option<(u64, NoiseThresholds)>,
}

impl std::fmt::Debug for DenoisePairBenchStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "DenoisePairBenchStage({})", self.id.0)
    }
}

impl DenoisePairBenchStage {
    pub fn new(
        id: BenchStageId,
        variant: SpatialVariant,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Self, BenchStageError> {
        let mut hot_pixels = HotPixelCorrector::new(
            setup.context,
            HotPixelConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                static_defect_map: None,
            },
        )
        .map_err(|error| BenchStageError::CreateFailed {
            id: id.0,
            reason: error.to_string(),
        })?;
        hot_pixels.set_params(HotPixelParams::default());

        let limit = AccumulationLimit::new(16.0).map_err(|e| BenchStageError::CreateFailed {
            id: id.0,
            reason: e.to_string(),
        })?;
        let temporal = TemporalDenoiser::new(
            setup.context,
            &TemporalDenoiserConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                precision: HistoryPrecision::F16,
                memory_form: MemoryForm::Anchored,
                variant: TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
                params: TemporalParams {
                    limit,
                    sampler: HistorySampler::CatmullRom,
                    saturation: SaturationLevel::DEFAULT,
                    alignment_tolerance: AlignmentTolerance::DEFAULT,
                },
            },
        )
        .map_err(|error| BenchStageError::CreateFailed {
            id: id.0,
            reason: error.to_string(),
        })?;

        let spatial = SpatialDenoiser::new(
            setup.context,
            SpatialDenoiserConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                variant,
                params: SpatialParams::default(),
                allow_legacy_half_float_counts: false,
            },
        )
        .map_err(|error| BenchStageError::CreateFailed {
            id: id.0,
            reason: error.to_string(),
        })?;

        Ok(Self {
            id,
            context: setup.context.clone(),
            hot_pixels,
            temporal,
            spatial,
            last_noise: None,
        })
    }
}

impl MosaicStage for DenoisePairBenchStage {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::ReadNeighbours
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        let MosaicStagePlanes::ReadNeighbours(planes) = frame.planes else {
            return Err(QualityError::InvalidInput {
                what: "связке шумодава нужен режим ReadNeighbours".to_owned(),
            });
        };
        planes.check_distinct()?;
        let hot_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: planes.input,
                scratch: planes.output,
                output: planes.scratch,
            }),
            ..*frame
        };
        self.hot_pixels.check(&hot_frame)?;
        let temporal_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::InPlace { mosaic: planes.scratch },
            ..*frame
        };
        self.temporal.check(&temporal_frame)?;
        let spatial_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: planes.scratch,
                scratch: planes.input,
                output: planes.output,
            }),
            ..*frame
        };
        self.spatial.check(&spatial_frame)?;
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        let MosaicStagePlanes::ReadNeighbours(planes) = frame.planes else {
            return Err(QualityError::InvalidInput {
                what: "связке шумодава нужен режим ReadNeighbours".to_owned(),
            });
        };
        planes.check_distinct()?;

        // 1. Hot pixels: input -> scratch.
        let hot_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: planes.input,
                scratch: planes.output,
                output: planes.scratch,
            }),
            ..*frame
        };
        self.hot_pixels.record(command_buffer, &hot_frame)?;

        // 2. Барьер + Anchored CR5 InPlace на scratch.
        record_compute_pass_dependency(&self.context, command_buffer);
        let temporal_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::InPlace { mosaic: planes.scratch },
            ..*frame
        };
        self.temporal.record(command_buffer, &temporal_frame)?;

        // 3. Барьер + Spatial (scratch -> output) с картой накопления текущего кадра.
        let (seq, noise) = self.last_noise.take().ok_or_else(|| QualityError::InvalidInput {
            what: "связка шумодава: prepare_frame не вызван".to_owned(),
        })?;
        let count_binding = match self.temporal.latest_frame_counts() {
            Some(img) => SpatialCountBinding::CellByteImage(img),
            None => SpatialCountBinding::Missing,
        };
        self.spatial.prepare_frame(FrameSequence(seq), noise, count_binding);

        record_compute_pass_dependency(&self.context, command_buffer);
        let spatial_frame = MosaicStageFrame {
            planes: MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                input: planes.scratch,
                scratch: planes.input,
                output: planes.output,
            }),
            ..*frame
        };
        self.spatial.record(command_buffer, &spatial_frame)?;
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.hot_pixels.release_slot_after_fence(frame_slot)?;
        self.temporal.release_slot_after_fence(frame_slot)?;
        self.spatial.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}

impl BenchMosaicStage for DenoisePairBenchStage {
    fn label(&self) -> &'static str {
        self.id.0
    }

    fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        let noise = noise_thresholds(facts.noise).map_err(|e| QualityError::InvalidInput { what: e.to_string() })?;
        let temporal = temporal_facts(facts).map_err(|e| QualityError::InvalidInput { what: e.to_string() })?;
        self.hot_pixels
            .prepare_frame(FrameSequence(facts.sequence), noise, true);
        self.temporal.prepare_frame(&temporal);
        self.spatial
            .prepare_frame(FrameSequence(facts.sequence), noise, SpatialCountBinding::SingleFrame);
        self.last_noise = Some((facts.sequence, noise));
        Ok(())
    }

    fn reset_for_digest(&mut self) {
        self.temporal.reset(MemoryResetCause::Seek);
    }

    fn memory_bytes(&self) -> u64 {
        self.hot_pixels.memory_bytes() + self.temporal.memory_bytes().total() + self.spatial.memory_bytes().total()
    }

    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        let anchored = self
            .temporal
            .latest_anchored_history()
            .ok_or_else(|| QualityError::InvalidInput {
                what: format!(
                    "связка {}: опорной памяти нет ({:?})",
                    self.id.0,
                    self.temporal.last_outcome()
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
