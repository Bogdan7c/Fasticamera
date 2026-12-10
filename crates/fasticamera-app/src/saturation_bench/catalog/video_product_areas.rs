//! Группа работ `video_product_areas` (сессия `11a`, пакет `P1`): цена полной видеоцепочки на ПРОДУКТОВЫХ областях
//! обработки — тех, что поток рендера строит по режиму стабилизации (`render_loop::video_processing_area`), а не на
//! запасе «на глаз». Строки старых групп (`video_chain_16b`, `video_stab_07`) остаются для сравнения с прежними
//! отчётами: они мерят прежнее поле.

use super::*;

/// 4K60: шумодав `Temporal-only CR5 + InlineAlign` (профиль продукта `Video4k60`).
const DENOISE_4K60: VideoChainBenchDenoise = VideoChainBenchDenoise::Active {
    spatial: FusedSpatialBenchMode::Off,
    align: BenchInlineAlignment::On,
};

/// 4K30 и 1080p/720p: шумодав `Chroma 3×3 CR5 + InlineAlign` (профили продукта `Video4k30` / `Video1080p`).
const DENOISE_CHROMA: VideoChainBenchDenoise = VideoChainBenchDenoise::Active {
    spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
    align: BenchInlineAlignment::On,
};

const fn product_row(
    name: &'static str,
    grid: VideoChainBenchGrid,
    denoise: VideoChainBenchDenoise,
    warp: VideoChainBenchWarp,
    summary: &'static str,
) -> CatalogEntry {
    CatalogEntry {
        name,
        kind: WorkloadKind::VideoStab07 {
            grid,
            denoise,
            tone_base: VideoChainBenchToneBase::Agx,
            color_mode: VideoChainBenchColorMode::DualLut65,
            warp,
        },
        scene: BenchScene::KindDefault,
        group: WorkloadGroup::VideoProductAreas,
        summary,
    }
}

/// Строки группы `video_product_areas` в порядке прогона: пара «до» (`vp_before_*`: прежний запас до пакета `P1`) и
/// «после» (`vp_*`: поле режима) на одном режиме подряд — чтобы сравнение шло при одном тепловом состоянии.
pub(super) const ENTRIES: &[CatalogEntry] = &[
    product_row(
        "vp_before_4k60_off",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_4K60,
        VideoChainBenchWarp::LegacyProductOff,
        "До: 4K60 без стабилизации, окно 1.0× с запасом 64×72 ячеек (~1.21× файла)",
    ),
    product_row(
        "vp_4k30_off",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_CHROMA,
        VideoChainBenchWarp::ProductOff,
        "4K24/30 без стабилизации: полный угол обзора, поле = окно 4096×2304 + кайма (4096×2368)",
    ),
    product_row(
        "vp_4k60_off_before_exact",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_4K60,
        VideoChainBenchWarp::ProductOff,
        "До P1b: 4K60 без стабилизации, окно 4096×2304 + кайма (4096×2368), ресэмплинг в файл варпом",
    ),
    product_row(
        "vp_4k60_off",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_4K60,
        VideoChainBenchWarp::ProductOffPixelExact,
        "4K50/60 без стабилизации «точка в точку»: окно 3840×2160 без варпа, поле 3856×2176",
    ),
    product_row(
        "vp_before_4k60_action",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_4K60,
        VideoChainBenchWarp::Action,
        "До: 4K60 со стабилизацией, поле — весь сенсор 4096×3072 (запас 64×456 ячеек)",
    ),
    product_row(
        "vp_4k60_standard",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_4K60,
        VideoChainBenchWarp::ProductStandard,
        "4K60 Standard: окно 1.08× + запас кропа (4096×2502)",
    ),
    product_row(
        "vp_4k60_action",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_4K60,
        VideoChainBenchWarp::ProductAction,
        "4K60 Action: окно 1.18× + запас кропа (4096×2642)",
    ),
    product_row(
        "vp_before_4k30_horizon",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_CHROMA,
        VideoChainBenchWarp::Horizon4kLeveling,
        "До: 4K30 Horizon Leveling, поле — весь сенсор 4096×3072 (кроп 1.32×, крен 25°)",
    ),
    product_row(
        "vp_4k30_horizon",
        VideoChainBenchGrid::Uhd4k,
        DENOISE_CHROMA,
        VideoChainBenchWarp::ProductHorizon4kLeveling,
        "4K30 Horizon Leveling: поле — весь сенсор (4096×3072), без изменений",
    ),
    product_row(
        "vp_before_1080p60_off",
        VideoChainBenchGrid::Fhd1080p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::LegacyProductOff,
        "До: 1080p60 без стабилизации, окно 1.0× с запасом 64×72 ячеек (уменьшение до шумодава)",
    ),
    product_row(
        "vp_1080p60_off",
        VideoChainBenchGrid::Fhd1080p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::ProductOff,
        "1080p60 без стабилизации: уменьшение до шумодава в 2.13× (1920×1110)",
    ),
    product_row(
        "vp_before_1080p60_standard",
        VideoChainBenchGrid::Fhd1080p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::Action,
        "До: 1080p60 со стабилизацией, поле — весь сенсор 4096×3072",
    ),
    product_row(
        "vp_1080p60_standard",
        VideoChainBenchGrid::Fhd1080p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::ProductStandard,
        "1080p60 Standard: уменьшение до шумодава в 1.97× (2074×1266)",
    ),
    product_row(
        "vp_before_1080p60_horizon",
        VideoChainBenchGrid::Fhd1080p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::Horizon1080p360Lock,
        "До: 1080p60 360° Horizon Lock, поле — весь сенсор 4096×3072",
    ),
    product_row(
        "vp_1080p60_horizon",
        VideoChainBenchGrid::Fhd1080p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::ProductHorizon360Lock,
        "1080p60 360° Horizon Lock: квадрат 3072 уменьшен в 1.32× (2336×2336)",
    ),
    product_row(
        "vp_before_720p60_horizon",
        VideoChainBenchGrid::Hd720p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::Horizon1080p360Lock,
        "До: 720p60 360° Horizon Lock, поле — весь сенсор 4096×3072",
    ),
    product_row(
        "vp_720p60_horizon",
        VideoChainBenchGrid::Hd720p,
        DENOISE_CHROMA,
        VideoChainBenchWarp::ProductHorizon360Lock,
        "720p60 360° Horizon Lock: квадрат 3072 уменьшен в 1.97× (1558×1558)",
    ),
];
