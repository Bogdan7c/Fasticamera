//! Эталон CPU для плиток статистики автоматики: те же плитки сцены стенда, что видит рендер, посчитаны моделью
//! `isp_model` (виньетирования нет, одна ячейка 2×2 на плитку). Нужен тестам журнала («чёрного ящика»): плитки
//! `ae_tiles` в журнале и в ответе инструмента `zones` обязаны равняться этому эталону.

use isp_model::cfa::BayerPattern;
use isp_model::image::RawMosaic;
use isp_model::lens_shading::{LensShadingSampling, LensShadingSkipReason, LensShadingStep, apply_lens_shading_with};
use isp_model::levels::{NormalizationLevels, normalize_levels};
use isp_model::statistics::{AwbStatistics, AwbStatisticsInput, AwbStatisticsSettings, compute_awb_statistics};

use super::{SceneLayout, TILE_COUNT};
use crate::awb_support::{BLACK_LEVEL, FRAME_SIZE, WHITE_LEVEL, mosaic_from_tiles};

/// Эталон CPU: статистика по тем же плиткам сцены (`AeRig::scene_tiles`).
pub fn cpu_reference(tiles: &[[f64; 3]]) -> AwbStatistics {
    let raw = RawMosaic::new(FRAME_SIZE, BayerPattern::BGGR, mosaic_from_tiles(tiles)).expect("мозаика");
    let levels = NormalizationLevels::new([BLACK_LEVEL as f32; 4], WHITE_LEVEL as f32).expect("уровни");
    let normalized = normalize_levels(&raw, &levels);
    let (corrected, _) = apply_lens_shading_with(
        &normalized,
        &LensShadingStep::Skip(LensShadingSkipReason::DisabledByControl),
        LensShadingSampling::PerCellCentre,
    );
    let input = AwbStatisticsInput::new(&normalized, &corrected).expect("вход статистики");
    compute_awb_statistics(input, &AwbStatisticsSettings::default()).expect("статистика")
}

/// Отражение плитки: разное у каждой, но без пересвета на любой экспозиции, до которой дойдёт AE.
pub fn varied_layout() -> SceneLayout {
    SceneLayout::PerTile(
        (0..TILE_COUNT)
            .map(|index| 0.25 + 0.7 * ((index * 37) % 101) as f64 / 100.0)
            .collect(),
    )
}
