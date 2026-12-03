//! Быстрые кандидаты слитого шумодава для превью 60 к/с на 12 Мп (`denoise_fused_fast`, сессия `08b`):
//! комбинации `HistorySampler::{Bilinear, CatmullRom}` + пространственного окна `3×3` / `Off`.

use super::*;
use crate::saturation_bench::catalog::{FusedSpatialBenchMode, FusedTemporalBenchSampler, FusedViewfinderBenchMode};

const fn fast_row(
    name: &'static str,
    sampler: FusedTemporalBenchSampler,
    spatial: FusedSpatialBenchMode,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::FusedRawViewfinder {
            mode: FusedViewfinderBenchMode::Fused { sampler, spatial },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFusedFast,
        summary,
    }
}

/// Строки группы `denoise_fused_fast` в порядке A/B/A прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "dff_ref",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFusedFast,
        summary: "12 Мп слитый видоискатель продукта с AWB (основа для denoise_fused_fast)",
    },
    fast_row(
        "dff_bilin_off",
        FusedTemporalBenchSampler::Bilinear,
        FusedSpatialBenchMode::Off,
        "12 Мп быстрый слитый шумодав (HotPixels + Anchored Bilinear, Off)",
    ),
    fast_row(
        "dff_bilin_chalf3",
        FusedTemporalBenchSampler::Bilinear,
        FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
        "12 Мп быстрый слитый шумодав (HotPixels + Anchored Bilinear + ChromaHalf 3x3)",
    ),
    fast_row(
        "dff_bilin_bil3",
        FusedTemporalBenchSampler::Bilinear,
        FusedSpatialBenchMode::Bilateral3x3,
        "12 Мп быстрый слитый шумодав (HotPixels + Anchored Bilinear + Bilateral 3x3)",
    ),
    fast_row(
        "dff_cr5_chalf3",
        FusedTemporalBenchSampler::CatmullRom,
        FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
        "12 Мп быстрый слитый шумодав (HotPixels + Anchored CR5 + ChromaHalf 3x3)",
    ),
    fast_row(
        "dff_cr5_bil3",
        FusedTemporalBenchSampler::CatmullRom,
        FusedSpatialBenchMode::Bilateral3x3,
        "12 Мп быстрый слитый шумодав (HotPixels + Anchored CR5 + Bilateral 3x3)",
    ),
    CatalogEntry {
        name: "dff_ref2",
        kind: viewfinder(ViewfinderVariant::Product),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFusedFast,
        summary: "12 Мп снова слитый видоискатель продукта с AWB (двойник основы)",
    },
];
