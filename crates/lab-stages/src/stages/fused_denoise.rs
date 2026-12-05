//! Слитый шумодав под Adreno 740 ([`denoise_vulkan::FusedDenoiser`]):
//! `HotPixels → Anchored CR5 → {Off | Bilateral 5×5 | ChromaOnlyHalfRes}` в виде единой стадии стенда
//! (`fused_denoise`, `MosaicStageAccess::InPlace`).

use ash::vk;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{
    FusedSpatialMode, MemoryForm, MemoryResetCause, NoiseCheckParams, RestartReason, TemporalParams, TemporalVariant,
};
use denoise_vulkan::{FusedCreateError, FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};

use crate::choice::{ChoiceId, ChoiceKnobSpec, ChoiceOption};
use crate::descriptor::{StageDescriptor, StageId};
use crate::facts::{MotionDemand, StageCountMap, StageCountStorage, StageFrameFacts, StageFrameOutcome, StageRestart};
use crate::knob::{KnobId, KnobSpec, StageKnob};
use crate::registry::{StageCreateError, StageFactory};
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};
use crate::stages::hot_pixels;
use crate::stages::spatial::common_knobs::{
    CHROMA_STRENGTH, DETAIL_PRESERVE, FRESH_BOOST, LUMA_STRENGTH, SHADOW_BOOST,
    SHADOW_LEVEL as SPATIAL_BASE_SHADOW_LEVEL, spatial_params_from_knobs_with_shadow_level,
};
use crate::stages::temporal::TEMPORAL_INPUTS;
use crate::stages::temporal::common_knobs::{
    ACCUMULATION_LIMIT, ALIGNMENT, ALIGNMENT_TOLERANCE, AlignmentChoice, SAMPLER, common_knobs,
};
use crate::stages::temporal::facts_mapping::{FactsGap, map_frame_facts};
use crate::stages::temporal::noise_check::{
    SHADOW_LEVEL as TEMPORAL_SHADOW_LEVEL, SHADOW_STRICTNESS, STRENGTH, STRICTNESS, variant_from_knobs,
};
use crate::stages::temporal::reset_cause;

/// Включены ли горячие пиксели.
pub const HOT_ENABLED_YES: ChoiceId = ChoiceId("enabled");
/// Горячие пиксели отключены.
pub const HOT_ENABLED_NO: ChoiceId = ChoiceId("disabled");

/// Ручка «Горячие пиксели».
pub const HOT_ENABLED: ChoiceKnobSpec = ChoiceKnobSpec {
    id: KnobId("hot_enabled"),
    title: "Горячие пиксели",
    hint: "Коррекция одиночных горячих/холодных выбросов до временной упаковки в проходе 1.",
    options: &[
        ChoiceOption {
            id: HOT_ENABLED_YES,
            title: "Включены",
            hint: "Чистить горячие/холодные пиксели перед временным слоем.",
        },
        ChoiceOption {
            id: HOT_ENABLED_NO,
            title: "Выключены",
            hint: "Передать сырую мозаику во временной слой без чистки выбросов.",
        },
    ],
    default: HOT_ENABLED_YES,
};

/// Без пространственного прохода (только горячие пиксели + временной).
pub const SPATIAL_MODE_OFF: ChoiceId = ChoiceId("off");
/// Однопроходный совместный двусторонний фильтр 5×5.
pub const SPATIAL_MODE_BILATERAL: ChoiceId = ChoiceId("bilateral");
/// Полуразрешённый фильтр только цветного шума (`ChromaOnlyHalfRes`, 5×5).
pub const SPATIAL_MODE_CHROMA_HALF: ChoiceId = ChoiceId("chroma_half");
/// Быстрый совместный двусторонний фильтр 3×3 (кандидат для 60 к/с / 4K60).
pub const SPATIAL_MODE_BILATERAL_3X3: ChoiceId = ChoiceId("bilateral_3x3");
/// Быстрый фильтр только цветного шума 3×3 (кандидат для 60 к/с / 4K60).
pub const SPATIAL_MODE_CHROMA_HALF_3X3: ChoiceId = ChoiceId("chroma_half_3x3");

/// Ручка «Пространственный режим».
pub const SPATIAL_MODE: ChoiceKnobSpec = ChoiceKnobSpec {
    id: KnobId("spatial_mode"),
    title: "Пространственный режим",
    hint: "Выбор фильтра прохода 3 слитого шумодава (меняется на лету без пересборки пайплайнов).",
    options: &[
        ChoiceOption {
            id: SPATIAL_MODE_OFF,
            title: "Только временной",
            hint: "Проход 3 переводит итоговую мозаику без пространственного сглаживания.",
        },
        ChoiceOption {
            id: SPATIAL_MODE_BILATERAL,
            title: "Bilateral 5×5",
            hint: "Эталонный двусторонний фильтр 5×5 по luma/chroma с защитой краёв.",
        },
        ChoiceOption {
            id: SPATIAL_MODE_CHROMA_HALF,
            title: "Только цвет 5×5 (полуразрешение)",
            hint: "Эталонный фильтр цветности 5×5: чистит цветную сыпь по ячейкам 2×2, зелёные не трогает.",
        },
        ChoiceOption {
            id: SPATIAL_MODE_BILATERAL_3X3,
            title: "Bilateral 3×3 (быстрый)",
            hint: "Быстрый двусторонний фильтр 3×3 по luma/chroma для превью 60 к/с и 4K60.",
        },
        ChoiceOption {
            id: SPATIAL_MODE_CHROMA_HALF_3X3,
            title: "Только цвет 3×3 (быстрый)",
            hint: "Быстрый фильтр цветности 3×3 для превью 60 к/с и 4K60, зелёные не трогает.",
        },
    ],
    default: SPATIAL_MODE_BILATERAL,
};

/// Отдельный id для уровня теней пространственного фильтра, чтобы не пересекаться с `shadow_level` временного слоя.
pub const SPATIAL_SHADOW_LEVEL: KnobSpec = KnobSpec {
    id: KnobId("spatial_shadow_level"),
    ..SPATIAL_BASE_SHADOW_LEVEL
};

/// Описание слитой стадии стенда.
pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("fused_denoise"),
    title: "Слитый шумодав (Adreno 740)",
    hint: "Три прохода в одной стадии: горячие пиксели + опорное временное накопление CR5 + пространственный фильтр.",
    knobs: &[
        StageKnob::Choice(HOT_ENABLED),
        StageKnob::Number(hot_pixels::HOT_SIGMA),
        StageKnob::Number(hot_pixels::COLD_SIGMA),
        StageKnob::Number(hot_pixels::POINT_PROTECT_SIGMA),
        StageKnob::Number(STRENGTH),
        StageKnob::Number(STRICTNESS),
        StageKnob::Number(SHADOW_STRICTNESS),
        StageKnob::Number(TEMPORAL_SHADOW_LEVEL),
        StageKnob::Number(ACCUMULATION_LIMIT),
        StageKnob::Choice(SAMPLER),
        StageKnob::Choice(ALIGNMENT),
        StageKnob::Number(ALIGNMENT_TOLERANCE),
        StageKnob::Choice(SPATIAL_MODE),
        StageKnob::Number(LUMA_STRENGTH),
        StageKnob::Number(CHROMA_STRENGTH),
        StageKnob::Number(SHADOW_BOOST),
        StageKnob::Number(SPATIAL_SHADOW_LEVEL),
        StageKnob::Number(DETAIL_PRESERVE),
        StageKnob::Number(FRESH_BOOST),
    ],
    inputs: TEMPORAL_INPUTS,
    access: MosaicStageAccess::InPlace,
};

/// Фабрика стадии для [`crate::StageRegistry`].
pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create: |setup| Ok(Box::new(FusedLabStage::new(setup)?)),
};

#[derive(Debug)]
struct ParsedFusedKnobs {
    hot_enabled: bool,
    hot_params: HotPixelParams,
    temporal_knobs: NoiseCheckParams,
    temporal_params: TemporalParams,
    alignment: AlignmentChoice,
    spatial_mode: FusedSpatialMode,
    spatial_params: SpatialParams,
}

fn parse_knobs(knobs: &StageKnobs) -> Result<ParsedFusedKnobs, String> {
    let hot_choice = knobs
        .choice(HOT_ENABLED.id)
        .ok_or_else(|| format!("нет ручки `{}`", HOT_ENABLED.id))?;
    let hot_enabled = match hot_choice {
        HOT_ENABLED_YES => true,
        HOT_ENABLED_NO => false,
        other => return Err(format!("ручка `{}`: неизвестная возможность `{other}`", HOT_ENABLED.id)),
    };
    let hot_params = hot_pixels::params_from_knobs(knobs)?;
    let TemporalVariant::NoiseModelCheck(temporal_knobs) = variant_from_knobs(knobs)?;
    let common = common_knobs(knobs)?;
    let spatial_choice = knobs
        .choice(SPATIAL_MODE.id)
        .ok_or_else(|| format!("нет ручки `{}`", SPATIAL_MODE.id))?;
    let spatial_mode = spatial_mode_from_choice(spatial_choice)
        .ok_or_else(|| format!("ручка `{}`: неизвестный режим `{spatial_choice}`", SPATIAL_MODE.id))?;
    let spatial_params = spatial_params_from_knobs_with_shadow_level(knobs, SPATIAL_SHADOW_LEVEL)?;
    Ok(ParsedFusedKnobs {
        hot_enabled,
        hot_params,
        temporal_knobs,
        temporal_params: common.params,
        alignment: common.alignment,
        spatial_mode,
        spatial_params,
    })
}

/// Переводит выбор ручки `SPATIAL_MODE` в [`FusedSpatialMode`].
pub fn spatial_mode_from_choice(option: ChoiceId) -> Option<FusedSpatialMode> {
    match option {
        SPATIAL_MODE_OFF => Some(FusedSpatialMode::Off),
        SPATIAL_MODE_BILATERAL => Some(FusedSpatialMode::Bilateral5x5),
        SPATIAL_MODE_CHROMA_HALF => Some(FusedSpatialMode::ChromaOnlyHalfRes),
        SPATIAL_MODE_BILATERAL_3X3 => Some(FusedSpatialMode::Bilateral3x3),
        SPATIAL_MODE_CHROMA_HALF_3X3 => Some(FusedSpatialMode::ChromaOnlyHalfRes3x3),
        _ => None,
    }
}

/// Слитая стадия стенда на базе [`FusedDenoiser`].
pub struct FusedLabStage {
    denoiser: FusedDenoiser,
    alignment: AlignmentChoice,
    temporal_params: TemporalParams,
    knob_problem: Option<String>,
    prepared_gap: Option<FactsGap>,
    recorded_gap: Option<FactsGap>,
    frames_held: u64,
}

impl std::fmt::Debug for FusedLabStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "FusedLabStage(mode={:?}, held={})",
            self.denoiser.spatial_mode(),
            self.frames_held
        )
    }
}

impl FusedLabStage {
    /// Создаёт стадию и все пайплайны [`FusedDenoiser`] заранее.
    pub fn new(setup: &StageGpuSetup<'_>) -> Result<Self, StageCreateError> {
        let defaults = StageKnobs::defaults(&STAGE);
        let parsed = parse_knobs(&defaults).map_err(|what| StageCreateError::Input {
            stage: STAGE.id.0,
            source: QualityError::InvalidConfig { what },
        })?;
        let denoiser = FusedDenoiser::new(
            setup.context,
            &FusedDenoiserConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                hot_enabled: parsed.hot_enabled,
                hot_params: parsed.hot_params,
                static_defect_map: None,
                temporal_knobs: parsed.temporal_knobs,
                temporal_params: parsed.temporal_params,
                spatial_mode: parsed.spatial_mode,
                spatial_params: parsed.spatial_params,
                raw_support: None,
                pipeline_profile: FusedPipelineProfile::All,
            },
        )
        .map_err(map_create_error)?;
        Ok(Self {
            denoiser,
            alignment: parsed.alignment,
            temporal_params: parsed.temporal_params,
            knob_problem: None,
            prepared_gap: None,
            recorded_gap: None,
            frames_held: 0,
        })
    }

    /// Ссылка на внутренний [`FusedDenoiser`] (тесты и инспекция счётчиков).
    pub fn denoiser(&self) -> &FusedDenoiser {
        &self.denoiser
    }

    fn note_recorded_frame(&mut self) {
        self.recorded_gap = self.prepared_gap.take();
        match self.denoiser.last_outcome() {
            FusedOutcome::Restarted { .. } => self.frames_held = 1,
            FusedOutcome::Folded { .. } => {
                if self.denoiser.last_was_soft_rebase() {
                    // При SoftRebase старая память переносится с ограничением вклада <= 4 кадров + новый кадр.
                    self.frames_held = self.frames_held.saturating_add(1).min(5);
                } else {
                    self.frames_held = self.frames_held.saturating_add(1);
                }
                if self.denoiser.needs_reanchor() {
                    // Накопился сильный крен/масштаб (>128 px у углов): мягкая перевязка на следующем кадре.
                    self.denoiser.request_soft_rebase();
                }
            }
            FusedOutcome::Refused(_) => {
                self.denoiser.reset(MemoryResetCause::ProcessingFailed);
                self.frames_held = 0;
            }
            FusedOutcome::Failed | FusedOutcome::NoFrameYet => self.frames_held = 0,
        }
    }
}

fn map_create_error(error: FusedCreateError) -> StageCreateError {
    match error {
        FusedCreateError::Gpu(source) => StageCreateError::Gpu {
            stage: STAGE.id.0,
            source,
        },
        other => StageCreateError::Input {
            stage: STAGE.id.0,
            source: QualityError::InvalidInput {
                what: other.to_string(),
            },
        },
    }
}

impl MosaicStage for FusedLabStage {
    fn access(&self) -> MosaicStageAccess {
        STAGE.access
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.denoiser.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        let recorded = self.denoiser.record(command_buffer, frame);
        self.note_recorded_frame();
        recorded
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.denoiser.release_slot_after_fence(frame_slot)
    }
}

impl LabStage for FusedLabStage {
    fn descriptor(&self) -> &'static StageDescriptor {
        &STAGE
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        match parse_knobs(knobs) {
            Ok(parsed) => {
                self.denoiser.set_hot_enabled(parsed.hot_enabled);
                self.denoiser.set_hot_params(parsed.hot_params);
                self.denoiser.set_temporal_knobs(parsed.temporal_knobs);
                self.denoiser.set_temporal_params(parsed.temporal_params);
                self.denoiser.set_spatial_mode(parsed.spatial_mode);
                self.denoiser.set_spatial_params(parsed.spatial_params);
                self.temporal_params = parsed.temporal_params;
                self.alignment = parsed.alignment;
                self.knob_problem = None;
            }
            Err(problem) => self.knob_problem = Some(problem),
        }
    }

    fn reset_memory(&mut self, reason: MemoryReset) {
        self.denoiser.reset(reset_cause(reason));
        self.frames_held = 0;
    }

    fn memory_state(&self) -> StageMemoryState {
        match self.frames_held {
            0 => StageMemoryState::Empty,
            frames => StageMemoryState::Holding { frames },
        }
    }

    fn motion_demand(&self) -> MotionDemand {
        self.alignment.motion_demand_for(MemoryForm::Anchored)
    }

    fn prepare_frame(&mut self, facts: &StageFrameFacts<'_>) {
        let mapped = map_frame_facts(facts, self.alignment, MemoryForm::Anchored);
        if mapped.gap.is_some() {
            self.denoiser.reset(MemoryResetCause::Explicit);
        }
        self.prepared_gap = mapped.gap;
        self.denoiser.prepare_frame(&mapped.facts);
    }

    fn frame_outcome(&self) -> StageFrameOutcome {
        if let Some(problem) = &self.knob_problem {
            return StageFrameOutcome::Refused {
                reason: format!("ручки не приняты: {problem}"),
            };
        }
        match self.denoiser.last_outcome() {
            FusedOutcome::NoFrameYet => StageFrameOutcome::NoFrameYet,
            FusedOutcome::Folded { skipped_frames, .. } => StageFrameOutcome::Folded {
                skipped_frames: *skipped_frames,
            },
            FusedOutcome::Restarted {
                reason: RestartReason::Requested(MemoryResetCause::Explicit),
                ..
            } if self.recorded_gap.is_some() => StageFrameOutcome::Restarted(StageRestart::FactsGap(
                self.recorded_gap.as_ref().map(FactsGap::describe).unwrap_or_default(),
            )),
            FusedOutcome::Restarted { reason, .. } => {
                StageFrameOutcome::Restarted(StageRestart::Memory(reason.clone()))
            }
            FusedOutcome::Refused(refusal) => StageFrameOutcome::Refused {
                reason: refusal.to_string(),
            },
            FusedOutcome::Failed => StageFrameOutcome::Failed,
        }
    }

    fn count_map(&self) -> Option<StageCountMap<'_>> {
        let frame_counts = self.denoiser.latest_frame_counts()?;
        let history = self.denoiser.latest_anchored_history()?;
        Some(StageCountMap {
            storage: StageCountStorage::ByteImage {
                image: frame_counts,
                cell_extent: history.cell_extent,
            },
            extent: history.plane_extent,
            limit_frames: self.temporal_params.limit.frames(),
        })
    }

    fn anchor_restarted_last_frame(&self) -> bool {
        matches!(self.denoiser.last_outcome(), FusedOutcome::Restarted { .. }) || self.denoiser.last_was_soft_rebase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_knobs_validate_and_defaults_parse() {
        assert_eq!(STAGE.validate(), Ok(()));
        let parsed = parse_knobs(&StageKnobs::defaults(&STAGE));
        assert!(parsed.is_ok(), "{parsed:?}");
        if let Ok(parsed) = parsed {
            assert!(parsed.hot_enabled);
            assert_eq!(parsed.spatial_mode, FusedSpatialMode::Bilateral5x5);
        }
    }

    #[test]
    fn stage_uses_in_place_access() {
        assert_eq!(STAGE.access, MosaicStageAccess::InPlace);
    }
}
