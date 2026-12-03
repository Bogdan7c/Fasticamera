//! Работы группы `denoise_fused` (сессия `08b`, ворота `DN82`): 12 Мп видоискатель `4096×3072` с
//! продуктовым AWB каждый 4-й кадр — эталон, разделённый `CellImageDn` и три режима слитого `FusedDenoiser`.

use super::*;
use crate::saturation_bench::catalog::{FusedSpatialBenchMode, FusedTemporalBenchSampler, FusedViewfinderBenchMode};

/// Строки группы `denoise_fused` в порядке A/B/A прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "df_ref",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFused,
        summary: "12 Мп слитый видоискатель продукта с AWB (основа для denoise_fused)",
    },
    CatalogEntry {
        name: "df_split_cell",
        kind: WorkloadKind::FusedRawViewfinder {
            mode: FusedViewfinderBenchMode::SplitCellOnly,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFused,
        summary: "12 Мп передний проход в CellImageDn (RGBA16F) + видоискатель (без шумодава)",
    },
    CatalogEntry {
        name: "df_fused_off",
        kind: WorkloadKind::FusedRawViewfinder {
            mode: FusedViewfinderBenchMode::Fused {
                sampler: FusedTemporalBenchSampler::CatmullRom,
                spatial: FusedSpatialBenchMode::Off,
            },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFused,
        summary: "12 Мп слитый шумодав (HotPixels + Anchored CR5, без пространственного) -> CellImageDn -> ISP",
    },
    CatalogEntry {
        name: "df_fused_bil",
        kind: WorkloadKind::FusedRawViewfinder {
            mode: FusedViewfinderBenchMode::Fused {
                sampler: FusedTemporalBenchSampler::CatmullRom,
                spatial: FusedSpatialBenchMode::Bilateral5x5,
            },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFused,
        summary: "12 Мп слитый шумодав (HotPixels + Anchored CR5 + Bilateral 5x5) -> CellImageDn -> ISP",
    },
    CatalogEntry {
        name: "df_fused_chalf",
        kind: WorkloadKind::FusedRawViewfinder {
            mode: FusedViewfinderBenchMode::Fused {
                sampler: FusedTemporalBenchSampler::CatmullRom,
                spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes,
            },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFused,
        summary: "12 Мп слитый шумодав (HotPixels + Anchored CR5 + ChromaOnlyHalfRes) -> CellImageDn -> ISP",
    },
    CatalogEntry {
        name: "df_ref2",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFused,
        summary: "12 Мп снова слитый видоискатель продукта с AWB (двойник первой основы)",
    },
];
