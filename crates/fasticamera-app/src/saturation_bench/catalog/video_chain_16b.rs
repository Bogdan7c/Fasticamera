//! Группа работ `video_chain_16b` (сессия `16b`): единый видео-конвейер
//! `VideoCrop → FusedDenoiser / ViewfinderFrontPass → VideoFastIsp (HA 5×5 + DualLut65)` в `4K60`, `4K30` и `1080p`.

use super::*;

const fn video_chain_row(
    name: &'static str,
    grid: VideoChainBenchGrid,
    stab_margin_cells: (u32, u32),
    denoise: VideoChainBenchDenoise,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::VideoChain16b {
            grid,
            stab_margin_cells,
            denoise,
            tone_base: VideoChainBenchToneBase::Agx,
            color_mode: VideoChainBenchColorMode::DualLut65,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::VideoChain16b,
        summary,
    }
}

/// Строки группы `video_chain_16b` в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    video_chain_row(
        "vc16b_4k_isp_only",
        VideoChainBenchGrid::Uhd4k,
        (0, 0),
        VideoChainBenchDenoise::Off,
        "4K видео-ISP 16b без шумодава (FrontPass + HA + DualLut65, без запаса стаб.)",
    ),
    video_chain_row(
        "vc16b_4k_isp_stab",
        VideoChainBenchGrid::Uhd4k,
        (32, 18),
        VideoChainBenchDenoise::Off,
        "4K видео-ISP 16b без шумодава + запас стабилизации 32×18 ячеек",
    ),
    video_chain_row(
        "vc16b_4k60_full",
        VideoChainBenchGrid::Uhd4k,
        (32, 18),
        VideoChainBenchDenoise::Active {
            spatial: FusedSpatialBenchMode::Off,
            align: BenchInlineAlignment::On,
        },
        "4K60 полный конвейер 16b: Temporal-only CR5 + InlineAlign + VideoFastIsp",
    ),
    video_chain_row(
        "vc16b_4k30_full",
        VideoChainBenchGrid::Uhd4k,
        (32, 18),
        VideoChainBenchDenoise::Active {
            spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
            align: BenchInlineAlignment::On,
        },
        "4K30 полный конвейер 16b: Chroma 3×3 CR5 + InlineAlign + VideoFastIsp",
    ),
    video_chain_row(
        "vc16b_1080p_full",
        VideoChainBenchGrid::Fhd1080p,
        (0, 0),
        VideoChainBenchDenoise::Active {
            spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
            align: BenchInlineAlignment::On,
        },
        "1080p полный конвейер 16b: AreaBox + Chroma 3×3 CR5 + InlineAlign + VideoFastIsp",
    ),
    video_chain_row(
        "vc16b_4k_isp_only_again",
        VideoChainBenchGrid::Uhd4k,
        (0, 0),
        VideoChainBenchDenoise::Off,
        "Повтор 4K видео-ISP 16b в конце группы (проверка теплового дрейфа и BitExact)",
    ),
];
