//! Кандидаты превью под размер экрана 1080×1440 (`denoise_screen`, сессия `08c`, решение `218`):
//! A/B/A сравнение разделённого (`record_preview_grid`) и слитого (`record_preview_raw`) путей с 12 Мп основой.

use super::*;
use crate::saturation_bench::catalog::{FusedSpatialBenchMode, FusedTemporalBenchSampler, FusedViewfinderBenchMode};

const fn fused_screen_row(
    name: &'static str,
    sampler: FusedTemporalBenchSampler,
    spatial: FusedSpatialBenchMode,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::ScreenPreviewViewfinder {
            mode: FusedViewfinderBenchMode::Fused { sampler, spatial },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseScreen,
        summary,
    }
}

/// Строки группы `denoise_screen` в порядке A/B/A прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "ds_ref",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseScreen,
        summary: "12 Мп слитый видоискатель продукта с AWB (основа A1 для denoise_screen)",
    },
    CatalogEntry {
        name: "ds_split_1080",
        kind: WorkloadKind::ScreenPreviewViewfinder {
            mode: FusedViewfinderBenchMode::SplitCellOnly,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseScreen,
        summary: "1080×1440 AreaBox превью: передний проход -> CellImageDn -> ISP (без шумодава)",
    },
    fused_screen_row(
        "ds_fused_off",
        FusedTemporalBenchSampler::CatmullRom,
        FusedSpatialBenchMode::Off,
        "1080×1440 AreaBox превью + FusedDenoiser (CR5, без пространственного, K_eff)",
    ),
    fused_screen_row(
        "ds_fused_chalf",
        FusedTemporalBenchSampler::CatmullRom,
        FusedSpatialBenchMode::ChromaOnlyHalfRes,
        "1080×1440 AreaBox превью + FusedDenoiser (CR5 + ChromaOnlyHalfRes, K_eff)",
    ),
    fused_screen_row(
        "ds_fused_bil",
        FusedTemporalBenchSampler::CatmullRom,
        FusedSpatialBenchMode::Bilateral5x5,
        "1080×1440 AreaBox превью + FusedDenoiser (CR5 + Bilateral 5x5, K_eff)",
    ),
    fused_screen_row(
        "ds_fused_chalf3",
        FusedTemporalBenchSampler::Bilinear,
        FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
        "1080×1440 AreaBox превью + FusedDenoiser (Bilinear + ChromaHalf 3x3, K_eff)",
    ),
    CatalogEntry {
        name: "ds_ref2",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseScreen,
        summary: "12 Мп снова слитый видоискатель продукта с AWB (двойник основы A2)",
    },
];
