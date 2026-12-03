//! Работы группы `denoise_fused_video` (сессия `08b`): связка 4K60 в форме `16b`
//! (`Cell2x2` + Hamilton–Adams + слитый `LUT 65³`) со слитым шумодавом `FusedDenoiser`.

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
        group: WorkloadGroup::DenoiseFusedVideo,
        summary,
    }
}

/// Строки группы `denoise_fused_video` в порядке A/B/A прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    row(
        "dfv_ref",
        VIDEO_16B,
        "4K60 форма 16b без шумодава (Cell2x2 + слитый HA + LUT 65³)",
    ),
    row(
        "dfv_fused_off",
        VIDEO_16B.spatial(BenchStageId("fused_off")),
        "4K60 форма 16b + слитый шумодав (HotPixels + Anchored CR5, Off)",
    ),
    row(
        "dfv_fused_bil",
        VIDEO_16B.spatial(BenchStageId("fused_bil")),
        "4K60 форма 16b + слитый шумодав (HotPixels + Anchored CR5 + Bilateral 5x5)",
    ),
    row(
        "dfv_fused_chalf",
        VIDEO_16B.spatial(BenchStageId("fused_chalf")),
        "4K60 форма 16b + слитый шумодав (HotPixels + Anchored CR5 + ChromaOnlyHalfRes)",
    ),
    row("dfv_ref2", VIDEO_16B, "4K60 форма 16b без шумодава (повтор основы)"),
];
