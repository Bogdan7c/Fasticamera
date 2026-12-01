//! Работы групп `temporal_vf` и `temporal_video` (план `denoise`, сессия 05, пакет G2): цена кандидатов временного
//! слоя на кадре видоискателя (4096×3072, передний проход → кандидат → видоискатель из плоскости) и на кадре видео
//! (4096×2304, цепочка V4 с кандидатом в шве).
//!
//! # Порядок строк — «основа → новое → основа» в одном прогоне
//! Эталон — тот же путь на ТОЙ ЖЕ серии кадров без стадии (`NoStageOnSequence`): кадры, сброс и K кадров отпечатка
//! как у кандидатов, разница цены — цена кандидата. Эталон идёт первым и последним (своё имя у второго: повтор имени
//! запрещён, `DuplicateWorkload`); цены сравниваются только при таком чередовании (DVFS, `saturation_bench.md`).
//!
//! # Имена стадий
//! `nc`/`cl` × `16`/`32` × `n`/`b`/`c` — см. `temporal_stage::recipe` (тест каталога проверяет, что каждое имя
//! стадии там есть). Имена строк короткие: восемь кандидатов, эталоны, память и паритет каждой строки обязаны влезть в
//! одну строку результата (`TooManyForOneResultLine`).
//!
//! # Пары
//! Кандидат против эталона отличается ПО ЗАМЫСЛУ (шум убран), поэтому пар «кандидат → эталон» нет: ворота
//! «≤ 1 разряда» к ним неприменимы, а различие видно по отпечатку. Двойник эталона видоискателя (`tvf_ref2 → tvf_ref`)
//! стоит в `compare_pairs::PAIRS` и обязан совпасть бит в бит. У V4 картинки для пар нет (`picture_source`), его двойник
//! сравнивается по частям отпечатка (`output`).

use super::*;

/// Строка группы видоискателя.
const fn viewfinder_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::PlaneViewfinder { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::TemporalViewfinder,
        summary,
    }
}

/// Строка группы видео.
const fn video_row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::HeadroomV4WithStage { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::TemporalVideo,
        summary,
    }
}

/// Стадия-кандидат по имени рецепта.
const fn candidate(id: &'static str) -> StageChoice {
    StageChoice::Candidate { id: BenchStageId(id) }
}

/// Строки группы `temporal_vf` в порядке прогона.
pub(super) const VIEWFINDER_ENTRIES: &[CatalogEntry] = &[
    viewfinder_row(
        "tvf_ref",
        StageChoice::NoStageOnSequence,
        "видоискатель через плоскость на серии без стадии (эталон цены кандидатов, первый)",
    ),
    viewfinder_row(
        "tvf_nc16n",
        candidate("nc16n"),
        "кандидат 1 (модель шума), память f16, ближайший",
    ),
    viewfinder_row(
        "tvf_nc16b",
        candidate("nc16b"),
        "кандидат 1 (модель шума), память f16, билинейная",
    ),
    viewfinder_row(
        "tvf_nc16c",
        candidate("nc16c"),
        "кандидат 1 (модель шума), память f16, Catmull–Rom",
    ),
    viewfinder_row(
        "tvf_nc32b",
        candidate("nc32b"),
        "кандидат 1 (модель шума), память f32, билинейная",
    ),
    viewfinder_row(
        "tvf_cl16n",
        candidate("cl16n"),
        "кандидат 2 (зажим), память f16, ближайший",
    ),
    viewfinder_row(
        "tvf_cl16b",
        candidate("cl16b"),
        "кандидат 2 (зажим), память f16, билинейная",
    ),
    viewfinder_row(
        "tvf_cl16c",
        candidate("cl16c"),
        "кандидат 2 (зажим), память f16, Catmull–Rom",
    ),
    viewfinder_row(
        "tvf_cl32b",
        candidate("cl32b"),
        "кандидат 2 (зажим), память f32, билинейная",
    ),
    viewfinder_row(
        "tvf_ref2",
        StageChoice::NoStageOnSequence,
        "снова эталон без стадии (вторая основа чередования, двойник первой)",
    ),
];

/// Строки группы `temporal_video` в порядке прогона.
pub(super) const VIDEO_ENTRIES: &[CatalogEntry] = &[
    video_row(
        "tvid_ref",
        StageChoice::NoStageOnSequence,
        "цепочка V4 на серии без стадии (эталон цены кандидатов, первый)",
    ),
    video_row(
        "tvid_nc16n",
        candidate("nc16n"),
        "V4 + кандидат 1, память f16, ближайший",
    ),
    video_row(
        "tvid_nc16b",
        candidate("nc16b"),
        "V4 + кандидат 1, память f16, билинейная",
    ),
    video_row(
        "tvid_nc16c",
        candidate("nc16c"),
        "V4 + кандидат 1, память f16, Catmull–Rom",
    ),
    video_row(
        "tvid_nc32b",
        candidate("nc32b"),
        "V4 + кандидат 1, память f32, билинейная",
    ),
    video_row(
        "tvid_cl16n",
        candidate("cl16n"),
        "V4 + кандидат 2, память f16, ближайший",
    ),
    video_row(
        "tvid_cl16b",
        candidate("cl16b"),
        "V4 + кандидат 2, память f16, билинейная",
    ),
    video_row(
        "tvid_cl16c",
        candidate("cl16c"),
        "V4 + кандидат 2, память f16, Catmull–Rom",
    ),
    video_row(
        "tvid_cl32b",
        candidate("cl32b"),
        "V4 + кандидат 2, память f32, билинейная",
    ),
    video_row(
        "tvid_ref2",
        StageChoice::NoStageOnSequence,
        "снова V4 без стадии (вторая основа чередования, двойник первой)",
    ),
];
