//! Группа работ `denoise_video_modes` (сессия `10b`, решение A3): пошаговый бюджет `FusedDenoiser` +
//! `InlineAlignmentSession` (со скользящим ключевым кадром) для видеопотоков `1080p` (960×540 ячеек) и
//! `4K` (2048×1152 ячеек 16:9) в разных пространственных режимах.

use super::*;

const fn video_mode_row(
    name: &'static str,
    grid: DenoiseProfileGrid,
    spatial: FusedSpatialBenchMode,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::DenoiseProfile {
            variant: DenoiseProfileVariant::Fused {
                grid,
                spatial,
                align: BenchInlineAlignment::On,
                hot_pixels: BenchHotPixels::Enabled,
            },
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseVideoModes,
        summary,
    }
}

/// Строки группы `denoise_video_modes` для оценки бюджета `1080p30/60` и `4K30/60` на Adreno 740.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    video_mode_row(
        "dvm_1080p_off_align",
        DenoiseProfileGrid::Video1080p,
        FusedSpatialBenchMode::Off,
        "1080p 16:9 FusedDenoiser: Hot On, CR5, Spatial Off (Temporal-only), InlineAlign On",
    ),
    video_mode_row(
        "dvm_1080p_chalf3_align",
        DenoiseProfileGrid::Video1080p,
        FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
        "1080p 16:9 FusedDenoiser: Hot On, CR5, Smart Chroma 3×3, InlineAlign On",
    ),
    video_mode_row(
        "dvm_1080p_bil3_align",
        DenoiseProfileGrid::Video1080p,
        FusedSpatialBenchMode::Bilateral3x3,
        "1080p 16:9 FusedDenoiser: Hot On, CR5, Bilateral 3×3, InlineAlign On",
    ),
    video_mode_row(
        "dvm_1080p_bil5_align",
        DenoiseProfileGrid::Video1080p,
        FusedSpatialBenchMode::Bilateral5x5,
        "1080p 16:9 FusedDenoiser: Hot On, CR5, Bilateral 5×5, InlineAlign On",
    ),
    video_mode_row(
        "dvm_4k_off_align",
        DenoiseProfileGrid::Video4k,
        FusedSpatialBenchMode::Off,
        "4K 16:9 FusedDenoiser: Hot On, CR5, Spatial Off (Temporal-only), InlineAlign On",
    ),
    video_mode_row(
        "dvm_4k_chalf3_align",
        DenoiseProfileGrid::Video4k,
        FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
        "4K 16:9 FusedDenoiser: Hot On, CR5, Smart Chroma 3×3, InlineAlign On",
    ),
    video_mode_row(
        "dvm_4k_bil3_align",
        DenoiseProfileGrid::Video4k,
        FusedSpatialBenchMode::Bilateral3x3,
        "4K 16:9 FusedDenoiser: Hot On, CR5, Bilateral 3×3, InlineAlign On",
    ),
    video_mode_row(
        "dvm_4k_bil5_align",
        DenoiseProfileGrid::Video4k,
        FusedSpatialBenchMode::Bilateral5x5,
        "4K 16:9 FusedDenoiser: Hot On, CR5, Bilateral 5×5, InlineAlign On",
    ),
];
