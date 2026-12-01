//! Работы групп `temporal_anchored_vf` и `temporal_anchored_video` (план `denoise`, сессия 05c):
//! цена и паритет опорной памяти (`MemoryForm::Anchored`: полуразрешённый `RGBA16F` в DN 0…1024 +
//! 1-байтовый `R8_UINT` счёт + аппаратный TMU `CR5`/`Bilinear`/`Nearest` + 3×3 окно) в чередовании
//! с эталоном без стадии и прежним кандидатом сессии 05 (`nc16c`) в одном прогоне (DVFS).
//!
//! Опыты абляции:
//! * `anc_np` (`AnchorNoPatch3x3`, `CostOnly`) — цена 3×3 проверки в `shared`-памяти;
//! * `anc_u` (`AnchorUpdateOnly`, `CostOnly`) — только ядро `update` (без `pack` и без `output`),
//!   показывает запас будущего слитого пути сессий 07/08, где передний проход сразу пишет `current_dn`,
//!   а дебайер читает `memory_anchor` напрямую.

use super::*;

const fn vf_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::PlaneViewfinder { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::TemporalAnchoredViewfinder,
        summary,
    }
}

const fn video_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4WithStage { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::TemporalAnchoredVideo,
        summary,
    }
}

const fn candidate(id: &'static str) -> StageChoice {
    StageChoice::Candidate { id: BenchStageId(id) }
}

const fn cost_only(id: &'static str) -> StageChoice {
    StageChoice::CostOnly { id: BenchStageId(id) }
}

/// Строки группы `temporal_anchored_vf` (видоискатель 4096×3072) в порядке прогона.
pub(super) const VIEWFINDER_ENTRIES: &[CatalogEntry] = &[
    vf_row(
        "tav_ref",
        StageChoice::NoStageOnSequence,
        "видоискатель через плоскость на серии без стадии (эталон чередования, первый)",
    ),
    vf_row(
        "tav_old_c",
        candidate("nc16c"),
        "прежняя память сессии 05 (FrameFollowing, f16, Catmull–Rom) для честного A/B",
    ),
    vf_row(
        "tav_anc_n",
        candidate("anc_n"),
        "опорная память 05c (RGBA16F + R8_UINT), ближайший",
    ),
    vf_row(
        "tav_anc_b",
        candidate("anc_b"),
        "опорная память 05c (RGBA16F + R8_UINT), билинейная TMU",
    ),
    vf_row(
        "tav_anc_c",
        candidate("anc_c"),
        "опорная память 05c (RGBA16F + R8_UINT), 5-точечный Catmull–Rom TMU",
    ),
    vf_row(
        "tav_anc_np",
        cost_only("anc_np"),
        "опорная память 05c без 3×3 окна (цена проверки 3×3)",
    ),
    vf_row(
        "tav_anc_u",
        cost_only("anc_u"),
        "опорная память 05c только ядро update без pack/output (запас слитого пути 07/08)",
    ),
    vf_row(
        "tav_ref2",
        StageChoice::NoStageOnSequence,
        "снова эталон без стадии (вторая основа чередования, двойник первой)",
    ),
];

/// Строки группы `temporal_anchored_video` (4K60 V4 4096×2304) в порядке прогона.
pub(super) const VIDEO_ENTRIES: &[CatalogEntry] = &[
    video_row(
        "tad_ref",
        StageChoice::NoStageOnSequence,
        "V4 на серии без стадии (эталон чередования, первый)",
    ),
    video_row(
        "tad_old_c",
        candidate("nc16c"),
        "V4 + прежняя память сессии 05 (FrameFollowing, f16, Catmull–Rom) для честного A/B",
    ),
    video_row(
        "tad_anc_n",
        candidate("anc_n"),
        "V4 + опорная память 05c (RGBA16F + R8_UINT), ближайший",
    ),
    video_row(
        "tad_anc_b",
        candidate("anc_b"),
        "V4 + опорная память 05c (RGBA16F + R8_UINT), билинейная TMU",
    ),
    video_row(
        "tad_anc_c",
        candidate("anc_c"),
        "V4 + опорная память 05c (RGBA16F + R8_UINT), 5-точечный Catmull–Rom TMU",
    ),
    video_row(
        "tad_anc_np",
        cost_only("anc_np"),
        "V4 + опорная память 05c без 3×3 окна (цена проверки 3×3)",
    ),
    video_row(
        "tad_anc_u",
        cost_only("anc_u"),
        "V4 + опорная память 05c только ядро update без pack/output (запас слитого пути 07/08)",
    ),
    video_row(
        "tad_ref2",
        StageChoice::NoStageOnSequence,
        "снова V4 без стадии (вторая основа чередования, двойник первой)",
    ),
];
