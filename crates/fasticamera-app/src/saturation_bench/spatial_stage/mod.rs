//! Фабрика стадий шумодава сессии 06 и объединяющая фабрика `DenoiseStageFactory`
//! для временных, горячих, пространственных и парных строк стенда насыщения.

pub mod adapter;
pub mod device_parity;
pub mod pair_adapter;
pub mod recipe;

use isp_vulkan::saturation::BenchMosaicStage;

use self::adapter::{HotPixelBenchStage, SpatialBenchStage};
use self::pair_adapter::DenoisePairBenchStage;
use self::recipe::SpatialBenchKind;
use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageFactory, BenchStageId, BenchStageSetup};
use crate::saturation_bench::fused_stage::{self, adapter::FusedBenchStage};
use crate::saturation_bench::stage_parity::{StageParityOutcome, StageParityRequest};
use crate::saturation_bench::temporal_stage::TemporalStageFactory;

/// Единая фабрика всех стадий шумодава на стенде насыщения (`05`, `05c`, `06`, `08b`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DenoiseStageFactory;

impl BenchStageFactory for DenoiseStageFactory {
    fn create(
        &self,
        id: BenchStageId,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Box<dyn BenchMosaicStage>, BenchStageError> {
        if let Ok(fused_recipe) = fused_stage::resolve(id) {
            return Ok(Box::new(FusedBenchStage::new(
                fused_recipe.id,
                fused_recipe.sampler,
                fused_recipe.spatial_mode,
                setup,
            )?));
        }
        if let Ok(spatial_recipe) = recipe::resolve(id) {
            return match spatial_recipe.kind {
                SpatialBenchKind::HotPixels => Ok(Box::new(HotPixelBenchStage::new(id, setup)?)),
                SpatialBenchKind::Spatial(variant) => Ok(Box::new(SpatialBenchStage::new(id, variant, setup)?)),
                SpatialBenchKind::Pair(variant) => Ok(Box::new(DenoisePairBenchStage::new(id, variant, setup)?)),
            };
        }
        TemporalStageFactory.create(id, setup)
    }

    fn device_parity(&self, id: BenchStageId, request: &StageParityRequest<'_>) -> Option<StageParityOutcome> {
        if let Ok(fused_recipe) = fused_stage::resolve(id) {
            return Some(fused_stage::device_parity::measure(&fused_recipe, request));
        }
        if let Ok(spatial_recipe) = recipe::resolve(id) {
            return Some(match spatial_recipe.kind {
                SpatialBenchKind::Pair(_) => StageParityOutcome::Unavailable {
                    reason: format!("связка {:?} помечена CostOnly", id.0),
                },
                _ => device_parity::measure(&spatial_recipe, request),
            });
        }
        TemporalStageFactory.device_parity(id, request)
    }
}
