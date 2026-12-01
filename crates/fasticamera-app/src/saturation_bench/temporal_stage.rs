//! Кандидаты временного слоя шумодава на стенде насыщения (план `denoise`, сессия 05, пакет G2).
//!
//! # Кто чем владеет
//! * [`recipe`] — данные: имя стадии каталога → кандидат × точность памяти × выборка истории (без GPU);
//! * [`facts`] — перевод фактов кадра серии стенда в факты кадра слоя (модель шума, совмещение, экспозиция, поток);
//! * [`adapter`] — слой `denoise_vulkan::TemporalDenoiser` как стадия стенда (`BenchMosaicStage`);
//! * [`device_parity`] — паритет кандидата с эталоном `denoise-model` на самом устройстве;
//! * [`TemporalStageFactory`] — фабрика исполнителя: создаёт стадию строки по имени и мерит её паритет.
//!
//! Слой и его эталон получают вариант и параметры из ОДНОГО рецепта: расхождение настроек между ценой и паритетом
//! невозможно по построению.

pub mod adapter;
pub mod anchored_parity;
pub mod device_parity;
pub mod facts;
pub mod memory_parity;
pub mod recipe;

use isp_vulkan::saturation::BenchMosaicStage;

use super::bench_stage::{BenchStageError, BenchStageFactory, BenchStageId, BenchStageSetup};
use super::stage_parity::{StageParityOutcome, StageParityRequest};
use adapter::DenoiserBenchStage;

/// Фабрика кандидатов временного слоя (на телефоне — `services::executor_over_context`, на ПК — тесты).
#[derive(Debug, Clone, Copy, Default)]
pub struct TemporalStageFactory;

impl BenchStageFactory for TemporalStageFactory {
    fn create(
        &self,
        id: BenchStageId,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Box<dyn BenchMosaicStage>, BenchStageError> {
        let recipe = recipe::resolve(id)?;
        Ok(Box::new(DenoiserBenchStage::new(setup, recipe)?))
    }

    fn device_parity(&self, id: BenchStageId, request: &StageParityRequest<'_>) -> Option<StageParityOutcome> {
        Some(match recipe::resolve(id) {
            // Паритет просят только у строки-кандидата (`StageChoice::Candidate`); опыты, меняющие ответ или ход
            // кадров, стоят в каталоге как `CostOnly` и сюда не приходят. Кандидат с таким рецептом — расхождение
            // каталога и рецепта: «не измерено» с причиной (провал строки), а не тихое «паритета нет».
            Ok(recipe) if !recipe.compares_with_reference() => StageParityOutcome::Unavailable {
                reason: format!(
                    "рецепт стадии {:?} с эталоном не сверяется (опыт меняет ответ или ход кадров), а строка \
                     каталога — кандидат с паритетом: в каталоге она должна быть `CostOnly`",
                    id.0
                ),
            },
            Ok(recipe) => device_parity::measure(&recipe, request),
            Err(error) => StageParityOutcome::Unavailable {
                reason: error.to_string(),
            },
        })
    }
}
