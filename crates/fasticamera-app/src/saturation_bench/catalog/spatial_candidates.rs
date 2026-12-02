//! Строки одиночных стадий сессии 06 на стенде насыщения: `spatial_vf` (12 Мп видоискатель)
//! и `spatial_video` (4K60 V4). Включают коррекцию горячих пикселей (`hot_px`) и три пространственных
//! кандидата (`sp_wav`, `sp_lc`, `sp_bil`) в чередовании между эталонами серии без стадии.

use super::*;

const fn vf_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::PlaneViewfinder { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::SpatialViewfinder,
        summary,
    }
}

const fn video_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4WithStage { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::SpatialVideo,
        summary,
    }
}

const fn candidate(id: &'static str) -> StageChoice {
    StageChoice::Candidate { id: BenchStageId(id) }
}

/// Одиночная цена и паритет стадий сессии 06 на видоискателе 4096×3072.
pub(super) const VIEWFINDER_ENTRIES: &[CatalogEntry] = &[
    vf_row(
        "sv_ref",
        StageChoice::NoStageOnSequence,
        "видоискатель через плоскость на серии без стадии (эталон, первый)",
    ),
    vf_row(
        "sv_hot",
        candidate("hot_px"),
        "коррекция горячих/холодных/статических пикселей (ReadNeighbours)",
    ),
    vf_row(
        "sv_wav",
        candidate("sp_wav"),
        "пространственный кандидат 1: 3-уровневый a trous wavelet",
    ),
    vf_row(
        "sv_lc",
        candidate("sp_lc"),
        "пространственный кандидат 2: Luma/Chroma (цвет на 1/4 разрешения)",
    ),
    vf_row(
        "sv_bil",
        candidate("sp_bil"),
        "пространственный кандидат 3: bilateral 5x5 в shared-памяти (0 МБ)",
    ),
    vf_row(
        "sv_ref2",
        StageChoice::NoStageOnSequence,
        "видоискатель через плоскость на серии без стадии (второй эталон чередования)",
    ),
];

/// Одиночная цена и паритет стадий сессии 06 на видео 4K60 V4 4096×2304.
pub(super) const VIDEO_ENTRIES: &[CatalogEntry] = &[
    video_row(
        "sd_ref",
        StageChoice::NoStageOnSequence,
        "стенд V4 4K60 на серии без стадии (эталон, первый)",
    ),
    video_row(
        "sd_hot",
        candidate("hot_px"),
        "стенд V4 4K60 + коррекция горячих пикселей",
    ),
    video_row(
        "sd_wav",
        candidate("sp_wav"),
        "стенд V4 4K60 + пространственный wavelet a trous",
    ),
    video_row(
        "sd_lc",
        candidate("sp_lc"),
        "стенд V4 4K60 + пространственный Luma/Chroma",
    ),
    video_row(
        "sd_bil",
        candidate("sp_bil"),
        "стенд V4 4K60 + пространственный bilateral 5x5",
    ),
    video_row(
        "sd_ref2",
        StageChoice::NoStageOnSequence,
        "стенд V4 4K60 на серии без стадии (второй эталон чередования)",
    ),
];
