//! [`DenoiserBenchStage`] — временной слой шумодава (`denoise_vulkan::TemporalDenoiser`) как стадия стенда насыщения
//! (`BenchMosaicStage`): факты кадра серии → факты слоя, сброс перед отпечатком → сброс памяти с причиной, память GPU
//! слоя, части отпечатка — память прошлых кадров и карта накопления.
//!
//! Команды кадра адаптер не пишет: шов `MosaicStage` целиком у слоя (режим плоскостей — свойство варианта слоя).

use ash::vk;
use denoise_model::{FrameAlignment, MemoryResetCause};
use denoise_vulkan::{TemporalDenoiser, TemporalDenoiserConfig};
use gpu_vulkan::kit_test_support::read_storage_image_bytes;
use gpu_vulkan::saturation::{DigestPart, Fnv1a64};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use isp_vulkan::saturation::{BenchMosaicStage, SequenceFrameFacts};

use super::facts::temporal_facts;
use super::recipe::{FramePlan, TemporalRecipe};
use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageSetup};

/// Метка части отпечатка «значения памяти прошлых кадров».
pub const HISTORY_VALUES_PART_LABEL: &str = "history_values";
/// Метка части отпечатка «карта накопления» (сколько кадров сложилось, знак — метка насыщения).
pub const HISTORY_COUNTS_PART_LABEL: &str = "history_counts";
/// Причина сброса памяти перед кадрами отпечатка: стенд «перематывает» серию к кадру 0.
const DIGEST_RESET_CAUSE: MemoryResetCause = MemoryResetCause::Seek;
/// Причина сброса опыта «начало памяти каждый кадр» (`FramePlan::RestartEveryFrame`): просьба стенда.
const ABLATION_RESET_CAUSE: MemoryResetCause = MemoryResetCause::Explicit;

/// Временной слой на стенде (см. модуль).
pub struct DenoiserBenchStage {
    denoiser: TemporalDenoiser,
    recipe: TemporalRecipe,
}

impl std::fmt::Debug for DenoiserBenchStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "DenoiserBenchStage({}, {:?})",
            self.recipe.id.0, self.denoiser
        )
    }
}

impl DenoiserBenchStage {
    /// Создаёт слой целиком (память, uniform-блоки, все пайплайны) под плоскость и слоты `setup`.
    pub fn new(setup: &BenchStageSetup<'_>, recipe: TemporalRecipe) -> Result<Self, BenchStageError> {
        let config = TemporalDenoiserConfig {
            extent: setup.extent,
            frame_slots: setup.frame_slots,
            precision: recipe.precision,
            memory_form: recipe.memory_form,
            variant: recipe.variant(),
            params: recipe.params()?,
        };
        let denoiser =
            TemporalDenoiser::new_with_ablation(setup.context, &config, recipe.ablation).map_err(|error| {
                BenchStageError::CreateFailed {
                    id: recipe.id.0,
                    reason: error.to_string(),
                }
            })?;
        Ok(Self { denoiser, recipe })
    }

    /// Слой (чтение: итог кадра, память для паритета).
    pub fn denoiser(&self) -> &TemporalDenoiser {
        &self.denoiser
    }

    /// Рецепт стадии.
    pub fn recipe(&self) -> &TemporalRecipe {
        &self.recipe
    }

    /// Отпечаток байт буфера памяти (блокирующее чтение).
    fn buffer_part(
        label: &'static str,
        buffer: &gpu_vulkan::device_buffer::DeviceBuffer,
    ) -> Result<DigestPart, QualityError> {
        let mut hash = Fnv1a64::new();
        hash.update(&buffer.read_back_blocking()?);
        Ok(DigestPart {
            label,
            digest: hash.finish(),
        })
    }
}

impl MosaicStage for DenoiserBenchStage {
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

impl BenchMosaicStage for DenoiserBenchStage {
    fn label(&self) -> &'static str {
        self.recipe.id.0
    }

    fn prepare_frame(&mut self, facts: &SequenceFrameFacts) -> Result<(), QualityError> {
        let mut temporal = temporal_facts(facts).map_err(|error| QualityError::InvalidInput {
            what: error.to_string(),
        })?;
        match self.recipe.frame_plan {
            FramePlan::AsSequence => {}
            FramePlan::IdentityAlignment => {
                // Только известный сдвиг становится «неподвижна»; начало потока остаётся «нет ответа».
                if let FrameAlignment::Aligned { .. } = temporal.alignment {
                    temporal.alignment = FrameAlignment::AssumedStatic;
                }
            }
            FramePlan::RestartEveryFrame => self.denoiser.reset(ABLATION_RESET_CAUSE),
        }
        self.denoiser.prepare_frame(&temporal);
        Ok(())
    }

    fn reset_for_digest(&mut self) {
        self.denoiser.reset(DIGEST_RESET_CAUSE);
    }

    fn memory_bytes(&self) -> u64 {
        self.denoiser.memory_bytes().total()
    }

    /// Память прошлых кадров и карта накопления после последнего кадра. Памяти нет (ни одного записанного кадра или
    /// последний не удался) — ошибка: отпечаток стадии без её памяти выдал бы «совпало» там, где сравнивать нечего.
    fn digest_parts(&self) -> Result<Vec<DigestPart>, QualityError> {
        if let Some(history) = self.denoiser.latest_history() {
            return Ok(vec![
                Self::buffer_part(HISTORY_VALUES_PART_LABEL, history.values)?,
                Self::buffer_part(HISTORY_COUNTS_PART_LABEL, history.counts)?,
            ]);
        }
        if let Some(anchored) = self.denoiser.latest_anchored_history() {
            let mut values_hash = Fnv1a64::new();
            values_hash.update(&read_storage_image_bytes(anchored.values_dn, anchored.current_use)?);
            let mut counts_hash = Fnv1a64::new();
            counts_hash.update(&anchored.counts.read_bytes_blocking(anchored.current_use)?);
            return Ok(vec![
                DigestPart {
                    label: HISTORY_VALUES_PART_LABEL,
                    digest: values_hash.finish(),
                },
                DigestPart {
                    label: HISTORY_COUNTS_PART_LABEL,
                    digest: counts_hash.finish(),
                },
            ]);
        }
        Err(QualityError::InvalidInput {
            what: format!(
                "стадия {}: памяти прошлых кадров нет (итог последнего кадра {:?})",
                self.recipe.id.0,
                self.denoiser.last_outcome()
            ),
        })
    }
}
