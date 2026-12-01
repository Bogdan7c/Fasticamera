//! Работы группы `temporal_ablation` (план `denoise`, сессия 05, пакет H): опыты над проходом сложения временного
//! слоя на кадре видоискателя (4096×3072, передний проход → стадия → видоискатель из плоскости). Цена опыта — медиана
//! прохода `mosaic_stage` в подробностях строки; сравнивается с кандидатом продукта той же группы.
//!
//! # Порядок — «продукт → опыты → продукт»
//! Кандидат продукта (`nc16n` — кандидат 1, f16, ближайший) идёт первым и последним (второе имя — своё: повтор
//! запрещён), опыты между ними; DVFS сравнивается по двум продуктовым строкам.
//!
//! # Опыты
//! Рецепты и смысл имён — `temporal_stage::recipe::ABLATION_RECIPES`. Опыты, меняющие ответ (цена карты виньетирования,
//! встроенная распаковка f16, подмена хода кадров), — строки `StageChoice::CostOnly` без паритета; опыты с прежним ответом — строки-кандидаты
//! с паритетом на устройстве (тест рецептов сверяет одно с другим).
//! Эталона «без стадии» в группе нет: цена опыта видна по проходу стадии, а не по разнице мс/кадр.

use super::*;

/// Строка группы: стадия `id` на кадре видоискателя с паритетом на устройстве (опыт с прежним ответом).
const fn ablation_row(name: &'static str, id: &'static str, summary: &'static str) -> CatalogEntry {
    row(name, StageChoice::Candidate { id: BenchStageId(id) }, summary)
}

/// Строка группы: опыт только цены (ответ другой или ход кадров подменён — паритета нет, `StageChoice::CostOnly`).
const fn cost_row(name: &'static str, id: &'static str, summary: &'static str) -> CatalogEntry {
    row(name, StageChoice::CostOnly { id: BenchStageId(id) }, summary)
}

const fn row(name: &'static str, stage: StageChoice, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::PlaneViewfinder { stage },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::TemporalAblation,
        summary,
    }
}

/// Строки группы в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    ablation_row("ta_nc", "nc16n", "кандидат 1 продукта: f16, ближайший (первым)"),
    cost_row("ta_nc_rs", "nc_rs", "начало памяти каждый кадр (проход restart)"),
    cost_row(
        "ta_nc_rsk",
        "nc_rsk",
        "начало памяти каждый кадр, без карты виньетирования",
    ),
    cost_row("ta_nc_id", "nc_id", "кандидат 1: тождество совмещения"),
    cost_row("ta_nc_k", "nc_k", "кандидат 1: без карты виньетирования"),
    ablation_row("ta_nc_q", "nc_q", "прежняя группа 8×8 ячеек (кандидат 1)"),
    ablation_row("ta_ncb", "nc16b", "кандидат 1 продукта: билинейная"),
    ablation_row("ta_ncc", "nc16c", "кандидат 1 продукта: Catmull–Rom"),
    cost_row(
        "ta_ncc_h",
        "ncc_h",
        "кандидат 1, Catmull–Rom: встроенная распаковка f16 целиком",
    ),
    ablation_row("ta_cl", "cl16n", "кандидат 2 продукта: ближайший"),
    cost_row("ta_cl_b", "cl_b", "кандидат 2: без проверки края соседей"),
    ablation_row("ta_clb", "cl16b", "кандидат 2 продукта: билинейная"),
    ablation_row("ta_clc", "cl16c", "кандидат 2 продукта: Catmull–Rom"),
    ablation_row(
        "ta_nc2",
        "nc16n",
        "снова кандидат 1 продукта (вторая основа чередования)",
    ),
];
