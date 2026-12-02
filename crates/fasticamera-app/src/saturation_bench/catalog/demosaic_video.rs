//! Работы группы `demosaic_video`: цена и паритет кандидатов демозаика на 4K60 (`4096×2304`, сессия 07, вилка DN6).
//!
//! Сравниваем `Menon` (8 проходов) против однопроходных `Bilinear`, `HamiltonAdams`, `HalfResGuided`, а также
//! разрезанного (`SeparatePlanes`) и слитого (`FusedDirect`) выходов с точным цветовым хвостом.

use super::*;
use crate::saturation_bench::headroom_tuning::{CouplingChoice, DemosaicChoice, HeadroomExperiment};

const PRODUCT: HeadroomExperiment = HeadroomExperiment::PRODUCT;

const fn row(name: &'static str, experiment: HeadroomExperiment, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4Tuned(experiment),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DemosaicVideo,
        summary,
    }
}

/// Строки группы `demosaic_video` в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    row("dm_v4_ref", PRODUCT, "4K60 эталон V4: Menon 8 проходов + точный выход"),
    row(
        "dm_bil_sep",
        PRODUCT.demosaic(DemosaicChoice::Bilinear),
        "4K60 демозаик Bilinear 3×3 (отдельный проход) + точный выход",
    ),
    row(
        "dm_ha_sep",
        PRODUCT.demosaic(DemosaicChoice::HamiltonAdams),
        "4K60 демозаик Hamilton-Adams 5×5 (отдельный проход) + точный выход",
    ),
    row(
        "dm_hrc_sep",
        PRODUCT.demosaic(DemosaicChoice::HalfResGuided),
        "4K60 демозаик HalfResGuided (отдельный проход) + точный выход",
    ),
    row(
        "dm_bil_fused",
        PRODUCT
            .demosaic(DemosaicChoice::Bilinear)
            .coupling(CouplingChoice::FusedDirect),
        "4K60 слитый Bilinear + точный выход (без промежуточных плоскостей RGB)",
    ),
    row(
        "dm_ha_fused",
        PRODUCT
            .demosaic(DemosaicChoice::HamiltonAdams)
            .coupling(CouplingChoice::FusedDirect),
        "4K60 слитый Hamilton-Adams + точный выход (без промежуточных плоскостей RGB)",
    ),
    row(
        "dm_hrc_fused",
        PRODUCT
            .demosaic(DemosaicChoice::HalfResGuided)
            .coupling(CouplingChoice::FusedDirect),
        "4K60 слитый HalfResGuided + точный выход (без промежуточных плоскостей RGB)",
    ),
    row(
        "dm_v4_ref2",
        PRODUCT,
        "4K60 эталон V4 (повтор в конце группы для контроля теплового дрейфа)",
    ),
];
