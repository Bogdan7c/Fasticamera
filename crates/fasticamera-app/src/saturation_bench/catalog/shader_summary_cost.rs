//! Группа работ `shader_summary_cost` (flight-recorder 01a): цена «сводки шейдера» на видеоцепочке `16b`.
//!
//! Для каждого из трёх режимов цепочки (1080p без шумодава, 4K без шумодава, продуктовый 1080p с шумодавом) шесть
//! строк, которые отвечают на разные вопросы:
//! * `plain` — сегодняшний путь (обычный хвост и передний проход / первый проход шумодава, сводок нет): основа сравнения;
//! * `disabled` — вариант шейдера хвоста со сводкой, но заголовок обнулён: цена «переключателя внутри одного шейдера»
//!   (на Adreno 740 неисполняемый код с барьерами стоил до 3 мс, см. `user/foundation/results/16a.md`);
//! * `grid4` и `grid16` — сводка ХВОСТА включена, сетка 4×4 и 16×16: цена самой работы и чтения;
//! * `both_grid4` и `both_grid16` — включены сводки ХВОСТА и УРОВНЕЙ (стадия `front_levels`: передний проход без шумодава
//!   или первый проход шумодава с ним), сетка 4×4 и 16×16: цена двух слоёв вместе; цена слоя уровней — разность с
//!   `grid4`/`grid16` того же режима.
//!
//! Строки идут по режиму подряд, а основа каждого режима повторяется в конце группы (`*_again`): так виден тепловой
//! дрейф телефона за прогон. Каждый вариант со сводкой сравнивается с `plain` своего режима БИТ В БИТ (ворота
//! `PairGate::BitExact`): сводка не имеет права менять картинку. Запуск: `--saturation-workloads shader_summary_cost`.

use super::*;

/// Что делает хвост видеоцепочки со сводкой в строке стенда (зеркало `isp_vulkan::video::TailSummary`: каталог GPU не
/// знает).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchTailSummary {
    /// Сводки нет: обычный хвост, как сегодня.
    Off,
    /// Вариант шейдера со сводкой, заголовок буфера обнулён: шейдер ничего не делает.
    DisabledInHeader,
    /// Сводка включена, сетка зон 4×4.
    Grid4x4,
    /// Сводка включена, сетка зон 16×16.
    Grid16x16,
}

/// Что делает передний проход (или первый проход шумодава) со сводкой уровней в строке стенда (зеркало
/// `isp_vulkan::viewfinder::front_pass::summary::FrontSummary`: каталог GPU не знает).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchFrontSummary {
    /// Сводки уровней нет: обычные пайплайны, как сегодня.
    Off,
    /// Сводка уровней включена, сетка зон 4×4.
    Grid4x4,
    /// Сводка уровней включена, сетка зон 16×16.
    Grid16x16,
}

/// Что делает шумодав со сводками своих четырёх стадий в строке стенда (flight-recorder 04; зеркало
/// `denoise_vulkan::DenoiseSummaryRequest`: каталог GPU не знает). Стадии: `denoise_hot`, `denoise_temporal`,
/// `denoise_readout`, `denoise_spatial`. Режим требует шумодав в строке ([`VideoChainBenchDenoise::Active`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchDenoiseSummary {
    /// Сводок стадий нет: обычные пайплайны, как сегодня.
    Off,
    /// Сводки стадий включены, сетка зон 4×4.
    Grid4x4,
    /// Сводки стадий включены, сетка зон 16×16.
    Grid16x16,
    /// Сводки стадий включены, сетка зон 32×32 (наибольшая, какую допускает слой).
    Grid32x32,
}

/// Режимы сводки строки: хвост, уровни и стадии шумодава независимо.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct BenchSummaryPlan {
    /// Сводка видео-хвоста.
    pub tail: BenchTailSummary,
    /// Сводка уровней.
    pub front: BenchFrontSummary,
    /// Сводки стадий шумодава.
    pub denoise: BenchDenoiseSummary,
}

impl BenchSummaryPlan {
    /// Сводок нет: прежний путь всех старых строк.
    pub const OFF: Self = Self {
        tail: BenchTailSummary::Off,
        front: BenchFrontSummary::Off,
        denoise: BenchDenoiseSummary::Off,
    };
}

/// Режим цепочки группы: размер кадра и состояние шумодава.
#[derive(Clone, Copy)]
struct ChainMode {
    grid: VideoChainBenchGrid,
    denoise: VideoChainBenchDenoise,
}

/// Продуктовый 1080p с шумодавом: те же настройки, что у строки `vc16b_1080p_full`.
pub(super) const PRODUCT_DENOISE: VideoChainBenchDenoise = VideoChainBenchDenoise::Active {
    spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
    align: BenchInlineAlignment::On,
};

const MODE_1080P_OFF: ChainMode = ChainMode {
    grid: VideoChainBenchGrid::Fhd1080p,
    denoise: VideoChainBenchDenoise::Off,
};
const MODE_4K_OFF: ChainMode = ChainMode {
    grid: VideoChainBenchGrid::Uhd4k,
    denoise: VideoChainBenchDenoise::Off,
};
const MODE_1080P_FULL: ChainMode = ChainMode {
    grid: VideoChainBenchGrid::Fhd1080p,
    denoise: PRODUCT_DENOISE,
};

const fn summary_row(
    name: &'static str,
    mode: ChainMode,
    tail_summary: BenchTailSummary,
    summary: &'static str,
) -> CatalogEntry {
    summary_row_with_levels(name, mode, tail_summary, BenchFrontSummary::Off, summary)
}

const fn summary_row_with_levels(
    name: &'static str,
    mode: ChainMode,
    tail_summary: BenchTailSummary,
    front_summary: BenchFrontSummary,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::VideoChainSummary {
            grid: mode.grid,
            denoise: mode.denoise,
            tail_summary,
            front_summary,
            denoise_summary: BenchDenoiseSummary::Off,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::ShaderSummaryCost,
        summary,
    }
}

/// Строки группы в порядке прогона: три режима по шесть строк, затем повтор основы каждого режима.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    summary_row(
        "scs_1080p_off_plain",
        MODE_1080P_OFF,
        BenchTailSummary::Off,
        "1080p без шумодава, обычный хвост (основа)",
    ),
    summary_row(
        "scs_1080p_off_disabled",
        MODE_1080P_OFF,
        BenchTailSummary::DisabledInHeader,
        "1080p без шумодава, хвост со сводкой, заголовок выключен",
    ),
    summary_row(
        "scs_1080p_off_grid4",
        MODE_1080P_OFF,
        BenchTailSummary::Grid4x4,
        "1080p без шумодава, сводка хвоста 4×4",
    ),
    summary_row(
        "scs_1080p_off_grid16",
        MODE_1080P_OFF,
        BenchTailSummary::Grid16x16,
        "1080p без шумодава, сводка хвоста 16×16",
    ),
    summary_row_with_levels(
        "scs_1080p_off_both_grid4",
        MODE_1080P_OFF,
        BenchTailSummary::Grid4x4,
        BenchFrontSummary::Grid4x4,
        "1080p без шумодава, сводки хвоста и уровней 4×4",
    ),
    summary_row_with_levels(
        "scs_1080p_off_both_grid16",
        MODE_1080P_OFF,
        BenchTailSummary::Grid16x16,
        BenchFrontSummary::Grid16x16,
        "1080p без шумодава, сводки хвоста и уровней 16×16",
    ),
    summary_row(
        "scs_4k_off_plain",
        MODE_4K_OFF,
        BenchTailSummary::Off,
        "4K без шумодава, обычный хвост (основа)",
    ),
    summary_row(
        "scs_4k_off_disabled",
        MODE_4K_OFF,
        BenchTailSummary::DisabledInHeader,
        "4K без шумодава, хвост со сводкой, заголовок выключен",
    ),
    summary_row(
        "scs_4k_off_grid4",
        MODE_4K_OFF,
        BenchTailSummary::Grid4x4,
        "4K без шумодава, сводка хвоста 4×4",
    ),
    summary_row(
        "scs_4k_off_grid16",
        MODE_4K_OFF,
        BenchTailSummary::Grid16x16,
        "4K без шумодава, сводка хвоста 16×16",
    ),
    summary_row_with_levels(
        "scs_4k_off_both_grid4",
        MODE_4K_OFF,
        BenchTailSummary::Grid4x4,
        BenchFrontSummary::Grid4x4,
        "4K без шумодава, сводки хвоста и уровней 4×4",
    ),
    summary_row_with_levels(
        "scs_4k_off_both_grid16",
        MODE_4K_OFF,
        BenchTailSummary::Grid16x16,
        BenchFrontSummary::Grid16x16,
        "4K без шумодава, сводки хвоста и уровней 16×16",
    ),
    summary_row(
        "scs_1080p_full_plain",
        MODE_1080P_FULL,
        BenchTailSummary::Off,
        "1080p с продуктовым шумодавом, обычный хвост (основа)",
    ),
    summary_row(
        "scs_1080p_full_disabled",
        MODE_1080P_FULL,
        BenchTailSummary::DisabledInHeader,
        "1080p с продуктовым шумодавом, хвост со сводкой, заголовок выключен",
    ),
    summary_row(
        "scs_1080p_full_grid4",
        MODE_1080P_FULL,
        BenchTailSummary::Grid4x4,
        "1080p с продуктовым шумодавом, сводка хвоста 4×4",
    ),
    summary_row(
        "scs_1080p_full_grid16",
        MODE_1080P_FULL,
        BenchTailSummary::Grid16x16,
        "1080p с продуктовым шумодавом, сводка хвоста 16×16",
    ),
    summary_row_with_levels(
        "scs_1080p_full_both_grid4",
        MODE_1080P_FULL,
        BenchTailSummary::Grid4x4,
        BenchFrontSummary::Grid4x4,
        "1080p с продуктовым шумодавом, сводки хвоста и уровней 4×4",
    ),
    summary_row_with_levels(
        "scs_1080p_full_both_grid16",
        MODE_1080P_FULL,
        BenchTailSummary::Grid16x16,
        BenchFrontSummary::Grid16x16,
        "1080p с продуктовым шумодавом, сводки хвоста и уровней 16×16",
    ),
    summary_row(
        "scs_1080p_off_plain_again",
        MODE_1080P_OFF,
        BenchTailSummary::Off,
        "Повтор основы 1080p без шумодава в конце группы (тепловой дрейф и BitExact)",
    ),
    summary_row(
        "scs_4k_off_plain_again",
        MODE_4K_OFF,
        BenchTailSummary::Off,
        "Повтор основы 4K без шумодава в конце группы (тепловой дрейф и BitExact)",
    ),
    summary_row(
        "scs_1080p_full_plain_again",
        MODE_1080P_FULL,
        BenchTailSummary::Off,
        "Повтор основы 1080p с шумодавом в конце группы (тепловой дрейф и BitExact)",
    ),
];
