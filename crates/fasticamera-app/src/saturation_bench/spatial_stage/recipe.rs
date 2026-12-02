//! Рецепты стадий сессии 06 на стенде насыщения: одиночные (`hot_px`, `sp_wav`, `sp_lc`, `sp_bil`)
//! и полные связки (`pr_wav`, `pr_lc`, `pr_bil`).

use denoise_model::spatial::SpatialVariant;

use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageId};

/// Что за стадия скрывается за [`BenchStageId`] в группах сессии 06.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpatialBenchKind {
    HotPixels,
    Spatial(SpatialVariant),
    Pair(SpatialVariant),
}

/// Рецепт стадии сессии 06.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpatialBenchRecipe {
    pub id: BenchStageId,
    pub kind: SpatialBenchKind,
}

impl SpatialBenchRecipe {
    pub const fn compares_with_reference(&self) -> bool {
        matches!(self.kind, SpatialBenchKind::HotPixels | SpatialBenchKind::Spatial(_))
    }
}

pub const SPATIAL_RECIPES: [SpatialBenchRecipe; 9] = [
    SpatialBenchRecipe {
        id: BenchStageId("hot_px"),
        kind: SpatialBenchKind::HotPixels,
    },
    SpatialBenchRecipe {
        id: BenchStageId("sp_wav"),
        kind: SpatialBenchKind::Spatial(SpatialVariant::Wavelet),
    },
    SpatialBenchRecipe {
        id: BenchStageId("sp_lc"),
        kind: SpatialBenchKind::Spatial(SpatialVariant::LumaChroma),
    },
    SpatialBenchRecipe {
        id: BenchStageId("sp_bil"),
        kind: SpatialBenchKind::Spatial(SpatialVariant::Bilateral),
    },
    SpatialBenchRecipe {
        id: BenchStageId("sp_chalf"),
        kind: SpatialBenchKind::Spatial(SpatialVariant::ChromaOnlyHalfRes),
    },
    SpatialBenchRecipe {
        id: BenchStageId("pr_wav"),
        kind: SpatialBenchKind::Pair(SpatialVariant::Wavelet),
    },
    SpatialBenchRecipe {
        id: BenchStageId("pr_lc"),
        kind: SpatialBenchKind::Pair(SpatialVariant::LumaChroma),
    },
    SpatialBenchRecipe {
        id: BenchStageId("pr_bil"),
        kind: SpatialBenchKind::Pair(SpatialVariant::Bilateral),
    },
    SpatialBenchRecipe {
        id: BenchStageId("pr_chalf"),
        kind: SpatialBenchKind::Pair(SpatialVariant::ChromaOnlyHalfRes),
    },
];

pub fn resolve(id: BenchStageId) -> Result<SpatialBenchRecipe, BenchStageError> {
    SPATIAL_RECIPES
        .into_iter()
        .find(|r| r.id == id)
        .ok_or(BenchStageError::Unknown { id: id.0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saturation_bench::bench_stage::StageChoice;
    use crate::saturation_bench::catalog::{WorkloadGroup, WorkloadKind, entries};

    fn is_spatial_group(group: WorkloadGroup) -> bool {
        matches!(
            group,
            WorkloadGroup::SpatialViewfinder
                | WorkloadGroup::SpatialVideo
                | WorkloadGroup::SpatialPairViewfinder
                | WorkloadGroup::SpatialPairVideo
        )
    }

    #[test]
    fn every_spatial_catalog_row_resolves_and_matches_parity_flag() {
        for entry in entries().filter(|e| is_spatial_group(e.group)) {
            let (stage, expects_parity) = match entry.kind {
                WorkloadKind::PlaneViewfinder { stage } | WorkloadKind::HeadroomV4WithStage { stage } => match stage {
                    StageChoice::Candidate { id } => (id, true),
                    StageChoice::CostOnly { id } => (id, false),
                    StageChoice::NoStage | StageChoice::NoStageOnSequence => continue,
                },
                other => panic!("{}: неожиданный вид {other:?}", entry.name),
            };
            if stage.0 == "anc_c" {
                continue;
            }
            let recipe = resolve(stage).unwrap_or_else(|e| panic!("{}: {e}", entry.name));
            assert_eq!(recipe.compares_with_reference(), expects_parity, "{}", entry.name);
        }
    }
}
