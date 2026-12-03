//! Стадия коррекции горячих, холодных и статически дефектных пикселей (`hot_pixels`).

use ash::vk;
use denoise_model::NoiseThresholds;
use denoise_model::hot_pixels::{ColdSigma, HotPixelParams, HotSigma, PointProtectSigma};
use denoise_vulkan::{HotPixelConfig, HotPixelCorrector, HotPixelCreateError, HotPixelGpuOutcome};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use noise_model::NoModelReason;

use crate::descriptor::{StageDescriptor, StageId, StageInput};
use crate::facts::{StageFrameFacts, StageFrameOutcome, StageNoise};
use crate::knob::{KnobId, KnobScale, KnobSpec, KnobUnit, StageKnob};
use crate::registry::{StageCreateError, StageFactory};
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};

pub const HOT_SIGMA: KnobSpec = KnobSpec {
    id: KnobId("hot_sigma"),
    title: "Порог горячих пикселей",
    hint: "На сколько сигм шума яркий одиночный выброс должен превышать восьмерых соседей своего цвета CFA, \
           чтобы считаться горячим дефектом.",
    unit: KnobUnit::NoiseSigmas,
    min: 3.0,
    max: 12.0,
    default: 6.0,
    scale: KnobScale::Logarithmic,
};

pub const COLD_SIGMA: KnobSpec = KnobSpec {
    id: KnobId("cold_sigma"),
    title: "Порог холодных пикселей",
    hint: "На сколько сигм шума тёмный одиночный провал должен лежать ниже восьмерых соседей своего цвета CFA, \
           чтобы считаться холодным дефектом.",
    unit: KnobUnit::NoiseSigmas,
    min: 3.0,
    max: 12.0,
    default: 7.0,
    scale: KnobScale::Logarithmic,
};

pub const POINT_PROTECT_SIGMA: KnobSpec = KnobSpec {
    id: KnobId("point_protect_sigma"),
    title: "Защита ярких точек",
    hint: "Строгость проверки протяжённости яркой детали (звезда, фонарь) по другим цветам окна 5x5. \
           Меньше - звёзды защищаются чаще, больше - заменяется больше сомнительных выбросов.",
    unit: KnobUnit::NoiseSigmas,
    min: 1.5,
    max: 8.0,
    default: 3.5,
    scale: KnobScale::Logarithmic,
};

pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("hot_pixels"),
    title: "Горячие и дефектные пиксели",
    hint: "Заменяет одиночные горячие/холодные выбросы и статические дефекты медианой 8 соседей того же цвета CFA, \
           не трогая настоящие звёзды и отблески (проверка 5x5 по другим цветам) и не искажая G1 != G2.",
    knobs: &[
        StageKnob::Number(HOT_SIGMA),
        StageKnob::Number(COLD_SIGMA),
        StageKnob::Number(POINT_PROTECT_SIGMA),
    ],
    inputs: &[StageInput::FramePassport],
    access: MosaicStageAccess::ReadNeighbours,
};

pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create: |setup| Ok(Box::new(HotPixelLabStage::new(setup)?)),
};

pub struct HotPixelLabStage {
    corrector: HotPixelCorrector,
    knob_problem: Option<String>,
    prepared_gap: Option<String>,
    recorded_gap: Option<String>,
}

impl std::fmt::Debug for HotPixelLabStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "HotPixelLabStage")
    }
}

impl HotPixelLabStage {
    pub fn new(setup: &StageGpuSetup<'_>) -> Result<Self, StageCreateError> {
        let mut corrector = HotPixelCorrector::new(
            setup.context,
            HotPixelConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                static_defect_map: None,
            },
        )
        .map_err(|error| map_create_error(&STAGE, error))?;
        if let Ok(params) = params_from_knobs(&StageKnobs::defaults(&STAGE)) {
            corrector.set_params(params);
        }
        Ok(Self {
            corrector,
            knob_problem: None,
            prepared_gap: None,
            recorded_gap: None,
        })
    }

    pub fn corrector(&self) -> &HotPixelCorrector {
        &self.corrector
    }
}

impl MosaicStage for HotPixelLabStage {
    fn access(&self) -> MosaicStageAccess {
        STAGE.access
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.corrector.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.recorded_gap = self.prepared_gap.take();
        self.corrector.record(command_buffer, frame)
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.corrector.release_slot_after_fence(frame_slot)
    }
}

impl LabStage for HotPixelLabStage {
    fn descriptor(&self) -> &'static StageDescriptor {
        &STAGE
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        match params_from_knobs(knobs) {
            Ok(params) => {
                self.corrector.set_params(params);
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
        self.prepared_gap = gap;
        self.corrector.prepare_frame(facts.sequence, noise, true);
    }

    fn frame_outcome(&self) -> StageFrameOutcome {
        if let Some(problem) = &self.knob_problem {
            return StageFrameOutcome::Refused {
                reason: format!("ручки не приняты: {problem}"),
            };
        }
        match self.corrector.last_outcome() {
            HotPixelGpuOutcome::NoFrameYet => StageFrameOutcome::NoFrameYet,
            HotPixelGpuOutcome::Applied { static_map_used } => StageFrameOutcome::Applied {
                detail: if *static_map_used {
                    "динамическая + статическая карта".to_owned()
                } else {
                    "динамическая очистка по модели шума".to_owned()
                },
            },
            HotPixelGpuOutcome::Disabled => StageFrameOutcome::Bypassed {
                reason: "выключена".to_owned(),
            },
            HotPixelGpuOutcome::Bypassed(reason) => StageFrameOutcome::Bypassed {
                reason: self
                    .recorded_gap
                    .as_deref()
                    .map_or_else(|| format!("нет модели шума ({reason:?})"), str::to_owned),
            },
            HotPixelGpuOutcome::Refused(refusal) => StageFrameOutcome::Refused {
                reason: refusal.to_string(),
            },
            HotPixelGpuOutcome::Failed => StageFrameOutcome::Failed,
        }
    }
}

pub(crate) fn params_from_knobs(knobs: &StageKnobs) -> Result<HotPixelParams, String> {
    let hot = knobs
        .value(HOT_SIGMA.id)
        .ok_or_else(|| format!("нет ручки `{}`", HOT_SIGMA.id))?;
    let cold = knobs
        .value(COLD_SIGMA.id)
        .ok_or_else(|| format!("нет ручки `{}`", COLD_SIGMA.id))?;
    let protect = knobs
        .value(POINT_PROTECT_SIGMA.id)
        .ok_or_else(|| format!("нет ручки `{}`", POINT_PROTECT_SIGMA.id))?;
    Ok(HotPixelParams {
        hot_sigma: HotSigma::new(hot.get() as f32).map_err(|e| e.to_string())?,
        cold_sigma: ColdSigma::new(cold.get() as f32).map_err(|e| e.to_string())?,
        point_protect_sigma: PointProtectSigma::new(protect.get() as f32).map_err(|e| e.to_string())?,
    })
}

fn map_create_error(descriptor: &'static StageDescriptor, error: HotPixelCreateError) -> StageCreateError {
    match error {
        HotPixelCreateError::Gpu(source) => StageCreateError::Gpu {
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
