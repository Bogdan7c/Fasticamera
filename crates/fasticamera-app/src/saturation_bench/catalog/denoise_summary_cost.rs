//! Группа работ `denoise_summary_cost` (flight-recorder 04): цена «сводок стадий шумодава» на видеоцепочке `16b`.
//!
//! Продолжение `shader_summary_cost` (хвост и уровни, 01a) для слоя `denoise`: четыре стадии слитого шумодава
//! (`denoise_hot`, `denoise_temporal`, `denoise_readout`, `denoise_spatial`) считают числа по зонам кадра, пока рисуют
//! картинку. Две сцены, обе с живым шумодавом и встроенным совмещением:
//! * 1080p с продуктовым шумодавом (пространственный слой `ChromaOnlyHalfRes3x3`) — все четыре стадии;
//! * 4K только с временным слоем (так в продукте идёт 4K60: пространственный слой выключен) — три стадии, у
//!   `denoise_spatial` близнеца нет, и строка доказывает, что он и не собирается.
//!
//! Строки сцены:
//! * `plain` — сегодняшний путь (близнецов нет): основа сравнения;
//! * `grid4`, `grid16`, `grid32` — сводки стадий шумодава включены, сетка 4×4, 16×16, 32×32: цена самой работы и чтения;
//! * `all_grid16` — включены сводки ВСЕХ слоёв сразу (хвост, уровни, стадии шумодава), сетка 16×16: цена слоёв вместе;
//! * `plain_again` (в конце группы) — повтор основы: тепловой дрейф и бит-в-бит повтор.
//!
//! Каждый вариант сравнивается с `plain` своей сцены БИТ В БИТ (ворота `PairGate::BitExact`): сводка не имеет права
//! менять картинку. Что близнецы стадий действительно работали, проверяет сама работа (`denoise_summaries.rs`): строка без
//! собранных стадий или с пустыми словами провалена. Запуск: `--saturation-workloads denoise_summary_cost`.

use super::shader_summary_cost::PRODUCT_DENOISE;
use super::*;

/// Сцена группы: размер кадра и состояние шумодава.
#[derive(Clone, Copy)]
struct SceneMode {
    grid: VideoChainBenchGrid,
    denoise: VideoChainBenchDenoise,
}

/// 1080p с продуктовым шумодавом: все четыре стадии.
const MODE_1080P: SceneMode = SceneMode {
    grid: VideoChainBenchGrid::Fhd1080p,
    denoise: PRODUCT_DENOISE,
};

/// 4K60 как в продукте: только временной слой (пространственный выключен) и встроенное совмещение.
const MODE_4K_TEMPORAL: SceneMode = SceneMode {
    grid: VideoChainBenchGrid::Uhd4k,
    denoise: VideoChainBenchDenoise::Active {
        spatial: FusedSpatialBenchMode::Off,
        align: BenchInlineAlignment::On,
    },
};

/// Строка группы с заданными сводками слоёв.
const fn row(name: &'static str, mode: SceneMode, plan: BenchSummaryPlan, summary: &'static str) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::VideoChainSummary {
            grid: mode.grid,
            denoise: mode.denoise,
            tail_summary: plan.tail,
            front_summary: plan.front,
            denoise_summary: plan.denoise,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::DenoiseSummaryCost,
        summary,
    }
}

/// Только сводки стадий шумодава с сеткой `grid`, хвоста и уровней нет.
const fn denoise_only(grid: BenchDenoiseSummary) -> BenchSummaryPlan {
    BenchSummaryPlan {
        denoise: grid,
        ..BenchSummaryPlan::OFF
    }
}

/// Сводки всех слоёв сразу (хвост, уровни, стадии шумодава), сетка 16×16.
const ALL_LAYERS_GRID16: BenchSummaryPlan = BenchSummaryPlan {
    tail: BenchTailSummary::Grid16x16,
    front: BenchFrontSummary::Grid16x16,
    denoise: BenchDenoiseSummary::Grid16x16,
};

/// Строки группы в порядке прогона: две сцены по пять строк, затем повтор основы каждой сцены.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    row(
        "dsc_1080p_plain",
        MODE_1080P,
        BenchSummaryPlan::OFF,
        "1080p с продуктовым шумодавом, без сводок (основа)",
    ),
    row(
        "dsc_1080p_grid4",
        MODE_1080P,
        denoise_only(BenchDenoiseSummary::Grid4x4),
        "1080p с продуктовым шумодавом, сводки четырёх стадий 4×4",
    ),
    row(
        "dsc_1080p_grid16",
        MODE_1080P,
        denoise_only(BenchDenoiseSummary::Grid16x16),
        "1080p с продуктовым шумодавом, сводки четырёх стадий 16×16",
    ),
    row(
        "dsc_1080p_grid32",
        MODE_1080P,
        denoise_only(BenchDenoiseSummary::Grid32x32),
        "1080p с продуктовым шумодавом, сводки четырёх стадий 32×32",
    ),
    row(
        "dsc_1080p_all_grid16",
        MODE_1080P,
        ALL_LAYERS_GRID16,
        "1080p с продуктовым шумодавом, сводки хвоста, уровней и стадий шумодава 16×16",
    ),
    row(
        "dsc_4k_plain",
        MODE_4K_TEMPORAL,
        BenchSummaryPlan::OFF,
        "4K с временным слоем шумодава (как 4K60), без сводок (основа)",
    ),
    row(
        "dsc_4k_grid4",
        MODE_4K_TEMPORAL,
        denoise_only(BenchDenoiseSummary::Grid4x4),
        "4K с временным слоем шумодава, сводки трёх стадий 4×4",
    ),
    row(
        "dsc_4k_grid16",
        MODE_4K_TEMPORAL,
        denoise_only(BenchDenoiseSummary::Grid16x16),
        "4K с временным слоем шумодава, сводки трёх стадий 16×16",
    ),
    row(
        "dsc_4k_grid32",
        MODE_4K_TEMPORAL,
        denoise_only(BenchDenoiseSummary::Grid32x32),
        "4K с временным слоем шумодава, сводки трёх стадий 32×32",
    ),
    row(
        "dsc_4k_all_grid16",
        MODE_4K_TEMPORAL,
        ALL_LAYERS_GRID16,
        "4K с временным слоем шумодава, сводки хвоста, уровней и стадий шумодава 16×16",
    ),
    row(
        "dsc_1080p_plain_again",
        MODE_1080P,
        BenchSummaryPlan::OFF,
        "Повтор основы 1080p с шумодавом в конце группы (тепловой дрейф и BitExact)",
    ),
    row(
        "dsc_4k_plain_again",
        MODE_4K_TEMPORAL,
        BenchSummaryPlan::OFF,
        "Повтор основы 4K с временным слоем в конце группы (тепловой дрейф и BitExact)",
    ),
];
