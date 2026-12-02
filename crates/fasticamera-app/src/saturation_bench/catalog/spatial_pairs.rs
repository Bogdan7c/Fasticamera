//! Работы полных связок `Hot pixels + Temporal Anchored CR5 + Spatial` на стенде насыщения:
//! `spatial_pair_vf` (видоискатель 4096×3072) и `spatial_pair_video` (4K60 V4 4096×2304).
//!
//! Базовая отметка `pv_anc`/`pd_anc` («только Anchored CR5») идёт в том же прогоне ради честного
//! сравнения без смены частоты/нагрева (DVFS); одиночные компоненты уже проверены на паритет в
//! `spatial_vf`/`temporal_anchored_vf`, поэтому связки помечены `CostOnly`.

use super::*;

const fn vf_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::PlaneViewfinder { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::SpatialPairViewfinder,
        summary,
    }
}

const fn video_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4WithStage { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::SpatialPairVideo,
        summary,
    }
}

const fn candidate(id: &'static str) -> StageChoice {
    StageChoice::Candidate { id: BenchStageId(id) }
}

const fn cost_only(id: &'static str) -> StageChoice {
    StageChoice::CostOnly { id: BenchStageId(id) }
}

/// Полные связки на видоискателе 4096×3072.
pub(super) const VIEWFINDER_ENTRIES: &[CatalogEntry] = &[
    vf_row(
        "pv_ref",
        StageChoice::NoStageOnSequence,
        "видоискатель через плоскость на серии без стадии (эталон, первый)",
    ),
    vf_row(
        "pv_anc",
        candidate("anc_c"),
        "только временной слой Anchored CR5 (база внутри прогона пары)",
    ),
    vf_row(
        "pv_wav",
        cost_only("pr_wav"),
        "связка HotPixels + Anchored CR5 + Spatial Wavelet",
    ),
    vf_row(
        "pv_lc",
        cost_only("pr_lc"),
        "связка HotPixels + Anchored CR5 + Spatial Luma/Chroma",
    ),
    vf_row(
        "pv_bil",
        cost_only("pr_bil"),
        "связка HotPixels + Anchored CR5 + Spatial Bilateral",
    ),
    vf_row(
        "pv_ref2",
        StageChoice::NoStageOnSequence,
        "видоискатель через плоскость на серии без стадии (второй эталон чередования)",
    ),
];

/// Полные связки на 4K60 V4 4096×2304.
pub(super) const VIDEO_ENTRIES: &[CatalogEntry] = &[
    video_row(
        "pd_ref",
        StageChoice::NoStageOnSequence,
        "стенд V4 4K60 на серии без стадии (эталон, первый)",
    ),
    video_row(
        "pd_anc",
        candidate("anc_c"),
        "стенд V4 4K60 + только временной слой Anchored CR5",
    ),
    video_row(
        "pd_wav",
        cost_only("pr_wav"),
        "стенд V4 4K60 + HotPixels + Anchored CR5 + Spatial Wavelet",
    ),
    video_row(
        "pd_lc",
        cost_only("pr_lc"),
        "стенд V4 4K60 + HotPixels + Anchored CR5 + Spatial Luma/Chroma",
    ),
    video_row(
        "pd_bil",
        cost_only("pr_bil"),
        "стенд V4 4K60 + HotPixels + Anchored CR5 + Spatial Bilateral",
    ),
    video_row(
        "pd_ref2",
        StageChoice::NoStageOnSequence,
        "стенд V4 4K60 на серии без стадии (второй эталон чередования)",
    ),
];
