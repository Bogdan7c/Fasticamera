//! Группа работ `video_stab_07` (сессия `07`): GPU-варп стабилизации `WarpGrid`
//! внутри слитого прохода [`isp_vulkan::video::VideoFastIsp`] (`4K60`, `Horizon Leveling`, `1080p60 360° Lock`).

use super::*;

const fn video_stab_row(
    name: &'static str,
    grid: VideoChainBenchGrid,
    denoise: VideoChainBenchDenoise,
    warp: VideoChainBenchWarp,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::VideoStab07 {
            grid,
            denoise,
            tone_base: VideoChainBenchToneBase::Agx,
            color_mode: VideoChainBenchColorMode::DualLut65,
            warp,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::VideoStab07,
        summary,
    }
}

/// Строки группы `video_stab_07` в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    video_stab_row(
        "vs07_4k_isp_only",
        VideoChainBenchGrid::Uhd4k,
        VideoChainBenchDenoise::Off,
        VideoChainBenchWarp::Off,
        "4K видео-ISP 16b без варпа и без шумодава (эталон цены WarpGrid)",
    ),
    video_stab_row(
        "vs07_4k_isp_warp",
        VideoChainBenchGrid::Uhd4k,
        VideoChainBenchDenoise::Off,
        VideoChainBenchWarp::Action,
        "4K видео-ISP 16b + сетка WarpGrid 33×19 (чистая цена GPU-варпа в мс)",
    ),
    video_stab_row(
        "vs07_4k60_full_warp_action",
        VideoChainBenchGrid::Uhd4k,
        VideoChainBenchDenoise::Active {
            spatial: FusedSpatialBenchMode::Off,
            align: BenchInlineAlignment::On,
        },
        VideoChainBenchWarp::Action,
        "4K60 полный конвейер + Action WarpGrid (Temporal-only CR5 + InlineAlign + VideoFastIsp)",
    ),
    video_stab_row(
        "vs07_4k60_full_warp_horizon",
        VideoChainBenchGrid::Uhd4k,
        VideoChainBenchDenoise::Active {
            spatial: FusedSpatialBenchMode::Off,
            align: BenchInlineAlignment::On,
        },
        VideoChainBenchWarp::Horizon4kLeveling,
        "4K60 полный конвейер + Horizon Leveling FixedScale 1.32× ±31° (решение 2B)",
    ),
    video_stab_row(
        "vs07_1080p60_full_horizon360",
        VideoChainBenchGrid::Fhd1080p,
        VideoChainBenchDenoise::Active {
            spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
            align: BenchInlineAlignment::On,
        },
        VideoChainBenchWarp::Horizon1080p360Lock,
        "1080p60 4:3 + 360° Horizon Lock WarpGrid (изотропный AreaBox + Chroma 3×3 + VideoFastIsp)",
    ),
    video_stab_row(
        "vs07_4k_isp_only_again",
        VideoChainBenchGrid::Uhd4k,
        VideoChainBenchDenoise::Off,
        VideoChainBenchWarp::Off,
        "Повтор 4K видео-ISP без варпа в конце группы (проверка теплового дрейфа и BitExact)",
    ),
];
