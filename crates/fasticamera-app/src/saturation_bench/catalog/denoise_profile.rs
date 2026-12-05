//! Группа работ `denoise_profile` (сессия `10a`): детальное постадийное профилирование
//! каждого прохода живого шумодава (`1a`, `1b`, `apyr`, `adwn`, `ahst`, `alk`, `aslv`, `p2`, `p3a`, `p3b`, `isp`)
//! и памяти GPU на экранной сетке `1440×1080` (`AreaBox`).

use super::*;

/// Включён ли проход поиска и исправления редких горячих/холодных пикселей (`1b`/`1c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchHotPixels {
    Enabled,
    Disabled,
}

/// Включено ли встроенное GPU-совмещение (`InlineAlignmentSession`) между Проходом 1 и Проходом 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchInlineAlignment {
    Off,
    On,
}

/// Выходная сетка работы `DenoiseProfile`: экран видоискателя `1440×1080` или видеопотоки `1080p` / `4K`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseProfileGrid {
    Screen1440x1080,
    Video1080p,
    Video4k,
}

/// Режим работы профилирования `denoise_profile` и `denoise_video_modes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "profile_mode", rename_all = "snake_case")]
pub enum DenoiseProfileVariant {
    SplitCellOnly,
    Fused {
        grid: DenoiseProfileGrid,
        spatial: FusedSpatialBenchMode,
        align: BenchInlineAlignment,
        hot_pixels: BenchHotPixels,
    },
}

const fn fused_profile_row(
    name: &'static str,
    spatial: FusedSpatialBenchMode,
    align: BenchInlineAlignment,
    hot_pixels: BenchHotPixels,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::DenoiseProfile {
            variant: DenoiseProfileVariant::Fused {
                grid: DenoiseProfileGrid::Screen1440x1080,
                spatial,
                align,
                hot_pixels,
            },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseProfile,
        summary,
    }
}

/// Строки группы `denoise_profile` в порядке A/B/A прогона (`1440×1080` `AreaBox` превью).
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "dp_split",
        kind: WorkloadKind::DenoiseProfile {
            variant: DenoiseProfileVariant::SplitCellOnly,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseProfile,
        summary: "1080×1440 AreaBox превью без шумодава (основа A1 для denoise_profile)",
    },
    fused_profile_row(
        "dp_off_noalign",
        FusedSpatialBenchMode::Off,
        BenchInlineAlignment::Off,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, Spatial Off, Align Off",
    ),
    fused_profile_row(
        "dp_chalf_noalign",
        FusedSpatialBenchMode::ChromaOnlyHalfRes,
        BenchInlineAlignment::Off,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, ChromaOnlyHalfRes, Align Off",
    ),
    fused_profile_row(
        "dp_bil_noalign",
        FusedSpatialBenchMode::Bilateral5x5,
        BenchInlineAlignment::Off,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, Bilateral 5×5, Align Off",
    ),
    fused_profile_row(
        "dp_off_align",
        FusedSpatialBenchMode::Off,
        BenchInlineAlignment::On,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, Spatial Off, InlineAlign On",
    ),
    fused_profile_row(
        "dp_chalf3_align",
        FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
        BenchInlineAlignment::On,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, ChromaOnlyHalfRes 3×3, InlineAlign On",
    ),
    fused_profile_row(
        "dp_bil3_align",
        FusedSpatialBenchMode::Bilateral3x3,
        BenchInlineAlignment::On,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, Bilateral 3×3, InlineAlign On",
    ),
    fused_profile_row(
        "dp_chalf_align",
        FusedSpatialBenchMode::ChromaOnlyHalfRes,
        BenchInlineAlignment::On,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, ChromaOnlyHalfRes, InlineAlign On",
    ),
    fused_profile_row(
        "dp_bil_align",
        FusedSpatialBenchMode::Bilateral5x5,
        BenchInlineAlignment::On,
        BenchHotPixels::Enabled,
        "1080×1440 FusedDenoiser: Hot On, CR5, Bilateral 5×5, InlineAlign On",
    ),
    fused_profile_row(
        "dp_bil_nohot",
        FusedSpatialBenchMode::Bilateral5x5,
        BenchInlineAlignment::Off,
        BenchHotPixels::Disabled,
        "1080×1440 FusedDenoiser: Hot Off, CR5, Bilateral 5×5, Align Off",
    ),
    CatalogEntry {
        name: "dp_split2",
        kind: WorkloadKind::DenoiseProfile {
            variant: DenoiseProfileVariant::SplitCellOnly,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseProfile,
        summary: "1080×1440 AreaBox превью без шумодава (двойник основы A2 для denoise_profile)",
    },
];
