//! Работы группы `color_lut_video`: цена и точность 3D-LUT цветового хвоста (`LogShaperLut`) на 4K60 (`4096×2304`).
//!
//! Замер ведётся на `HamiltonAdams` и `HalfResGuided` (чтобы время Menon не заслоняло выход) и на сцене-пробнике
//! (`BenchScene::Probe`), проверяющей яркие блики и край охвата.

use super::*;
use crate::saturation_bench::headroom_tuning::{
    ColorTailChoice, CouplingChoice, DemosaicChoice, HeadroomExperiment, LutSizeChoice, LutWhiteChoice,
};

const HA: HeadroomExperiment = HeadroomExperiment::PRODUCT.demosaic(DemosaicChoice::HamiltonAdams);
const HRC: HeadroomExperiment = HeadroomExperiment::PRODUCT.demosaic(DemosaicChoice::HalfResGuided);

const fn lut(size: LutSizeChoice, white: LutWhiteChoice) -> ColorTailChoice {
    ColorTailChoice::LogShaperLut { size, white }
}

const fn row(name: &'static str, experiment: HeadroomExperiment, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4Tuned(experiment),
        scene: BenchScene::Probe,
        group: WorkloadGroup::ColorLutVideo,
        summary,
    }
}

/// Строки группы `color_lut_video` в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    row("cl_exact_ha", HA, "4K60 пробник HA + точный цветовой хвост (эталон)"),
    row(
        "cl_lut33_1_ha",
        HA.color_tail(lut(LutSizeChoice::Grid33, LutWhiteChoice::SingleCenter)),
        "4K60 HA + 3D-LUT 33³ (общий белый центра)",
    ),
    row(
        "cl_lut65_1_ha",
        HA.color_tail(lut(LutSizeChoice::Grid65, LutWhiteChoice::SingleCenter)),
        "4K60 HA + 3D-LUT 65³ (общий белый центра)",
    ),
    row(
        "cl_lut33_2_ha",
        HA.color_tail(lut(LutSizeChoice::Grid33, LutWhiteChoice::DualCenterCorner)),
        "4K60 HA + 3D-LUT 33³ (два угла виньетирования)",
    ),
    row(
        "cl_lut65_2_ha",
        HA.color_tail(lut(LutSizeChoice::Grid65, LutWhiteChoice::DualCenterCorner)),
        "4K60 HA + 3D-LUT 65³ (два угла виньетирования)",
    ),
    row(
        "cl_lut33_2_ha_fused",
        HA.coupling(CouplingChoice::FusedDirect)
            .color_tail(lut(LutSizeChoice::Grid33, LutWhiteChoice::DualCenterCorner)),
        "4K60 слитый HA + 3D-LUT 33³ (два угла)",
    ),
    row(
        "cl_lut65_2_ha_fused",
        HA.coupling(CouplingChoice::FusedDirect)
            .color_tail(lut(LutSizeChoice::Grid65, LutWhiteChoice::DualCenterCorner)),
        "4K60 слитый HA + 3D-LUT 65³ (два угла)",
    ),
    row(
        "cl_exact_hrc",
        HRC,
        "4K60 пробник HalfResGuided + точный цветовой хвост (эталон)",
    ),
    row(
        "cl_lut65_2_hrc_fused",
        HRC.coupling(CouplingChoice::FusedDirect)
            .color_tail(lut(LutSizeChoice::Grid65, LutWhiteChoice::DualCenterCorner)),
        "4K60 слитый HalfResGuided + 3D-LUT 65³ (два угла)",
    ),
];
