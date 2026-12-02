//! Работы группы `plane_cut_awb` (план `denoise`, сессия 08): налог разреза уровней
//! ПРОДУКТОВОГО пути видоискателя со статистикой AWB каждый 4-й кадр на 4096×3072.
//!
//! Чередование «слитый продукт → разделённый продукт (`ViewfinderFrontPass` + `record_from_cleaned_mosaic`) →
//! снова слитый продукт»: позволяет измерить цену разделения со статистикой AWB на Adreno 740 в одном окне
//! и проверить паритет картинки (`PairGate::AtMostCodes { codes: 1 }`).

use super::*;

/// Строки группы в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "pca_fused",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCutAwb,
        summary: "слитый проход видоискателя с AWB каждый 4-й кадр (основа для plane_cut_awb)",
    },
    CatalogEntry {
        name: "pca_split",
        kind: WorkloadKind::ProductSplitViewfinder,
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCutAwb,
        summary: "продуктовый передний проход (AWB каждый 4-й кадр) + видоискатель из очищенной мозаики",
    },
    CatalogEntry {
        name: "pca_fused_again",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCutAwb,
        summary: "снова слитый проход с AWB каждый 4-й кадр (двойник первой основы)",
    },
];
