//! Рецепты кандидатов временного слоя на стенде: имя стадии каталога ([`BenchStageId`]) → вариант × точность памяти ×
//! способ выборки истории. Таблица — данные без GPU: каталог проверяется тестом, что каждое его имя стадии здесь есть.
//!
//! # Имена (бюджет строки результата!)
//! `<кандидат><точность><выборка>`: `nc` — кандидат 1 «проверка по модели шума», `cl` — кандидат 2 «зажим к
//! окрестности»; `16`/`32` — `f16`/`f32` памяти; `n` — ближайший, `b` — билинейная, `c` — Catmull–Rom. Пример: `nc16b`.
//!
//! # Ручки
//! Ручки кандидатов — умолчания `denoise-model` (их настраивает владелец ПОСЛЕ ворот цены, DN2/DN7): цена кандидата
//! от значений ручек не зависит (те же проходы и чтения), а отпечаток — да, поэтому значения одни на все строки.

use denoise_model::{
    AccumulationLimit, AlignmentTolerance, ClampParams, HistorySampler, MemoryForm, NoiseCheckParams, SaturationLevel,
    TemporalParams, TemporalVariant,
};
use denoise_vulkan::HistoryPrecision;
use denoise_vulkan::ablation::TemporalAblation;

use crate::saturation_bench::bench_stage::{BenchStageError, BenchStageId};

/// Предел накопления строк стенда, кадров: как в паритете `denoise-vulkan` (за 16 кадров отпечатка память серии
/// проходит два круга и упирается в предел только там, где сцена стоит).
const BENCH_ACCUMULATION_LIMIT_FRAMES: f32 = 16.0;

/// Какой кандидат временного слоя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemporalCandidate {
    /// Кандидат 1: накопление с проверкой отличия по модели шума (режим шва «на месте»).
    NoiseCheck,
    /// Кандидат 2: накопление с зажимом памяти к окрестности текущего кадра (режим шва «чтение соседей»).
    NeighbourhoodClamp,
}

/// Как стадия ведёт кадры серии (опыт абляции `temporal_ablation`; у кандидатов — [`FramePlan::AsSequence`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FramePlan {
    /// Факты кадра — как у серии (сдвиг между кадрами, сложение).
    AsSequence,
    /// Совмещение серии подменено «камера неподвижна» (тождество: история — тот же отсчёт памяти, без гомографии).
    IdentityAlignment,
    /// Память сбрасывается перед каждым кадром: каждый кадр — начало памяти (проход restart вместо сложения).
    RestartEveryFrame,
}

/// Рецепт стадии-кандидата: всё, что нужно и слою на GPU, и эталону CPU (оба берут его ОТСЮДА — одно место правды).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TemporalRecipe {
    /// Имя стадии в каталоге.
    pub id: BenchStageId,
    pub candidate: TemporalCandidate,
    pub precision: HistoryPrecision,
    pub sampler: HistorySampler,
    /// Форма памяти (`FrameFollowing` — сессия 05, `Anchored` — опорная память сессии 05c).
    pub memory_form: MemoryForm,
    /// Опыт над шейдерами слоя ([`TemporalAblation::None`] у кандидатов).
    pub ablation: TemporalAblation,
    /// Как вести кадры серии.
    pub frame_plan: FramePlan,
}

impl TemporalRecipe {
    /// Сверять ли слой рецепта с эталоном CPU на устройстве: только если опыт обещает прежний ответ И кадры идут как
    /// в серии (подмена фактов кадра меняет решение учёта и выборку, а паритет строки прогоняет серию как есть, то
    /// есть мерил бы другой путь шейдера, чем цена строки).
    pub fn compares_with_reference(&self) -> bool {
        self.ablation.keeps_results() && self.frame_plan == FramePlan::AsSequence
    }

    /// Вариант слоя с ручками по умолчанию.
    pub fn variant(&self) -> TemporalVariant {
        match self.candidate {
            TemporalCandidate::NoiseCheck => TemporalVariant::NoiseModelCheck(NoiseCheckParams::default()),
            TemporalCandidate::NeighbourhoodClamp => TemporalVariant::NeighbourhoodClamp(ClampParams::default()),
        }
    }

    /// Общие параметры рамки: предел стенда, выборка рецепта, порог насыщения по умолчанию.
    pub fn params(&self) -> Result<TemporalParams, BenchStageError> {
        let limit =
            AccumulationLimit::new(BENCH_ACCUMULATION_LIMIT_FRAMES).map_err(|error| BenchStageError::CreateFailed {
                id: self.id.0,
                reason: error.to_string(),
            })?;
        Ok(TemporalParams {
            limit,
            sampler: self.sampler,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        })
    }
}

/// Короткая запись рецепта для таблицы (форма памяти «за кадром», сессия 05).
const fn recipe(
    id: &'static str,
    candidate: TemporalCandidate,
    precision: HistoryPrecision,
    sampler: HistorySampler,
) -> TemporalRecipe {
    TemporalRecipe {
        id: BenchStageId(id),
        candidate,
        precision,
        sampler,
        memory_form: MemoryForm::FrameFollowing,
        ablation: TemporalAblation::None,
        frame_plan: FramePlan::AsSequence,
    }
}

/// Короткая запись рецепта опорной памяти (сессия 05c: `RGBA16F` + `R8_UINT`, всегда f16 и кандидат 1).
const fn anchored_recipe(id: &'static str, sampler: HistorySampler, ablation: TemporalAblation) -> TemporalRecipe {
    TemporalRecipe {
        id: BenchStageId(id),
        candidate: NoiseCheck,
        precision: F16,
        sampler,
        memory_form: MemoryForm::Anchored,
        ablation,
        frame_plan: FramePlan::AsSequence,
    }
}

/// Запись рецепта опыта абляции.
const fn ablation_recipe(
    id: &'static str,
    candidate: TemporalCandidate,
    sampler: HistorySampler,
    ablation: TemporalAblation,
    frame_plan: FramePlan,
) -> TemporalRecipe {
    TemporalRecipe {
        ablation,
        frame_plan,
        ..recipe(id, candidate, F16, sampler)
    }
}

use HistoryPrecision::{F16, F32};
use HistorySampler::{Bilinear, CatmullRom, Nearest};
use TemporalCandidate::{NeighbourhoodClamp, NoiseCheck};

/// Все кандидаты стенда в порядке строк групп `temporal_vf` и `temporal_video`.
pub const TEMPORAL_RECIPES: [TemporalRecipe; 8] = [
    recipe("nc16n", NoiseCheck, F16, Nearest),
    recipe("nc16b", NoiseCheck, F16, Bilinear),
    recipe("nc16c", NoiseCheck, F16, CatmullRom),
    recipe("nc32b", NoiseCheck, F32, Bilinear),
    recipe("cl16n", NeighbourhoodClamp, F16, Nearest),
    recipe("cl16b", NeighbourhoodClamp, F16, Bilinear),
    recipe("cl16c", NeighbourhoodClamp, F16, CatmullRom),
    recipe("cl32b", NeighbourhoodClamp, F32, Bilinear),
];

/// Все кандидаты опорной памяти (сессия 05c) в порядке строк групп `temporal_anchored_vf` и `temporal_anchored_video`.
pub const ANCHORED_RECIPES: [TemporalRecipe; 3] = [
    anchored_recipe("anc_n", Nearest, TemporalAblation::None),
    anchored_recipe("anc_b", Bilinear, TemporalAblation::None),
    anchored_recipe("anc_c", CatmullRom, TemporalAblation::None),
];

/// Опыты группы `temporal_ablation` (пакет H сессии 05) и опыты опорной памяти 05c (`anc_np`, `anc_u`):
/// из чего складывается цена прохода сложения на телефоне и сколько стоит слитый путь 07/08 без `output`.
pub const ABLATION_RECIPES: [TemporalRecipe; 9] = [
    ablation_recipe(
        "nc_rs",
        NoiseCheck,
        Nearest,
        TemporalAblation::None,
        FramePlan::RestartEveryFrame,
    ),
    ablation_recipe(
        "nc_rsk",
        NoiseCheck,
        Nearest,
        TemporalAblation::ConstantGain,
        FramePlan::RestartEveryFrame,
    ),
    ablation_recipe(
        "nc_id",
        NoiseCheck,
        Nearest,
        TemporalAblation::None,
        FramePlan::IdentityAlignment,
    ),
    ablation_recipe(
        "nc_k",
        NoiseCheck,
        Nearest,
        TemporalAblation::ConstantGain,
        FramePlan::AsSequence,
    ),
    ablation_recipe(
        "nc_q",
        NoiseCheck,
        Nearest,
        TemporalAblation::SquareCellWorkgroup,
        FramePlan::AsSequence,
    ),
    ablation_recipe(
        "ncc_h",
        NoiseCheck,
        CatmullRom,
        TemporalAblation::HardwareHalfDecode,
        FramePlan::AsSequence,
    ),
    ablation_recipe(
        "cl_b",
        NeighbourhoodClamp,
        Nearest,
        TemporalAblation::NoBoundsCheck,
        FramePlan::AsSequence,
    ),
    // Сессия 05c: цена окна 3×3 в `shared`-памяти (без него) и запас слитого пути 07/08 (только ядро `update`).
    anchored_recipe("anc_np", CatmullRom, TemporalAblation::AnchorNoPatch3x3),
    anchored_recipe("anc_u", CatmullRom, TemporalAblation::AnchorUpdateOnly),
];

/// Рецепт по имени стадии каталога; незнакомое имя — [`BenchStageError::Unknown`].
pub fn resolve(id: BenchStageId) -> Result<TemporalRecipe, BenchStageError> {
    TEMPORAL_RECIPES
        .iter()
        .chain(ANCHORED_RECIPES.iter())
        .chain(ABLATION_RECIPES.iter())
        .copied()
        .find(|recipe| recipe.id == id)
        .ok_or(BenchStageError::Unknown { id: id.0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saturation_bench::bench_stage::StageChoice;
    use crate::saturation_bench::catalog::{WorkloadGroup, WorkloadKind, entries, group_entries};

    /// Имя стадии строки каталога (`None` — строка без кандидата).
    fn candidate_of(kind: WorkloadKind) -> Option<BenchStageId> {
        match kind {
            WorkloadKind::PlaneViewfinder {
                stage: StageChoice::Candidate { id } | StageChoice::CostOnly { id },
            }
            | WorkloadKind::HeadroomV4WithStage {
                stage: StageChoice::Candidate { id } | StageChoice::CostOnly { id },
            } => Some(id),
            _ => None,
        }
    }

    fn is_temporal_group(group: WorkloadGroup) -> bool {
        matches!(
            group,
            WorkloadGroup::TemporalViewfinder
                | WorkloadGroup::TemporalVideo
                | WorkloadGroup::TemporalAblation
                | WorkloadGroup::TemporalProbe
                | WorkloadGroup::TemporalAnchoredViewfinder
                | WorkloadGroup::TemporalAnchoredVideo
        )
    }

    #[test]
    fn rows_with_device_parity_are_exactly_the_recipes_that_compare_with_the_reference() {
        let mut cost_only_rows = 0;
        for entry in entries().filter(|e| is_temporal_group(e.group)) {
            let (stage, expects_parity) = match entry.kind {
                WorkloadKind::PlaneViewfinder { stage } | WorkloadKind::HeadroomV4WithStage { stage } => match stage {
                    StageChoice::Candidate { id } => (id, true),
                    StageChoice::CostOnly { id } => (id, false),
                    StageChoice::NoStage | StageChoice::NoStageOnSequence => continue,
                },
                _ => continue,
            };
            cost_only_rows += usize::from(!expects_parity);
            assert_eq!(
                resolve(stage).unwrap().compares_with_reference(),
                expects_parity,
                "{}: строка-кандидат ⇔ опыт с прежним ответом и ходом кадров серии",
                entry.name
            );
        }
        assert!(
            cost_only_rows > 0,
            "проверка не пустая: опыты только цены в каталоге есть"
        );
    }

    #[test]
    fn every_candidate_row_of_the_catalog_resolves_to_a_valid_recipe() {
        for entry in entries().filter(|e| is_temporal_group(e.group)) {
            if let Some(id) = candidate_of(entry.kind) {
                let recipe = resolve(id).unwrap_or_else(|error| panic!("{}: {error}", entry.name));
                assert!(recipe.params().is_ok(), "{}", entry.name);
                assert_eq!(recipe.params().unwrap().sampler, recipe.sampler, "{}", entry.name);
            }
        }
        assert_eq!(
            resolve(BenchStageId("nc64z")),
            Err(BenchStageError::Unknown { id: "nc64z" }),
            "незнакомое имя — различимый отказ"
        );
    }

    #[test]
    fn both_groups_run_every_recipe_once_between_two_references() {
        for group in [WorkloadGroup::TemporalViewfinder, WorkloadGroup::TemporalVideo] {
            let rows = group_entries(group);
            let ids: Vec<BenchStageId> = rows.iter().filter_map(|entry| candidate_of(entry.kind)).collect();
            assert!(
                rows.iter().all(|entry| !matches!(
                    entry.kind,
                    WorkloadKind::PlaneViewfinder {
                        stage: StageChoice::CostOnly { .. }
                    } | WorkloadKind::HeadroomV4WithStage {
                        stage: StageChoice::CostOnly { .. }
                    }
                )),
                "{group:?}: у кандидатов паритет обязателен"
            );
            assert_eq!(
                ids,
                TEMPORAL_RECIPES.map(|recipe| recipe.id).to_vec(),
                "{group:?}: кандидаты по порядку таблицы рецептов"
            );
            let reference = |index: usize| match rows[index].kind {
                WorkloadKind::PlaneViewfinder { stage } | WorkloadKind::HeadroomV4WithStage { stage } => stage,
                other => panic!("{other:?}"),
            };
            assert_eq!(reference(0), StageChoice::NoStageOnSequence, "{group:?}: эталон первым");
            assert_eq!(
                reference(rows.len() - 1),
                StageChoice::NoStageOnSequence,
                "{group:?}: эталон последним"
            );
            assert!(group.reports_gpu_memory(), "{group:?}: память — часть ворот цены");
        }
    }

    #[test]
    fn the_recipe_names_its_candidate_precision_and_sampler() {
        let recipe = resolve(BenchStageId("cl32b")).unwrap();
        assert_eq!(
            (recipe.candidate, recipe.precision, recipe.sampler),
            (NeighbourhoodClamp, F32, Bilinear)
        );
        assert!(matches!(recipe.variant(), TemporalVariant::NeighbourhoodClamp(_)));
        assert!(matches!(
            resolve(BenchStageId("nc16c")).unwrap().variant(),
            TemporalVariant::NoiseModelCheck(_)
        ));
    }
}
