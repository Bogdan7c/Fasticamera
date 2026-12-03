//! Быстрые кандидаты слитого шумодава на 4K60 (`4096×2304`, форма `16b`, `denoise_fused_video_fast`, сессия `08b`).

use super::*;
use crate::saturation_bench::bench_stage::BenchStageId;
use crate::saturation_bench::headroom_tuning::{
    ColorTailChoice, CouplingChoice, DemosaicChoice, HeadroomExperiment, LevelsChoice, LutSizeChoice, LutWhiteChoice,
};

const VIDEO_16B: HeadroomExperiment = HeadroomExperiment::PRODUCT
    .levels(LevelsChoice::Cell2x2)
    .demosaic(DemosaicChoice::HamiltonAdams)
    .coupling(CouplingChoice::FusedDirect)
    .color_tail(ColorTailChoice::LogShaperLut {
        size: LutSizeChoice::Grid65,
        white: LutWhiteChoice::DualCenterCorner,
    });

const fn row(name: &'static str, experiment: HeadroomExperiment, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4Tuned(experiment),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseFusedVideoFast,
        summary,
    }
}

/// Строки группы `denoise_fused_video_fast` в порядке A/B/A прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    row(
        "dfvf_ref",
        VIDEO_16B,
        "4K60 форма 16b без шумодава (Cell2x2 + слитый HA + LUT 65³)",
    ),
    row(
        "dfvf_bilin_off",
        VIDEO_16B.spatial(BenchStageId("fused_bilin_off")),
        "4K60 форма 16b + быстрый слитый шумодав (HotPixels + Anchored Bilinear, Off)",
    ),
    row(
        "dfvf_bilin_chalf3",
        VIDEO_16B.spatial(BenchStageId("fused_bilin_chalf3")),
        "4K60 форма 16b + быстрый слитый шумодав (HotPixels + Anchored Bilinear + ChromaHalf 3x3)",
    ),
    row(
        "dfvf_bilin_bil3",
        VIDEO_16B.spatial(BenchStageId("fused_bilin_bil3")),
        "4K60 форма 16b + быстрый слитый шумодав (HotPixels + Anchored Bilinear + Bilateral 3x3)",
    ),
    row(
        "dfvf_cr5_chalf3",
        VIDEO_16B.spatial(BenchStageId("fused_cr5_chalf3")),
        "4K60 форма 16b + быстрый слитый шумодав (HotPixels + Anchored CR5 + ChromaHalf 3x3)",
    ),
    row("dfvf_ref2", VIDEO_16B, "4K60 форма 16b без шумодава (повтор основы)"),
];
