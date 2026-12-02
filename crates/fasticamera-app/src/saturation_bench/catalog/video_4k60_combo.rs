//! Работы группы `video_4k60_combo`: полные сборки кандидатов (`Cell2x2` + демозаик + слитый `3D-LUT` ± шумодав)
//! на 4K60 (`4096×2304`) и 12 Мп видоискателе (`4096×3072`).

use super::*;
use crate::saturation_bench::bench_stage::BenchStageId;
use crate::saturation_bench::headroom_tuning::{
    ColorTailChoice, CouplingChoice, DemosaicChoice, HeadroomExperiment, HeadroomFrameSize, LevelsChoice,
    LutSizeChoice, LutWhiteChoice,
};

const PRODUCT: HeadroomExperiment = HeadroomExperiment::PRODUCT;
const CELLS: HeadroomExperiment = PRODUCT.levels(LevelsChoice::Cell2x2);
const LUT33_DUAL: ColorTailChoice = ColorTailChoice::LogShaperLut {
    size: LutSizeChoice::Grid33,
    white: LutWhiteChoice::DualCenterCorner,
};
const LUT65_DUAL: ColorTailChoice = ColorTailChoice::LogShaperLut {
    size: LutSizeChoice::Grid65,
    white: LutWhiteChoice::DualCenterCorner,
};

const fn row(name: &'static str, experiment: HeadroomExperiment, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4Tuned(experiment),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::Video4k60Combo,
        summary,
    }
}

/// Строки группы `video_4k60_combo` в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    row(
        "v4k_cells_ha_exact",
        CELLS.demosaic(DemosaicChoice::HamiltonAdams),
        "4K60 уровни Cell2x2 + HA + точный выход",
    ),
    row(
        "v4k_cells_ha_fused_lut65",
        CELLS
            .demosaic(DemosaicChoice::HamiltonAdams)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT65_DUAL),
        "4K60 уровни Cell2x2 + слитый HA + LUT 65³ (без шумодава)",
    ),
    row(
        "v4k_cells_hrc_fused_lut65",
        CELLS
            .demosaic(DemosaicChoice::HalfResGuided)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT65_DUAL),
        "4K60 уровни Cell2x2 + слитый HRC + LUT 65³ (без шумодава)",
    ),
    row(
        "v4k_cells_bil_fused_lut33",
        CELLS
            .demosaic(DemosaicChoice::Bilinear)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT33_DUAL),
        "4K60 уровни Cell2x2 + слитый Bilinear + LUT 33³ (без шумодава)",
    ),
    row(
        "v4k_sp_chalf_ha_fused_lut65",
        CELLS
            .spatial(BenchStageId("sp_chalf"))
            .demosaic(DemosaicChoice::HamiltonAdams)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT65_DUAL),
        "4K60 уровни Cell2x2 + ChromaOnlyHalfRes + слитый HA + LUT 65³",
    ),
    row(
        "v4k_sp_bil_ha_fused_lut65",
        CELLS
            .spatial(BenchStageId("sp_bil"))
            .demosaic(DemosaicChoice::HamiltonAdams)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT65_DUAL),
        "4K60 уровни Cell2x2 + Bilateral + слитый HA + LUT 65³",
    ),
    row(
        "v12m_ref",
        PRODUCT.frame_size(HeadroomFrameSize::Viewfinder12Mp),
        "12 Мп эталон: Menon 8 проходов + поотсчётные уровни + точный выход",
    ),
    row(
        "v12m_cells_ha_fused_lut65",
        CELLS
            .frame_size(HeadroomFrameSize::Viewfinder12Mp)
            .demosaic(DemosaicChoice::HamiltonAdams)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT65_DUAL),
        "12 Мп уровни Cell2x2 + слитый HA + LUT 65³ (без шумодава)",
    ),
    row(
        "v12m_sp_chalf_ha_fused_lut65",
        CELLS
            .frame_size(HeadroomFrameSize::Viewfinder12Mp)
            .spatial(BenchStageId("sp_chalf"))
            .demosaic(DemosaicChoice::HamiltonAdams)
            .coupling(CouplingChoice::FusedDirect)
            .color_tail(LUT65_DUAL),
        "12 Мп уровни Cell2x2 + ChromaOnlyHalfRes + слитый HA + LUT 65³",
    ),
];
