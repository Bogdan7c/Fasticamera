//! Работы группы `plane_cut` (план `denoise`, сессия 05, шаг 0): налог разреза уровней на кадре видоискателя 4096×3072.
//!
//! Слитый проход без статистики AWB (вариант `AwbNever`: у плоскости статистики нет, поэтому эталон тоже без неё) против
//! видоискателя через нормированную плоскость (передний проход + видоискатель из плоскости). Порядок строк —
//! «основа → новое → основа» в одном прогоне (`--saturation-workloads plane_cut`): цены сравниваются только при таком
//! чередовании (DVFS). Повтор одного имени в списке работ запрещён (`DuplicateWorkload`: по имени строки ищутся
//! результат, пары и отпечатки), поэтому вторая основа — своя строка с тем же видом работы.
//!
//! Пары (`compare_pairs::PAIRS`): плоскость → первая основа (отличие малое и ненулевое: виньетирование «по отсчёту»
//! против «по центру ячейки», решение 174) и вторая основа → первая (двойник: обязан совпасть бит в бит в одном окне).
//!
//! Вторая тройка (пакет I) — те же три строки с виньетированием, выключенным в параметрах кадра ОБОИХ путей
//! (`WorkloadKind::PlaneCutUnshaded`). Слитый проход применяет карту теней раз на ячейку 2×2, передний проход — раз
//! на отсчёт (вчетверо больше обходов карты): разность налогов «с картой» и «без карты» — доля виньетирования по
//! отсчёту, налог без карты — цена самого разреза.

use super::*;

/// Строки группы в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "plane_cut_fused",
        kind: viewfinder(ViewfinderVariant::AwbNever),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCut,
        summary: "слитый проход видоискателя без статистики AWB (основа налога разреза, эталон пар)",
    },
    CatalogEntry {
        name: "plane_cut_plane",
        kind: WorkloadKind::PlaneViewfinder {
            stage: StageChoice::NoStage,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCut,
        summary: "передний проход в нормированную плоскость + видоискатель из плоскости (налог разреза уровней)",
    },
    CatalogEntry {
        name: "plane_cut_fused_again",
        kind: viewfinder(ViewfinderVariant::AwbNever),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCut,
        summary: "снова слитый проход без AWB (вторая основа чередования, двойник первой)",
    },
    CatalogEntry {
        name: "plane_cut_fused_unshaded",
        kind: WorkloadKind::PlaneCutUnshaded {
            path: PlaneCutPath::Fused,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCut,
        summary: "слитый проход без AWB, виньетирование выключено в параметрах (основа налога разреза без карты теней)",
    },
    CatalogEntry {
        name: "plane_cut_plane_unshaded",
        kind: WorkloadKind::PlaneCutUnshaded {
            path: PlaneCutPath::Plane,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCut,
        summary: "передний проход + видоискатель из плоскости, виньетирование выключено в параметрах (разрез без карты)",
    },
    CatalogEntry {
        name: "plane_cut_fused_unshaded_again",
        kind: WorkloadKind::PlaneCutUnshaded {
            path: PlaneCutPath::Fused,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::PlaneCut,
        summary: "снова слитый проход без AWB и без виньетирования (вторая основа чередования, двойник)",
    },
];
