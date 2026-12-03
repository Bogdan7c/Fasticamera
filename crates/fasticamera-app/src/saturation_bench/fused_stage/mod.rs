//! Рецепты слитого шумодава [`denoise_vulkan::FusedDenoiser`] для стенда насыщения (сессия `08b`).

pub mod adapter;
pub mod device_parity;

use denoise_model::{FusedSpatialMode, HistorySampler};

use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageId};

/// Описание одного режима слитого шумодава на стенде насыщения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FusedBenchRecipe {
    pub id: BenchStageId,
    pub sampler: HistorySampler,
    pub spatial_mode: FusedSpatialMode,
}

/// Идентификаторы стадий слитого шумодава на стенде (эталоны 08b и быстрые кандидаты 60 к/с / 4K60).
pub const FUSED_RECIPES: [FusedBenchRecipe; 8] = [
    FusedBenchRecipe {
        id: BenchStageId("fused_off"),
        sampler: HistorySampler::CatmullRom,
        spatial_mode: FusedSpatialMode::Off,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_bil"),
        sampler: HistorySampler::CatmullRom,
        spatial_mode: FusedSpatialMode::Bilateral5x5,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_chalf"),
        sampler: HistorySampler::CatmullRom,
        spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_bilin_off"),
        sampler: HistorySampler::Bilinear,
        spatial_mode: FusedSpatialMode::Off,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_bilin_chalf3"),
        sampler: HistorySampler::Bilinear,
        spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes3x3,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_bilin_bil3"),
        sampler: HistorySampler::Bilinear,
        spatial_mode: FusedSpatialMode::Bilateral3x3,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_cr5_chalf3"),
        sampler: HistorySampler::CatmullRom,
        spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes3x3,
    },
    FusedBenchRecipe {
        id: BenchStageId("fused_cr5_bil3"),
        sampler: HistorySampler::CatmullRom,
        spatial_mode: FusedSpatialMode::Bilateral3x3,
    },
];

/// Найти рецепт слитого шумодава по `id`.
pub fn resolve(id: BenchStageId) -> Result<FusedBenchRecipe, BenchStageError> {
    FUSED_RECIPES
        .into_iter()
        .find(|recipe| recipe.id == id)
        .ok_or(BenchStageError::Unknown { id: id.0 })
}

/// Идентификатор стадии для заданного пространственного режима и сэмплера истории.
pub const fn stage_id_for(mode: FusedSpatialMode, sampler: HistorySampler) -> BenchStageId {
    match (sampler, mode) {
        (HistorySampler::CatmullRom, FusedSpatialMode::Off) => FUSED_RECIPES[0].id,
        (HistorySampler::CatmullRom, FusedSpatialMode::Bilateral5x5) => FUSED_RECIPES[1].id,
        (HistorySampler::CatmullRom, FusedSpatialMode::ChromaOnlyHalfRes) => FUSED_RECIPES[2].id,
        (HistorySampler::Bilinear, FusedSpatialMode::Off) => FUSED_RECIPES[3].id,
        (HistorySampler::Bilinear, FusedSpatialMode::ChromaOnlyHalfRes3x3) => FUSED_RECIPES[4].id,
        (HistorySampler::Bilinear, FusedSpatialMode::Bilateral3x3) => FUSED_RECIPES[5].id,
        (HistorySampler::CatmullRom, FusedSpatialMode::ChromaOnlyHalfRes3x3) => FUSED_RECIPES[6].id,
        (HistorySampler::CatmullRom, FusedSpatialMode::Bilateral3x3) => FUSED_RECIPES[7].id,
        (HistorySampler::Bilinear, FusedSpatialMode::Bilateral5x5)
        | (HistorySampler::Nearest, FusedSpatialMode::Bilateral5x5) => FUSED_RECIPES[1].id,
        (HistorySampler::Bilinear, FusedSpatialMode::ChromaOnlyHalfRes)
        | (HistorySampler::Nearest, FusedSpatialMode::ChromaOnlyHalfRes) => FUSED_RECIPES[2].id,
        (HistorySampler::Nearest, FusedSpatialMode::Off) => FUSED_RECIPES[0].id,
        (HistorySampler::Nearest, FusedSpatialMode::ChromaOnlyHalfRes3x3) => FUSED_RECIPES[6].id,
        (HistorySampler::Nearest, FusedSpatialMode::Bilateral3x3) => FUSED_RECIPES[7].id,
    }
}
