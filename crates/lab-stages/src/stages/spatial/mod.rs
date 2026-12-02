//! Стадии пространственного слоя на стенде (`Wavelet`, `LumaChroma`, `Bilateral`).

pub mod bilateral;
pub mod chroma_half;
pub mod common_knobs;
pub mod luma_chroma;
pub mod wavelet;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::NoiseThresholds;
use denoise_model::spatial::{SpatialBypassReason, SpatialCountKind, SpatialOutcome, SpatialVariant};
use denoise_vulkan::{
    SpatialCountBinding, SpatialCreateError, SpatialDenoiser, SpatialDenoiserConfig, SpatialGpuOutcome,
};
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, QualityError};
use noise_model::NoModelReason;

use self::common_knobs::spatial_params_from_knobs;
use crate::descriptor::{StageDescriptor, StageInput};
use crate::facts::{ChainCountInput, StageCountStorage, StageFrameFacts, StageFrameOutcome, StageNoise};
use crate::registry::StageCreateError;
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};

pub const SPATIAL_INPUTS: &[StageInput] = &[StageInput::FramePassport, StageInput::AccumulationMap];

/// Общая обёртка `SpatialDenoiser` для трёх кандидатов пространственного слоя.
pub struct SpatialLabStage {
    descriptor: &'static StageDescriptor,
    denoiser: SpatialDenoiser,
    knob_problem: Option<String>,
    prepared_noise: Option<(FrameSequence, NoiseThresholds, Option<String>)>,
    recorded_gap: Option<String>,
}

impl std::fmt::Debug for SpatialLabStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "SpatialLabStage(`{}`)", self.descriptor.id)
    }
}

impl SpatialLabStage {
    pub fn new(
        setup: &StageGpuSetup<'_>,
        descriptor: &'static StageDescriptor,
        variant: SpatialVariant,
    ) -> Result<Self, StageCreateError> {
        let params =
            spatial_params_from_knobs(&StageKnobs::defaults(descriptor)).map_err(|what| StageCreateError::Input {
                stage: descriptor.id.0,
                source: QualityError::InvalidConfig { what },
            })?;
        let denoiser = SpatialDenoiser::new(
            setup.context,
            SpatialDenoiserConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                variant,
                params,
                // На стенде поддерживаем обе формы временной памяти (`Anchored` и `FrameFollowing`).
                allow_legacy_half_float_counts: true,
            },
        )
        .map_err(|error| map_create_error(descriptor, error))?;
        Ok(Self {
            descriptor,
            denoiser,
            knob_problem: None,
            prepared_noise: None,
            recorded_gap: None,
        })
    }

    pub fn denoiser(&self) -> &SpatialDenoiser {
        &self.denoiser
    }
}

impl MosaicStage for SpatialLabStage {
    fn access(&self) -> isp_vulkan::quality::MosaicStageAccess {
        self.descriptor.access
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.denoiser.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.record_in_chain(command_buffer, frame, ChainCountInput::SingleFrame)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.denoiser.release_slot_after_fence(frame_slot)
    }
}

impl LabStage for SpatialLabStage {
    fn descriptor(&self) -> &'static StageDescriptor {
        self.descriptor
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        match spatial_params_from_knobs(knobs) {
            Ok(params) => {
                self.denoiser.set_params(params);
                self.knob_problem = None;
            }
            Err(problem) => self.knob_problem = Some(problem),
        }
    }

    fn reset_memory(&mut self, _reason: MemoryReset) {}

    fn memory_state(&self) -> StageMemoryState {
        StageMemoryState::Stateless
    }

    fn prepare_frame(&mut self, facts: &StageFrameFacts<'_>) {
        let (noise, gap) = match facts.noise {
            StageNoise::Resolved(outcome) => (NoiseThresholds::from_outcome(outcome), None),
            StageNoise::SourceUnavailable(reason) => (
                NoiseThresholds::Unavailable(NoModelReason::ProfileAbsent),
                Some(reason.to_owned()),
            ),
        };
        // Заполняем `SingleFrame` заранее, чтобы `check` прошёл до `record_in_chain`; в `record_in_chain`
        // подставится фактическая карта накопления от временного слоя.
        self.denoiser
            .prepare_frame(facts.sequence, noise, SpatialCountBinding::SingleFrame);
        self.prepared_noise = Some((facts.sequence, noise, gap));
    }

    fn record_in_chain(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        count_input: ChainCountInput<'_>,
    ) -> Result<(), QualityError> {
        if let Some((seq, noise, gap)) = self.prepared_noise.take() {
            self.recorded_gap = gap;
            let count_binding = match count_input {
                ChainCountInput::SingleFrame => SpatialCountBinding::SingleFrame,
                ChainCountInput::Missing => SpatialCountBinding::Missing,
                ChainCountInput::Available(map) => match map.storage {
                    StageCountStorage::ByteImage { image, .. } => SpatialCountBinding::CellByteImage(image),
                    StageCountStorage::HalfFloatBuffer(buf) => SpatialCountBinding::LegacyHalfFloatBuffer(buf),
                },
            };
            self.denoiser.prepare_frame(seq, noise, count_binding);
        }
        self.denoiser.record(command_buffer, frame)
    }

    fn frame_outcome(&self) -> StageFrameOutcome {
        if let Some(problem) = &self.knob_problem {
            return StageFrameOutcome::Refused {
                reason: format!("ручки не приняты: {problem}"),
            };
        }
        match self.denoiser.last_outcome() {
            SpatialGpuOutcome::NoFrameYet => StageFrameOutcome::NoFrameYet,
            SpatialGpuOutcome::Processed(SpatialOutcome::Applied { count_source }) => StageFrameOutcome::Applied {
                detail: match count_source {
                    SpatialCountKind::SingleFrame => "одиночный кадр (N = 1)".to_owned(),
                    SpatialCountKind::AccumulationMap => "по карте накопления".to_owned(),
                },
            },
            SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(reason)) => StageFrameOutcome::Bypassed {
                reason: match reason {
                    SpatialBypassReason::NoNoiseModel(r) => self
                        .recorded_gap
                        .as_deref()
                        .map_or_else(|| format!("нет модели шума ({r:?})"), str::to_owned),
                    SpatialBypassReason::NoCountMap => "временной слой не выдал карту накопления".to_owned(),
                    SpatialBypassReason::ZeroStrength => "сила яркости и цвета равна 0".to_owned(),
                },
            },
            SpatialGpuOutcome::Refused(refusal) => StageFrameOutcome::Refused {
                reason: refusal.to_string(),
            },
            SpatialGpuOutcome::Failed => StageFrameOutcome::Failed,
        }
    }
}

fn map_create_error(descriptor: &'static StageDescriptor, error: SpatialCreateError) -> StageCreateError {
    match error {
        SpatialCreateError::Gpu(source) => StageCreateError::Gpu {
            stage: descriptor.id.0,
            source,
        },
        other => StageCreateError::Input {
            stage: descriptor.id.0,
            source: QualityError::InvalidInput {
                what: other.to_string(),
            },
        },
    }
}
