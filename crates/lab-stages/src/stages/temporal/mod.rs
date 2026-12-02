//! Стадии временного слоя шумодава на стенде (сессия 05): обёртка [`TemporalLabStage`] над
//! `denoise_vulkan::TemporalDenoiser` и два кандидата — [`noise_check`] и [`clamp`].
//!
//! # Кто чем владеет
//! * GPU-состояние (память прошлых кадров, карта накопления) и правило «сложить или начать заново» — у шумодава
//!   (`denoise-vulkan` и его учёт `denoise_model::MemoryLedger`). Обёртка их не повторяет.
//! * Обёртка владеет только переводом: ручки → параметры кандидата ([`noise_check::variant_from_knobs`],
//!   [`clamp::variant_from_knobs`], [`common_knobs::common_knobs`]), факты кадра стенда → факты слоя
//!   ([`facts_mapping`]), сброс стенда → причина сброса учёта, исход слоя → слова для окна, и счётом «сколько кадров
//!   в памяти» (у слоя такого вопроса нет; счёт ведётся по исходам кадров).
//!
//! # Инварианты
//! * Ручки — множители к модели шума (инвариант 4): абсолютных порогов среди ручек нет.
//! * Ручка не пересобирает шейдеры: все пайплайны слоя созданы в `TemporalDenoiser::new`, ручки — `set_variant` /
//!   `set_params` (данные uniform следующего кадра).
//! * Несовпавшее не подмешивается (инвариант 3): пробел фактов ([`facts_mapping::FactsGap`]), отказ слоя или сбой
//!   записи начинают память заново, а не складывают кадр «как получится».
//! * Точность памяти — `f16` на всё время жизни стадии ([`HISTORY_PRECISION`]): смена точности пересоздавала бы слой
//!   с компиляцией шейдеров, поэтому ручкой она не выставлена.

pub mod clamp;
pub mod common_knobs;
pub mod facts_mapping;
pub mod noise_check;
mod outcome;
#[cfg(test)]
pub(crate) mod tests_support;

use ash::vk;
use denoise_model::{MemoryForm, MemoryResetCause, TemporalParams, TemporalVariant};
use denoise_vulkan::{
    HistoryPrecision, TemporalCreateError, TemporalDenoiser, TemporalDenoiserConfig, TemporalOutcome,
};
use gpu_vulkan::context::GpuContext;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};

use self::common_knobs::{AlignmentChoice, CommonTemporalKnobs, common_knobs, memory_form_from_knobs};
use self::facts_mapping::{FactsGap, map_frame_facts};
use crate::descriptor::{StageDescriptor, StageInput};
use crate::facts::{MotionDemand, StageCountMap, StageCountStorage, StageFrameFacts, StageFrameOutcome};
use crate::registry::StageCreateError;
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};

/// Входы обоих кандидатов: паспорт (ISO, выдержка → модель шума и экспозиция), движение камеры, своя память.
pub const TEMPORAL_INPUTS: &[StageInput] = &[
    StageInput::FramePassport,
    StageInput::CameraMotion,
    StageInput::PreviousFrames,
];

/// Точность значений памяти на стенде. `f16` — то, что дешевле на телефоне (вдвое меньше трафика памяти), ошибка
/// значения ≤ 2⁻¹¹ много ниже шума одного кадра (`denoise_vulkan::layout`). Выбор между `f16` и `f32` по цене —
/// стенд насыщения, не ручка.
pub const HISTORY_PRECISION: HistoryPrecision = HistoryPrecision::F16;

/// Перевод ручек стадии в вариант её кандидата.
pub type VariantFromKnobs = fn(&StageKnobs) -> Result<TemporalVariant, String>;

/// Стадия временного слоя (см. модуль).
pub struct TemporalLabStage {
    descriptor: &'static StageDescriptor,
    context: GpuContext,
    extent: vk::Extent2D,
    frame_slots: usize,
    memory_form: MemoryForm,
    denoiser: TemporalDenoiser,
    variant_from_knobs: VariantFromKnobs,
    /// Правило совмещения по ручке.
    alignment: AlignmentChoice,
    /// Параметры рамки, поданные слою (предел нужен виду карты накопления).
    params: TemporalParams,
    /// Ручки не приняты (расхождение описания с моделью): слово для окна, слой работает с прошлыми ручками.
    knob_problem: Option<String>,
    /// Пробел фактов, поданных к следующему кадру.
    prepared_gap: Option<FactsGap>,
    /// Пробел фактов последнего записанного кадра.
    recorded_gap: Option<FactsGap>,
    /// Кадров в памяти с её начала (0 — памяти нет или она сброшена).
    frames_held: u64,
}

impl std::fmt::Debug for TemporalLabStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "TemporalLabStage(`{}`, {:?}, кадров в памяти {})",
            self.descriptor.id, self.alignment, self.frames_held
        )
    }
}

impl TemporalLabStage {
    /// Создаёт слой под описание `descriptor` с ручками по умолчанию (все пайплайны слоя — сразу).
    pub fn new(
        setup: &StageGpuSetup<'_>,
        descriptor: &'static StageDescriptor,
        variant_from_knobs: VariantFromKnobs,
    ) -> Result<Self, StageCreateError> {
        let defaults = StageKnobs::defaults(descriptor);
        let defect = |what: String| StageCreateError::Input {
            stage: descriptor.id.0,
            source: QualityError::InvalidConfig { what },
        };
        let variant = variant_from_knobs(&defaults).map_err(defect)?;
        let CommonTemporalKnobs { params, alignment } = common_knobs(&defaults).map_err(defect)?;
        let memory_form = memory_form_from_knobs(&defaults).map_err(defect)?;
        let denoiser = TemporalDenoiser::new(
            setup.context,
            &TemporalDenoiserConfig {
                extent: setup.extent,
                frame_slots: setup.frame_slots,
                precision: HISTORY_PRECISION,
                memory_form,
                variant,
                params,
            },
        )
        .map_err(|error| create_error(descriptor, error))?;
        Ok(Self {
            descriptor,
            context: setup.context.clone(),
            extent: setup.extent,
            frame_slots: setup.frame_slots,
            memory_form,
            denoiser,
            variant_from_knobs,
            alignment,
            params,
            knob_problem: None,
            prepared_gap: None,
            recorded_gap: None,
            frames_held: 0,
        })
    }

    /// Слой (тесты: счётчики учёта, память GPU).
    pub fn denoiser(&self) -> &TemporalDenoiser {
        &self.denoiser
    }

    /// Обновляет счёт кадров памяти по исходу только что записанного кадра. Отказ слоя оставил память старше
    /// прошлого обработанного кадра — следующий ответ модуля движения (от прошлого кадра) к ней не подходит, поэтому
    /// память сбрасывается (несовпавшее не подмешивается).
    fn note_recorded_frame(&mut self) {
        self.recorded_gap = self.prepared_gap.take();
        match self.denoiser.last_outcome() {
            TemporalOutcome::Restarted(_) => self.frames_held = 1,
            TemporalOutcome::Folded { .. } => {
                self.frames_held = self.frames_held.saturating_add(1);
                if self.denoiser.needs_reanchor() {
                    // Накопился сильный крен/масштаб (>24 px у углов): перевязываем якорь на следующем кадре.
                    self.denoiser.reset(MemoryResetCause::Explicit);
                }
            }
            TemporalOutcome::Refused(_) => {
                self.denoiser.reset(MemoryResetCause::ProcessingFailed);
                self.frames_held = 0;
            }
            TemporalOutcome::Failed | TemporalOutcome::NoFrameYet => self.frames_held = 0,
        }
    }
}

/// Ошибка создания слоя → ошибка создания стадии с её именем.
fn create_error(descriptor: &'static StageDescriptor, error: TemporalCreateError) -> StageCreateError {
    match error {
        TemporalCreateError::Gpu(source) => StageCreateError::Gpu {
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

/// Причина сброса стенда → причина сброса учёта памяти.
pub fn reset_cause(reason: MemoryReset) -> MemoryResetCause {
    match reason {
        MemoryReset::Seek => MemoryResetCause::Seek,
        MemoryReset::Reenabled => MemoryResetCause::Reenabled,
        MemoryReset::Requested => MemoryResetCause::Explicit,
    }
}

impl MosaicStage for TemporalLabStage {
    fn access(&self) -> MosaicStageAccess {
        // Единственный источник режима — описание стадии; что оно совпадает с режимом варианта слоя, сверяет тест.
        self.descriptor.access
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

impl LabStage for TemporalLabStage {
    fn descriptor(&self) -> &'static StageDescriptor {
        self.descriptor
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        let converted = (self.variant_from_knobs)(knobs).and_then(|variant| {
            common_knobs(knobs).and_then(|common| memory_form_from_knobs(knobs).map(|form| (variant, common, form)))
        });
        match converted {
            Ok((variant, common, memory_form)) => {
                if memory_form != self.memory_form {
                    // Переключение формы памяти (A/B на стенде ПК) пересоздаёт GPU-исполнитель и сбрасывает память.
                    let rebuilt = TemporalDenoiser::new(
                        &self.context,
                        &TemporalDenoiserConfig {
                            extent: self.extent,
                            frame_slots: self.frame_slots,
                            precision: HISTORY_PRECISION,
                            memory_form,
                            variant,
                            params: common.params,
                        },
                    );
                    match rebuilt {
                        Ok(denoiser) => {
                            self.denoiser = denoiser;
                            self.memory_form = memory_form;
                            self.frames_held = 0;
                        }
                        Err(error) => {
                            self.knob_problem = Some(format!("не удалось сменить форму памяти: {error}"));
                            return;
                        }
                    }
                } else {
                    self.denoiser.set_variant(variant);
                    self.denoiser.set_params(common.params);
                }
                self.params = common.params;
                self.alignment = common.alignment;
                self.knob_problem = None;
            }
            // Не молчим: слово уходит в исход кадра (окно), слой остаётся на прошлых ручках.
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
        self.alignment.motion_demand_for(self.memory_form)
    }

    fn prepare_frame(&mut self, facts: &StageFrameFacts<'_>) {
        let mapped = map_frame_facts(facts, self.alignment, self.memory_form);
        if mapped.gap.is_some() {
            // Факт не подан — кадр начинает память заново (выход = вход), причина пробела видна в окне.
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
        outcome::stage_outcome(self.denoiser.last_outcome(), self.recorded_gap.as_ref())
    }

    fn count_map(&self) -> Option<StageCountMap<'_>> {
        if let Some(history) = self.denoiser.latest_history() {
            return Some(StageCountMap {
                storage: StageCountStorage::HalfFloatBuffer(history.counts),
                extent: history.extent,
                limit_frames: self.params.limit.frames(),
            });
        }
        if let (Some(frame_counts), Some(history)) = (
            self.denoiser.latest_frame_counts(),
            self.denoiser.latest_anchored_history(),
        ) {
            return Some(StageCountMap {
                storage: StageCountStorage::ByteImage {
                    image: frame_counts,
                    cell_extent: history.cell_extent,
                },
                extent: history.plane_extent,
                limit_frames: self.params.limit.frames(),
            });
        }
        None
    }

    fn anchor_restarted_last_frame(&self) -> bool {
        self.memory_form == MemoryForm::Anchored
            && matches!(self.denoiser.last_outcome(), TemporalOutcome::Restarted(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stages::temporal::{clamp, noise_check};

    #[test]
    fn every_lab_reset_maps_to_its_own_ledger_cause() {
        assert_eq!(reset_cause(MemoryReset::Seek), MemoryResetCause::Seek);
        assert_eq!(reset_cause(MemoryReset::Reenabled), MemoryResetCause::Reenabled);
        // Кнопка «сбросить память» стенда — явная просьба.
        assert_eq!(reset_cause(MemoryReset::Requested), MemoryResetCause::Explicit);
    }

    #[test]
    fn descriptor_access_is_the_access_of_the_candidate_variant() {
        // Режим шва — свойство варианта слоя (`TemporalDenoiser::access`); описание стадии обязано совпасть, иначе
        // цепочка раздала бы стадии не те буферы.
        let check = noise_check::variant_from_knobs(&StageKnobs::defaults(&noise_check::STAGE)).unwrap();
        assert!(matches!(check, TemporalVariant::NoiseModelCheck(_)));
        assert_eq!(noise_check::STAGE.access, MosaicStageAccess::InPlace);
        let clamp_variant = clamp::variant_from_knobs(&StageKnobs::defaults(&clamp::STAGE)).unwrap();
        assert!(matches!(clamp_variant, TemporalVariant::NeighbourhoodClamp(_)));
        assert_eq!(clamp::STAGE.access, MosaicStageAccess::ReadNeighbours);
    }

    #[test]
    fn common_knobs_reach_limit_sampler_and_alignment() {
        use crate::knob::StageKnobValue;
        use crate::stages::temporal::common_knobs::{
            ACCUMULATION_LIMIT, ALIGNMENT, ALIGNMENT_TRIPOD, SAMPLER, SAMPLER_NEAREST,
        };
        let mut knobs = StageKnobs::defaults(&noise_check::STAGE);
        let defaults = common_knobs(&knobs).unwrap();
        assert_eq!(defaults.params.limit.frames(), 16.0);
        assert_eq!(defaults.params.sampler, denoise_model::HistorySampler::CatmullRom);
        assert_eq!(defaults.alignment, AlignmentChoice::GyroAndImage);
        assert_eq!(defaults.alignment.motion_demand(), MotionDemand::GyroAndImage);
        knobs.set(
            ACCUMULATION_LIMIT.id,
            StageKnobValue::Number(ACCUMULATION_LIMIT.check(4.0).unwrap()),
        );
        knobs.set(SAMPLER.id, StageKnobValue::Choice(SAMPLER_NEAREST));
        knobs.set(ALIGNMENT.id, StageKnobValue::Choice(ALIGNMENT_TRIPOD));
        let changed = common_knobs(&knobs).unwrap();
        assert_eq!(changed.params.limit.frames(), 4.0);
        assert_eq!(changed.params.sampler, denoise_model::HistorySampler::Nearest);
        assert_eq!(changed.alignment, AlignmentChoice::Tripod);
        assert_eq!(changed.alignment.policy(), denoise_model::AlignmentUse::AssumeStatic);
        // «Штатив» движение не спрашивает: владелец его и не считает.
        assert_eq!(changed.alignment.motion_demand(), MotionDemand::None);
        // Предел 1 — тоже допустимый край (память не копится).
        assert!(denoise_model::AccumulationLimit::new(ACCUMULATION_LIMIT.min as f32).is_ok());
    }

    #[test]
    fn alignment_tolerance_knob_reaches_the_shared_params_of_both_candidates_within_the_model_range() {
        use crate::knob::StageKnobValue;
        use crate::stages::temporal::common_knobs::ALIGNMENT_TOLERANCE;
        use denoise_model::AlignmentTolerance;
        for descriptor in [&noise_check::STAGE, &clamp::STAGE] {
            assert!(
                descriptor.knobs.iter().any(|knob| knob.id() == ALIGNMENT_TOLERANCE.id),
                "ручка допуска есть у {}",
                descriptor.id
            );
            let mut knobs = StageKnobs::defaults(descriptor);
            // Умолчание ручки — умолчание модели.
            assert_eq!(
                common_knobs(&knobs).unwrap().params.alignment_tolerance,
                AlignmentTolerance::DEFAULT
            );
            knobs.set(
                ALIGNMENT_TOLERANCE.id,
                StageKnobValue::Number(ALIGNMENT_TOLERANCE.check(2.0).unwrap()),
            );
            assert_eq!(common_knobs(&knobs).unwrap().params.alignment_tolerance.pixels(), 2.0);
        }
        // Оба края ручки допустимы для модели, а за краями ручка отказывает сама.
        for edge in [ALIGNMENT_TOLERANCE.min, ALIGNMENT_TOLERANCE.max] {
            assert_eq!(AlignmentTolerance::new(edge).map(AlignmentTolerance::pixels), Ok(edge));
        }
        assert!(ALIGNMENT_TOLERANCE.check(0.09).is_err() && ALIGNMENT_TOLERANCE.check(4.01).is_err());
        assert!((ALIGNMENT_TOLERANCE.min..=ALIGNMENT_TOLERANCE.max).contains(&ALIGNMENT_TOLERANCE.default));
    }
}
