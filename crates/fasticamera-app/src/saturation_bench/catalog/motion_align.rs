//! Строки группы `motion_align` (`denoise` 05b): цена совмещения кадров по картинке на GPU.
//!
//! 7 строк покрывают видоискатель 4096×3072 (4:3, 12 Мп) и видео 4K60 4096×2304 (16:9), два
//! расписания проходов (`CoarseThenFine` и `FullTwoStage`), чистую цену построения пирамиды
//! (`PyramidOnly`) и повторный замер-близнец (`ma_vf_ctf2`) для проверки повторяемости.

use serde::Serialize;

use super::{BenchScene, CatalogEntry, WorkloadGroup, WorkloadKind};

/// Размер входного RAW-буфера работы `motion_align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionAlignResolution {
    /// Кадр видоискателя 4096×3072 (4:3, 12 Мп).
    Viewfinder4096x3072,
    /// Кадр видео 4K60 4096×2304 (16:9).
    Video4096x2304,
}

/// Вариант прохода работы `motion_align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionAlignVariant {
    /// Пирамида + 2 ступени Лукаса–Канаде по расписанию «сначала грубые → затем точный уровень».
    CoarseThenFine,
    /// Пирамида + 2 ступени Лукаса–Канаде с полным спуском `coarsest -> finest` на обеих ступенях.
    FullTwoStage,
    /// Живое превью экрана: пирамида со 2-го уровня (2 МБ на 12 Мп) + один спуск ЛК `coarsest -> finest`.
    ScreenPreviewFast,
    /// Только построение пирамиды яркости + гистограмма шума (без проходов ЛК).
    PyramidOnly,
}

const fn motion(resolution: MotionAlignResolution, variant: MotionAlignVariant) -> WorkloadKind {
    WorkloadKind::MotionAlign { resolution, variant }
}

/// Строки группы `motion_align`.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        name: "ma_vf_ctf",
        kind: motion(
            MotionAlignResolution::Viewfinder4096x3072,
            MotionAlignVariant::CoarseThenFine,
        ),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "GPU-совмещение видоискателя 4096×3072: пирамида (со 2-го уровня) + ЛК (coarse→fine)",
    },
    CatalogEntry {
        name: "ma_vf_full",
        kind: motion(
            MotionAlignResolution::Viewfinder4096x3072,
            MotionAlignVariant::FullTwoStage,
        ),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "GPU-совмещение видоискателя 4096×3072: пирамида + полный 2-ступенчатый спуск ЛК 1:1 с CPU",
    },
    CatalogEntry {
        name: "ma_vf_pyr",
        kind: motion(
            MotionAlignResolution::Viewfinder4096x3072,
            MotionAlignVariant::PyramidOnly,
        ),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "Только построение пирамиды яркости и шума видоискателя 4096×3072 (без ЛК)",
    },
    CatalogEntry {
        name: "ma_vid_ctf",
        kind: motion(
            MotionAlignResolution::Video4096x2304,
            MotionAlignVariant::CoarseThenFine,
        ),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "GPU-совмещение видео 4K60 4096×2304: пирамида (со 2-го уровня) + ЛК (coarse→fine)",
    },
    CatalogEntry {
        name: "ma_vid_full",
        kind: motion(MotionAlignResolution::Video4096x2304, MotionAlignVariant::FullTwoStage),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "GPU-совмещение видео 4K60 4096×2304: пирамида + полный 2-ступенчатый спуск ЛК 1:1 с CPU",
    },
    CatalogEntry {
        name: "ma_vid_pyr",
        kind: motion(MotionAlignResolution::Video4096x2304, MotionAlignVariant::PyramidOnly),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "Только построение пирамиды яркости и шума видео 4K60 4096×2304 (без ЛК)",
    },
    CatalogEntry {
        name: "ma_vf_preview",
        kind: motion(
            MotionAlignResolution::Viewfinder4096x3072,
            MotionAlignVariant::ScreenPreviewFast,
        ),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "GPU-совмещение превью видоискателя 4096×3072: пирамида со 2-го уровня (2 МБ) + 1 проход ЛК",
    },
    CatalogEntry {
        name: "ma_vf_ctf2",
        kind: motion(
            MotionAlignResolution::Viewfinder4096x3072,
            MotionAlignVariant::CoarseThenFine,
        ),
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::MotionAlign,
        summary: "Повторная строка-близнец ma_vf_ctf для проверки дрейфа/троттлинга и равенства дайджеста",
    },
];
