//! Адаптеры одиночных стадий (`HotPixelCorrector` и `SpatialDenoiser`) к шву `BenchMosaicStage`.

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::{SpatialParams, SpatialVariant};
use denoise_vulkan::{HotPixelConfig, HotPixelCorrector, SpatialCountBinding, SpatialDenoiser, SpatialDenoiserConfig};
use gpu_vulkan::saturation::DigestPart;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use isp_vulkan::saturation::{BenchMosaicStage, SequenceFrameFacts};

use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageId, BenchStageSetup};
use crate::saturation_bench::temporal_stage::facts::noise_thresholds;

/// Стадия коррекции горячих пикселей на стенде насыщения.
pub struct HotPixelBenchStage {
    id: BenchStageId,
    corrector: HotPixelCorrector,
}

impl std::fmt::Debug for HotPixelBenchStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "HotPixelBenchStage({})", self.id.0)
    }
}

impl HotPixelBenchStage {
    pub fn new(id: BenchStageId, setup: &BenchStageSetup<'_>) -> Result<Self, BenchStageError> {
        let mut corrector = HotPixelCorrector::new(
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
        corrector.set_params(HotPixelParams::default());
        Ok(Self { id, corrector })
    }

    pub fn corrector(&self) -> &HotPixelCorrector {
        &self.corrector
    }
}

impl MosaicStage for HotPixelBenchStage {
    fn access(&self) -> MosaicStageAccess {
        self.corrector.access()
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.corrector.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.corrector.record(command_buffer, frame)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.corrector.release_slot_after_fence(frame_slot)
    }
}

impl BenchMosaicStage for HotPixelBenchStage {
    fn label(&self) -> &'static str {
        self.id.0
    }

    fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        let noise = noise_thresholds(facts.noise).map_err(|e| QualityError::InvalidInput { what: e.to_string() })?;
        self.corrector.prepare_frame(FrameSequence(facts.sequence), noise, true);
        Ok(())
    }

    fn reset_for_digest(&mut self) {}

    fn memory_bytes(&self) -> u64 {
        self.corrector.memory_bytes()
    }

    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        Ok(Vec::new())
    }
}

/// Одиночная пространственная стадия на стенде насыщения (`SingleFrame`, без адаптера FrameFollowing).
pub struct SpatialBenchStage {
    id: BenchStageId,
    denoiser: SpatialDenoiser,
}

impl std::fmt::Debug for SpatialBenchStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "SpatialBenchStage({}, {:?})",
            self.id.0,
            self.denoiser.variant()
        )
    }
}

impl SpatialBenchStage {
    pub fn new(
        id: BenchStageId,
        variant: SpatialVariant,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Self, BenchStageError> {
        let denoiser = SpatialDenoiser::new(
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
        Ok(Self { id, denoiser })
    }

    pub fn denoiser(&self) -> &SpatialDenoiser {
        &self.denoiser
    }
}

impl MosaicStage for SpatialBenchStage {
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

impl BenchMosaicStage for SpatialBenchStage {
    fn label(&self) -> &'static str {
        self.id.0
    }

    fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        let noise = noise_thresholds(facts.noise).map_err(|e| QualityError::InvalidInput { what: e.to_string() })?;
        self.denoiser
            .prepare_frame(FrameSequence(facts.sequence), noise, SpatialCountBinding::SingleFrame);
        Ok(())
    }

    fn reset_for_digest(&mut self) {}

    fn memory_bytes(&self) -> u64 {
        self.denoiser.memory_bytes().total()
    }

    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        Ok(Vec::new())
    }
}
