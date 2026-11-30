//! Работы группы `scene_probe` (сессия 04a, находка аудита S1-02): те же работы, что в продукте, но на сцене-пробнике
//! ([`BenchScene::Probe`]: рампа от чёрного до пересвета, насыщенные круги, шахматка).
//!
//! Зачем: «натура» не доходит до белого кода сенсора, почти не даёт пересвета и насыщенных цветов, поэтому пара
//! «эталон и вариант» на ней почти слепа к бликам, теням и насыщенным цветам. Здесь эталон — видоискатель на пробнике
//! без статистики AWB (как пара `viewfinder_awb_never(_twin)`: разница только от стадии), вариант — он же без
//! выходного сжатия охвата (пара в `compare_pairs::PAIRS`): ненулевое отличие
//! показывает, что сравнение на пробнике видит стадию насыщенных цветов (на ПК она меняет ≈ 28 % пикселей пробника
//! против ≈ 0,3 % «натуры»). Сессия `denoise` 05 ставит сюда свои пары.
//! V4 на пробнике — цена цепочки на кадре с пересветом и тенями (картинку V4 стенд не сравнивает, только отпечаток).
//! Порядок строк — порядок прогона: эталон раньше варианта.

use super::*;

/// Строки группы в порядке прогона.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "viewfinder_probe",
        kind: viewfinder(ViewfinderVariant::AwbNever),
        scene: BenchScene::Probe,
        group: WorkloadGroup::SceneProbe,
        summary: "ISP видоискателя на сцене-пробнике, статистика AWB никогда (эталон пар пробника)",
    },
    CatalogEntry {
        name: "viewfinder_probe_without_output_gamut_compression",
        kind: viewfinder(ViewfinderVariant::WithoutAwbNever {
            stage: AblatedStage::OutputGamutCompression,
        }),
        scene: BenchScene::Probe,
        group: WorkloadGroup::SceneProbe,
        summary: "ISP видоискателя без выходного сжатия охвата на пробнике, AWB никогда (вариант пары пробника)",
    },
    CatalogEntry {
        name: "headroom_v4_probe",
        kind: WorkloadKind::HeadroomV4,
        scene: BenchScene::Probe,
        group: WorkloadGroup::SceneProbe,
        summary: "цепочка V4 запаса под видео на сцене-пробнике (цена на кадре с пересветом и тенями)",
    },
];
