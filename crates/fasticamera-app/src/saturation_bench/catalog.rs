//! Каталог работ стенда насыщения: имена для конфига и флага, и что за каждым именем стоит.
//!
//! Каталог — ДАННЫЕ (таблицы групп, см. [`entries`]), а не `if name == …` по коду: добавить работу значит добавить строку
//! и ветку в сборщике работ. Модуль не знает GPU: имена проверяются при разборе конфига, до любого запуска.

use serde::Serialize;

use super::bench_stage::{BenchStageId, StageChoice};
use super::draw_filter::DrawFilter;
use super::headroom_tuning::HeadroomExperiment;
use super::look_variant::{MeasuredLook, ParityLook};
use super::still_variant::StillTuning;
use super::viewfinder_tuning::{AwbSchedule, ViewfinderTuning};

mod baseline;
mod color_lut_video;
mod demosaic_video;
mod denoise_fused;
mod denoise_fused_fast;
mod denoise_fused_video;
mod denoise_fused_video_fast;
mod denoise_profile;
mod denoise_screen;
mod denoise_summary_cost;
mod denoise_video_modes;
mod isp_ablation;
mod isp_tuning;
mod look_cost;
mod look_parity;
mod motion_align;
mod plane_cut;
mod plane_cut_awb;

pub use denoise_profile::{BenchHotPixels, BenchInlineAlignment, DenoiseProfileGrid, DenoiseProfileVariant};
pub use motion_align::{MotionAlignResolution, MotionAlignVariant};
pub use shader_summary_cost::{BenchDenoiseSummary, BenchFrontSummary, BenchSummaryPlan, BenchTailSummary};
pub use video_chain_bench::{
    VideoChainBenchColorMode, VideoChainBenchDenoise, VideoChainBenchGrid, VideoChainBenchToneBase,
};
mod scene_probe;
mod scopes_ablation;
mod scopes_merging;
mod scopes_pages;
mod shader_summary_cost;
mod spatial_candidates;
mod spatial_pairs;
mod still_tuning;
mod temporal_ablation;
mod temporal_anchored;
mod temporal_candidates;
mod temporal_probe;
mod ui_ablation;
mod v4_tuning;
mod video_4k60_combo;
mod video_chain_16b;
mod video_chain_bench;
mod video_lut_parity;
mod video_product_areas;
mod video_stab_07;

/// Какой прибор считает работа `scopes_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeShape {
    Waveform,
    /// Яркостный waveform (решение 321): одна плоскость Y'.
    LumaWaveform,
    Parade,
    /// Вектороскоп на осях Cb/Cr (BT.709).
    VectorscopeYcbcr,
    /// Вектороскоп на осях a/b OKLab.
    VectorscopeOklab,
    /// Гистограмма, режим RGB: три плоскости, столбики наложением (сессия 14s).
    HistogramRgb,
    /// Гистограмма, режим PARADE: те же счётчики, что у RGB, столбики секциями.
    HistogramParade,
    /// Гистограмма, режим Y: одна плоскость яркости.
    HistogramLuma,
    /// Диаграмма CIE, шкала xy 1931 (сессия 14s): одна плоскость, цветность кода.
    CieXy,
    /// Диаграмма CIE, шкала u′v′ 1976: те же проходы, другие числа правила.
    CieUv,
}

/// Что на входе приборов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeInputKind {
    /// Настоящая сцена (синтетическая «натура»).
    Natural,
    /// Однородный серый: все отсчёты в одну ячейку, худший случай конкуренции `atomicAdd`.
    UniformGray,
}

/// Какой кусок накопления прибора оставлен в диагностической работе `scopes_*_<вариант>` (зеркало
/// `isp_vulkan::saturation::AccumulateDiagnostic`: каталог GPU не знает).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeAblation {
    /// Пустой шейдер: очистка счётчиков и запуск групп.
    Empty,
    /// Только чтение картинки и квантование.
    ReadOnly,
    /// Чтение + проекция без записи.
    SkipWrite,
    /// Все `atomicAdd` в одну ячейку.
    WriteCellZero,
    /// У каждой нити своя ячейка.
    WriteSpread,
    /// Слияние одинаковых ячеек в subgroup перед atomicAdd.
    Aggregated,
    /// Нить обходит 4 отсчёта по y, серии одинаковых ячеек сливаются в регистре.
    Runs4,
    /// То же, 8 отсчётов.
    Runs8,
    /// То же, 16 отсчётов.
    Runs16,
}

/// Экран камеры, список рисования которого гонит работа `display_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayScreen {
    /// Режим PHOTO.
    Photo,
    /// Раздел калибровки CALIBRATE (колонка ручек, панель прибора с живой картинкой).
    Calibrate,
}

/// Как меняется фон («кадр камеры») между кадрами работы показа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackdropRhythm {
    /// Новый кадр камеры на каждом кадре: пирамида размытия строится каждый раз.
    NewFrameEveryFrame,
    /// Тот же кадр (пересборка экрана на тиках 120 Гц): пирамида переиспользуется.
    SameFrame,
}

/// Отключаемая стадия слитого прохода видоискателя (имена — как у `IspStage`, кроме статистики AWB: её режимами
/// управляет [`ViewfinderVariant`]). Каталог GPU не знает, поэтому своё перечисление, а не `IspStage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AblatedStage {
    Levels,
    LensShading,
    WhiteBalance,
    Demosaic,
    Color,
    GamutCompression,
    Tone,
    LookColor,
    LookLut,
    OutputGamutCompression,
    Oetf,
}

/// Какой вариант видоискателя гонит работа `viewfinder*`. Умолчание продукта — [`Self::Product`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "variant", rename_all = "snake_case")]
pub enum ViewfinderVariant {
    /// Продукт: все стадии, статистика AWB каждый 4-й кадр.
    Product,
    /// Статистика AWB не записывается никогда (остальные стадии продуктовые).
    AwbNever,
    /// Статистика AWB на каждом кадре.
    AwbEveryFrame,
    /// Одна стадия отключена, каденция AWB продуктовая.
    Without { stage: AblatedStage },
    /// Одна стадия отключена И статистика AWB не записывается никогда (04a): вариант пары против эталона
    /// [`Self::AwbNever`] — разница в паре только от стадии, а не от того, кадром со статистикой или без кончился прогон
    /// (на Adreno эти кадры не обязаны совпадать бит в бит).
    WithoutAwbNever { stage: AblatedStage },
    /// Пол цены: остаются только `Levels` и `Demosaic` — проход читает всю ячейку RAW 2×2 (4 отсчёта на
    /// выходной пиксель), нормализует, сворачивает в RGB и пишет картинку; всё остальное выключено.
    Minimal,
    /// Опыты сессии 16a «слитый проход»: размер группы, сведение AWB, опытная ветка шейдера.
    Tuned(ViewfinderTuning),
}

/// Группа работ для флага `--saturation-workloads` и конфига: имя группы раскрывается в её работы по порядку
/// каталога.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadGroup {
    /// Первые 14 работ сессии 16a: умолчание списка, состав и порядок НЕ меняются.
    Baseline,
    /// Абляции прохода UI: что стоит каждый вид элемента экрана.
    UiAblation,
    /// Абляции видоискателя: что стоит каждая стадия и статистика AWB.
    IspAblation,
    /// Абляции накопления приборов: цена чтения, проекции и записи `atomicAdd`.
    ScopesAblation,
    /// Опыты слияния записей накопления приборов (subgroup, серии в регистре).
    ScopesMerging,
    /// Страницы приборов сверх `baseline` (14r: LUMA WAVEFORM; 14s: гистограмма, CIE).
    ScopesPages,
    /// Опыты над слитым проходом видоискателя (группы, чтение RAW, сведение AWB).
    IspTuning,
    /// Опыты над цепочкой V4 «запас под видео»: форма группы, пробы вместо Menon, отключённые стадии вывода.
    V4Tuning,
    /// Опыты над проявлением снимка (пакет P): высота полосы, форма рабочей группы.
    StillTuning,
    /// Цена вида картинки (14o): продукт против нейтрали, основы тона, колёса и ручки тона вкл/выкл — мс при насыщении.
    LookCost,
    /// Паритет GPU с CPU-эталоном НА ТЕЛЕФОНЕ (14o): худшая ошибка математики против допуска; цена строки не важна.
    LookParity,
    /// Паритет GPU с CPU-эталоном стадии полосок 14t (четыре основы). Отдельная группа: вместе с остальной линейкой
    /// паритета (20 работ) сводка не помещается в одну запись logcat.
    LookParityPrimaries,
    /// Работы на сцене-пробнике (04a): пары «эталон и вариант» видят блики, тени и насыщенные цвета; цена V4 на них.
    SceneProbe,
    /// Налог разреза уровней (`denoise` 05, шаг 0): слитый проход без AWB → видоискатель через плоскость → снова слитый,
    /// чередованием в одном прогоне; пара «плоскость → слитый» и память GPU строк.
    PlaneCut,
    /// Налог разреза ПРОДУКТОВОГО пути со статистикой AWB каждый 4-й кадр (`denoise` 08).
    PlaneCutAwb,
    /// Кандидаты временного слоя на кадре видоискателя 4096×3072 (`denoise` 05, G2): эталон «серия без стадии» →
    /// восемь кандидатов → снова эталон; память GPU и паритет стадии на устройстве у каждой строки-кандидата.
    TemporalViewfinder,
    /// Те же кандидаты на кадре видео 4096×2304 (цепочка V4 со стадией в шве), эталон — V4 на серии без стадии.
    TemporalVideo,
    /// Опыты абляции прохода сложения временного слоя на кадре видоискателя (`denoise` 05, пакет H): что внутри
    /// прохода стоит времени на телефоне; кандидат продукта первым и последним.
    TemporalAblation,
    /// Паритет каждого кандидата временного слоя на устройстве на сцене-пробнике (`denoise` 05, пакет I): денормали
    /// `f16`, пересветы и нули, которых в «натуре» почти нет.
    TemporalProbe,
    /// Опорная память (`denoise` 05c) на кадре видоискателя 4096×3072: чередование с эталоном и прежним `nc16c`,
    /// память GPU, паритет на устройстве и абляции (`anc_np`, `anc_u`).
    TemporalAnchoredViewfinder,
    /// Опорная память (`denoise` 05c) на кадре видео 4K60 V4 4096×2304: чередование с эталоном и прежним `nc16c`,
    /// память GPU, паритет на устройстве и абляции (`anc_np`, `anc_u` — запас слитого пути 07/08).
    TemporalAnchoredVideo,
    /// Совмещение кадров по картинке на GPU (`denoise` 05b): пирамида и два расписания ЛК на 12 Мп и 4K60,
    /// память GPU и паритет с CPU на устройстве.
    MotionAlign,
    /// Одиночные стадии сессии 06 (`hot_pixels` и 3 пространственных кандидата) на видоискателе 12 Мп.
    SpatialViewfinder,
    /// Одиночные стадии сессии 06 на 4K60 V4.
    SpatialVideo,
    /// Связка `HotPixels + Anchored CR5 + Spatial` на видоискателе 12 Мп.
    SpatialPairViewfinder,
    /// Связка `HotPixels + Anchored CR5 + Spatial` на 4K60 V4.
    SpatialPairVideo,
    /// Кандидаты демозаика на 4K60 (сессия 07, вилка DN6).
    DemosaicVideo,
    /// Цена и точность 3D-LUT цветового хвоста на 4K60 (сессия 07, вилка DN6).
    ColorLutVideo,
    /// Полные связки видео 4K60 и видоискателя 12 Мп (`Cell2x2` + демозаик + слитый `3D-LUT` ± шумодав).
    Video4k60Combo,
    /// Слитый шумодав под Adreno 740 (`denoise` 08b): 12 Мп `RAW10 -> FusedDenoiser -> CellImageDn -> ISP` с AWB.
    DenoiseFused,
    /// Быстрые кандидаты слитого шумодава для 60 к/с видоискателя 12 Мп (`Bilinear` + `3×3`, `08b`).
    DenoiseFusedFast,
    /// Слитый шумодав (`denoise` 08b) на 4K60 в форме `16b` (`Cell2x2 + HA + LUT 65³`).
    DenoiseFusedVideo,
    /// Быстрые кандидаты слитого шумодава на 4K60 в форме `16b` (`Bilinear` + `3×3`, `08b`).
    DenoiseFusedVideoFast,
    /// Превью под размер экрана 1080×1440 (`denoise` 08c, решение `218`): `AreaBox` + `K_eff` в `FusedDenoiser`.
    DenoiseScreen,
    /// Постадийное профилирование проходов `FusedDenoiser` + `InlineAlignmentSession` (`denoise` 10a).
    DenoiseProfile,
    /// Постадийный бюджет видеорежимов `1080p` и `4K` с `InlineAlignmentSession` (`denoise` 10b).
    DenoiseVideoModes,
    /// Единая видеоцепочка `16b`: `VideoCrop → FusedDenoiser/FrontPass → VideoFastIsp` (`4K60`, `4K30`, `1080p`).
    VideoChain16b,
    /// Паритет `LogShaper 65³ DualCenterCorner` внутри `VideoFastIsp` по всем 4 основам тона на сцене `Probe`.
    VideoLutParity,
    /// Цена и детерминизм GPU-варпа стабилизации `WarpGrid` внутри `VideoFastIsp` (сессия `07`).
    VideoStab07,
    /// Цена продуктовых областей обработки видео: ровно те поля, что строит поток рендера по режиму (`11a`, `P1`).
    VideoProductAreas,
    /// Цена «сводки шейдера» видео-хвоста: обычный хвост, вариант со сводкой при выключенном заголовке, сетки 4×4 и 16×16
    /// на видеоцепочке `16b` (flight-recorder 01a).
    ShaderSummaryCost,
    /// Цена сводок четырёх стадий шумодава (`denoise_hot`/`denoise_temporal`/`denoise_readout`/`denoise_spatial`) на
    /// видеоцепочке `16b` в 1080p (продуктовый шумодав) и 4K (только временной слой) (flight-recorder 04).
    DenoiseSummaryCost,
}

impl WorkloadGroup {
    /// Все группы.
    pub const ALL: [WorkloadGroup; 42] = [
        Self::Baseline,
        Self::UiAblation,
        Self::IspAblation,
        Self::ScopesAblation,
        Self::ScopesMerging,
        Self::ScopesPages,
        Self::IspTuning,
        Self::V4Tuning,
        Self::StillTuning,
        Self::LookCost,
        Self::LookParity,
        Self::LookParityPrimaries,
        Self::SceneProbe,
        Self::PlaneCut,
        Self::PlaneCutAwb,
        Self::TemporalViewfinder,
        Self::TemporalVideo,
        Self::TemporalAblation,
        Self::TemporalProbe,
        Self::TemporalAnchoredViewfinder,
        Self::TemporalAnchoredVideo,
        Self::MotionAlign,
        Self::SpatialViewfinder,
        Self::SpatialVideo,
        Self::SpatialPairViewfinder,
        Self::SpatialPairVideo,
        Self::DemosaicVideo,
        Self::ColorLutVideo,
        Self::Video4k60Combo,
        Self::DenoiseFused,
        Self::DenoiseFusedFast,
        Self::DenoiseFusedVideo,
        Self::DenoiseFusedVideoFast,
        Self::DenoiseScreen,
        Self::DenoiseProfile,
        Self::DenoiseVideoModes,
        Self::VideoChain16b,
        Self::VideoLutParity,
        Self::VideoStab07,
        Self::VideoProductAreas,
        Self::ShaderSummaryCost,
        Self::DenoiseSummaryCost,
    ];

    /// Имя группы в конфиге и флаге.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::UiAblation => "ui_ablation",
            Self::IspAblation => "isp_ablation",
            Self::ScopesAblation => "scopes_ablation",
            Self::ScopesMerging => "scopes_merging",
            Self::ScopesPages => "scopes_pages",
            Self::IspTuning => "isp_tuning",
            Self::V4Tuning => "v4_tuning",
            Self::StillTuning => "still_tuning",
            Self::LookCost => "look_cost",
            Self::LookParity => "look_parity",
            Self::LookParityPrimaries => "look_parity_primaries",
            Self::SceneProbe => "scene_probe",
            Self::PlaneCut => "plane_cut",
            Self::PlaneCutAwb => "plane_cut_awb",
            Self::TemporalViewfinder => "temporal_vf",
            Self::TemporalVideo => "temporal_video",
            Self::TemporalAblation => "temporal_ablation",
            Self::TemporalProbe => "temporal_probe",
            Self::TemporalAnchoredViewfinder => "temporal_anchored_vf",
            Self::TemporalAnchoredVideo => "temporal_anchored_video",
            Self::MotionAlign => "motion_align",
            Self::SpatialViewfinder => "spatial_vf",
            Self::SpatialVideo => "spatial_video",
            Self::SpatialPairViewfinder => "spatial_pair_vf",
            Self::SpatialPairVideo => "spatial_pair_video",
            Self::DemosaicVideo => "demosaic_video",
            Self::ColorLutVideo => "color_lut_video",
            Self::Video4k60Combo => "video_4k60_combo",
            Self::DenoiseFused => "denoise_fused",
            Self::DenoiseFusedFast => "denoise_fused_fast",
            Self::DenoiseFusedVideo => "denoise_fused_video",
            Self::DenoiseFusedVideoFast => "denoise_fused_video_fast",
            Self::DenoiseScreen => "denoise_screen",
            Self::DenoiseProfile => "denoise_profile",
            Self::DenoiseVideoModes => "denoise_video_modes",
            Self::VideoChain16b => "video_chain_16b",
            Self::VideoLutParity => "video_lut_parity",
            Self::VideoStab07 => "video_stab_07",
            Self::VideoProductAreas => "video_product_areas",
            Self::ShaderSummaryCost => "shader_summary_cost",
            Self::DenoiseSummaryCost => "denoise_summary_cost",
        }
    }

    /// Пишет ли строка результата память GPU работ группы (`gpu_memory_mib`). Перебор исчерпывающий: группа
    /// кандидатов шумодава обязана явно сказать «да» (память — часть ворот цены), прежние группы — «нет» (их строка
    /// результата и бюджет не меняются).
    pub const fn reports_gpu_memory(self) -> bool {
        match self {
            Self::PlaneCut
            | Self::PlaneCutAwb
            | Self::TemporalViewfinder
            | Self::TemporalVideo
            | Self::TemporalAnchoredViewfinder
            | Self::TemporalAnchoredVideo
            | Self::MotionAlign
            | Self::SpatialViewfinder
            | Self::SpatialVideo
            | Self::SpatialPairViewfinder
            | Self::SpatialPairVideo
            | Self::DemosaicVideo
            | Self::ColorLutVideo
            | Self::Video4k60Combo
            | Self::DenoiseFused
            | Self::DenoiseFusedFast
            | Self::DenoiseFusedVideo
            | Self::DenoiseFusedVideoFast
            | Self::DenoiseScreen
            | Self::DenoiseProfile
            | Self::DenoiseVideoModes
            | Self::VideoChain16b
            | Self::VideoLutParity
            | Self::VideoStab07
            | Self::VideoProductAreas
            | Self::ShaderSummaryCost
            | Self::DenoiseSummaryCost => true,
            Self::Baseline
            | Self::UiAblation
            | Self::IspAblation
            | Self::ScopesAblation
            | Self::ScopesMerging
            | Self::ScopesPages
            | Self::IspTuning
            | Self::V4Tuning
            | Self::StillTuning
            | Self::LookCost
            | Self::LookParity
            | Self::LookParityPrimaries
            | Self::SceneProbe
            | Self::TemporalAblation
            | Self::TemporalProbe => false,
        }
    }

    /// Группа по имени (`None` — это не имя группы, возможно, имя отдельной работы).
    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }
}

/// Что за работа стоит за именем каталога.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "work", rename_all = "snake_case")]
pub enum WorkloadKind {
    /// Слитый проход видоискателя на RAW10 продуктового размера.
    Viewfinder { variant: ViewfinderVariant },
    /// Цветовой прибор.
    Scopes { shape: ScopeShape, input: ScopeInputKind },
    /// Цветовой прибор с урезанным накоплением (диагностика цены).
    ScopesAblated { shape: ScopeShape, ablation: ScopeAblation },
    /// Только компоновщик (картинка видоискателя в цель экрана).
    Compositor,
    /// Компоновщик + рендер UI настоящего экрана камеры.
    Display {
        screen: DisplayScreen,
        rhythm: BackdropRhythm,
        /// Какие элементы списка рисования остаются (абляции; продукт — [`DrawFilter::All`]).
        filter: DrawFilter,
    },
    /// Стенд V4: цепочка запаса под видео на кадре 4096×2304 без шумодава.
    HeadroomV4,
    /// Стенд V4 с опытными настройками (форма группы, пробы, отключённые стадии): цена, не картинка.
    HeadroomV4Tuned(HeadroomExperiment),
    /// Проявление снимка целиком.
    Still,
    /// Проявление снимка с опытными настройками (группа `still_tuning`).
    StillTuned { tuning: StillTuning },
    /// Слитый проход видоискателя с видом `look`, построенным из рецепта продукта (группа `look_cost`).
    ViewfinderLook { look: MeasuredLook },
    /// Работа группы `look_parity`: слитый проход с видом `look` (цена строки не важна) и паритет с CPU-эталоном на
    /// синтетических сценах с теми же параметрами.
    LookParity { look: ParityLook },
    /// Видоискатель через нормированную плоскость (`denoise` 05): передний проход → [стадия] → видоискатель из
    /// плоскости на кадре 4096×3072, без статистики AWB. Со стадией — серия кадров и детерминированный отпечаток.
    PlaneViewfinder { stage: StageChoice },
    /// Продуктовый разделённый видоискатель со статистикой AWB (`denoise` 08): `ViewfinderFrontPass` →
    /// `ViewfinderIsp::record_from_cleaned_mosaic`.
    ProductSplitViewfinder,
    /// Член налога разреза с виньетированием, выключенным В ПАРАМЕТРАХ кадра (`denoise` 05, пакет I): тот же слитый
    /// проход без AWB или тот же путь через плоскость без стадии, что у строк `plane_cut_*`, но карта теней не
    /// применяется ни в слитом проходе (раз на ячейку 2×2), ни в переднем проходе (раз на отсчёт). Разность пар «с
    /// картой» и «без карты» отделяет цену разреза от цены обхода карты по каждому отсчёту.
    PlaneCutUnshaded { path: PlaneCutPath },
    /// Стенд V4 со стадией в шве над мозаикой (кадр 4096×2304). Со стадией-кандидатом или «без стадии на серии» —
    /// серия кадров и детерминированный отпечаток; [`StageChoice::NoStage`] — то же, что [`Self::HeadroomV4`].
    HeadroomV4WithStage { stage: StageChoice },
    /// GPU-совмещение кадров по картинке (`denoise` 05b).
    MotionAlign {
        resolution: MotionAlignResolution,
        variant: MotionAlignVariant,
    },
    /// Прямой RAW -> CellImageDn видоискатель сессии `08b`: только разделённый `CellImageDn` или слитый `FusedDenoiser`.
    FusedRawViewfinder { mode: FusedViewfinderBenchMode },
    /// Превью под размер экрана 1080×1440 (сессия `08c`, решение `218`): `AreaBox` + `K_eff` в `FusedDenoiser`.
    ScreenPreviewViewfinder { mode: FusedViewfinderBenchMode },
    /// Постадийное профилирование живого шумодава + встроенного GPU-совмещения (сессия `10a`).
    DenoiseProfile { variant: DenoiseProfileVariant },
    /// Единая видеоцепочка `16b`: `VideoCrop` + `FusedDenoiser`/`FrontPass` + `VideoFastIsp`.
    VideoChain16b {
        grid: VideoChainBenchGrid,
        stab_margin_cells: (u32, u32),
        denoise: VideoChainBenchDenoise,
        tone_base: VideoChainBenchToneBase,
        color_mode: VideoChainBenchColorMode,
    },
    /// Единая видеоцепочка `16b` с выбранными режимами сводок (`shader_summary_cost`, flight-recorder 01a, и
    /// `denoise_summary_cost`, 04): те же стадии, что у [`Self::VideoChain16b`] без запаса стабилизации и варпа, плюс
    /// сводки хвоста, уровней и стадий шумодава.
    VideoChainSummary {
        grid: VideoChainBenchGrid,
        denoise: VideoChainBenchDenoise,
        tail_summary: BenchTailSummary,
        front_summary: BenchFrontSummary,
        denoise_summary: BenchDenoiseSummary,
    },
    /// Единая видеоцепочка с GPU-варпом стабилизации `WarpGrid` (`video_stab_07`).
    VideoStab07 {
        grid: VideoChainBenchGrid,
        denoise: VideoChainBenchDenoise,
        tone_base: VideoChainBenchToneBase,
        color_mode: VideoChainBenchColorMode,
        warp: VideoChainBenchWarp,
    },
}

/// Профиль сетки `WarpGrid` для группы `video_stab_07`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoChainBenchWarp {
    /// Варп отключён (базовая выборка центра).
    Off,
    /// Режим `Action` (`4K60`, небольшой сдвиг + rolling shutter).
    Action,
    /// `4K Horizon Leveling` с `FixedScale 1.32×` (±31°, решение `2B`).
    Horizon4kLeveling,
    /// `1080p60 360° Horizon Lock` (сильный крен 35° на полном поле `4:3`).
    Horizon1080p360Lock,
    /// «До» пакета `P1` сессии `11a`: режим без стабилизации с прежним запасом `64×72` ячеек поверх окна 1.0×.
    LegacyProductOff,
    /// Продуктовая область без стабилизации: окно 1.0× по сетке цифрового зума, поле — окно с каймой (`11a`).
    ProductOff,
    /// Продуктовая область `4K` на `50/60 к/с` без стабилизации («точка в точку»): окно ровно в пиксели файла,
    /// варпа нет (кадр без ресэмплинга), поле — окно с каймой `8` px (`P1b`).
    ProductOffPixelExact,
    /// Продуктовая область `Standard`: окно кропа `1.08×`, поле режима (`11a`).
    ProductStandard,
    /// Продуктовая область `Action`: окно кропа `1.18×`, поле режима (`11a`).
    ProductAction,
    /// Продуктовая область `Horizon Leveling` в 4K (кроп `1.32×`, крен 25°, поле — весь сенсор) (`11a`).
    ProductHorizon4kLeveling,
    /// Продуктовая область `360° Horizon Lock` в 1080p/720p (крен 35°, поле — квадрат по короткой стороне) (`11a`).
    ProductHorizon360Lock,
}

/// Сэмплер временной истории для каталога `denoise_fused` (без зависимости от GPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FusedTemporalBenchSampler {
    CatmullRom,
    Bilinear,
}

impl FusedTemporalBenchSampler {
    /// Переводит выбор каталога в [`denoise_model::HistorySampler`].
    pub const fn into_model(self) -> denoise_model::HistorySampler {
        match self {
            Self::CatmullRom => denoise_model::HistorySampler::CatmullRom,
            Self::Bilinear => denoise_model::HistorySampler::Bilinear,
        }
    }
}

/// Пространственный режим для каталога (без зависимости от GPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FusedSpatialBenchMode {
    Off,
    Bilateral5x5,
    ChromaOnlyHalfRes,
    Bilateral3x3,
    ChromaOnlyHalfRes3x3,
}

impl FusedSpatialBenchMode {
    /// Переводит выбор каталога в [`denoise_model::FusedSpatialMode`].
    pub const fn into_model(self) -> denoise_model::FusedSpatialMode {
        match self {
            Self::Off => denoise_model::FusedSpatialMode::Off,
            Self::Bilateral5x5 => denoise_model::FusedSpatialMode::Bilateral5x5,
            Self::ChromaOnlyHalfRes => denoise_model::FusedSpatialMode::ChromaOnlyHalfRes,
            Self::Bilateral3x3 => denoise_model::FusedSpatialMode::Bilateral3x3,
            Self::ChromaOnlyHalfRes3x3 => denoise_model::FusedSpatialMode::ChromaOnlyHalfRes3x3,
        }
    }
}

/// Вариант прямого `CellImageDn`-пути видоискателя (`denoise_fused`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "fused_mode", rename_all = "snake_case")]
pub enum FusedViewfinderBenchMode {
    SplitCellOnly,
    Fused {
        sampler: FusedTemporalBenchSampler,
        spatial: FusedSpatialBenchMode,
    },
}

/// Какой путь видоискателя у члена налога разреза без виньетирования ([`WorkloadKind::PlaneCutUnshaded`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaneCutPath {
    /// Слитый проход без статистики AWB (как `plane_cut_fused`).
    Fused,
    /// Передний проход в плоскость + видоискатель из плоскости, без стадии (как `plane_cut_plane`).
    Plane,
}

/// На какой синтетической сцене идёт работа (сессия 04a, находка аудита S1-02). Каталог только НАЗЫВАЕТ сцену; что в
/// ней нарисовано, решает владелец содержимого — `isp_vulkan::saturation::SceneContent`, а перевод «имя → содержимое»
/// и отказ для вида работы, который такую сцену не умеет, — исполнитель (`gpu_executor::scene_choice`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchScene {
    /// Сцена, которую вид работы строит сам, как до 04a: видоискатель, V4 и снимок — «натура» по умолчанию работы,
    /// приборы — свой вход ([`ScopeInputKind`]), показ — список рисования экрана. Отпечатки прежних работ не меняются.
    KindDefault,
    /// Сцена-пробник: рампа от чёрного до пересвета, насыщенные круги, шахматка — весь диапазон входа ISP. На ней пара
    /// «эталон и вариант» видит блики, тени и насыщенные цвета, которых в «натуре» нет.
    Probe,
}

/// Строка каталога.
#[derive(Debug, Clone, Copy)]
pub struct CatalogEntry {
    /// Имя для конфига и флага `--saturation-workloads`.
    pub name: &'static str,
    pub kind: WorkloadKind,
    /// На какой сцене идёт работа (у почти всех — [`BenchScene::KindDefault`]).
    pub scene: BenchScene,
    /// В какую группу входит работа.
    pub group: WorkloadGroup,
    /// Что мерит работа (одна строка для справки и ошибок).
    pub summary: &'static str,
}

const fn scopes(shape: ScopeShape, input: ScopeInputKind) -> WorkloadKind {
    WorkloadKind::Scopes { shape, input }
}

const fn scopes_ablated(shape: ScopeShape, ablation: ScopeAblation) -> WorkloadKind {
    WorkloadKind::ScopesAblated { shape, ablation }
}

const fn display(screen: DisplayScreen, rhythm: BackdropRhythm) -> WorkloadKind {
    WorkloadKind::Display {
        screen,
        rhythm,
        filter: DrawFilter::All,
    }
}

/// Кадр показа с фоном «новый кадр каждый кадр» и отфильтрованным списком рисования (абляция).
const fn ablated_display(screen: DisplayScreen, filter: DrawFilter) -> WorkloadKind {
    WorkloadKind::Display {
        screen,
        rhythm: BackdropRhythm::NewFrameEveryFrame,
        filter,
    }
}

const fn viewfinder(variant: ViewfinderVariant) -> WorkloadKind {
    WorkloadKind::Viewfinder { variant }
}

const fn tuned(tuning: ViewfinderTuning) -> WorkloadKind {
    viewfinder(ViewfinderVariant::Tuned(tuning))
}

const fn without(stage: AblatedStage) -> WorkloadKind {
    viewfinder(ViewfinderVariant::Without { stage })
}

/// Все работы стенда в порядке прогона по умолчанию.
/// Таблицы групп в порядке каталога. Строки каждой группы лежат в своём модуле (`catalog/<группа>.rs`): каталог
/// растёт с каждым опытом, а один файл на все группы перерос предел размера модуля.
const GROUP_TABLES: [&[CatalogEntry]; 41] = [
    baseline::ENTRIES,
    ui_ablation::ENTRIES,
    isp_ablation::ENTRIES,
    scopes_ablation::ENTRIES,
    scopes_merging::ENTRIES,
    scopes_pages::ENTRIES,
    isp_tuning::ENTRIES,
    v4_tuning::ENTRIES,
    still_tuning::ENTRIES,
    look_cost::ENTRIES,
    look_parity::ENTRIES,
    scene_probe::ENTRIES,
    plane_cut::ENTRIES,
    plane_cut_awb::ENTRIES,
    temporal_candidates::VIEWFINDER_ENTRIES,
    temporal_candidates::VIDEO_ENTRIES,
    temporal_ablation::ENTRIES,
    temporal_probe::ENTRIES,
    temporal_anchored::VIEWFINDER_ENTRIES,
    temporal_anchored::VIDEO_ENTRIES,
    motion_align::ENTRIES,
    spatial_candidates::VIEWFINDER_ENTRIES,
    spatial_candidates::VIDEO_ENTRIES,
    spatial_pairs::VIEWFINDER_ENTRIES,
    spatial_pairs::VIDEO_ENTRIES,
    demosaic_video::ENTRIES,
    color_lut_video::ENTRIES,
    video_4k60_combo::ENTRIES,
    denoise_fused::ENTRIES,
    denoise_fused_fast::ENTRIES,
    denoise_fused_video::ENTRIES,
    denoise_fused_video_fast::ENTRIES,
    denoise_screen::ENTRIES,
    denoise_profile::ENTRIES,
    denoise_video_modes::ENTRIES,
    video_chain_16b::ENTRIES,
    video_lut_parity::ENTRIES,
    video_stab_07::ENTRIES,
    video_product_areas::ENTRIES,
    shader_summary_cost::ENTRIES,
    denoise_summary_cost::ENTRIES,
];

/// Все работы каталога в порядке каталога (группа за группой).
pub fn entries() -> impl Iterator<Item = &'static CatalogEntry> {
    GROUP_TABLES.iter().flat_map(|table| table.iter())
}

/// Имя в каталоге нет.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("неизвестная работа стенда насыщения {name:?}; доступны: {available}")]
pub struct UnknownWorkload {
    pub name: String,
    /// Имена каталога через запятую (для сообщения).
    pub available: String,
}

/// Строка каталога по имени.
pub fn find_entry(name: &str) -> Result<&'static CatalogEntry, UnknownWorkload> {
    entries()
        .find(|entry| entry.name == name)
        .ok_or_else(|| UnknownWorkload {
            name: name.to_owned(),
            available: entries()
                .map(|entry| entry.name)
                .chain(WorkloadGroup::ALL.map(WorkloadGroup::name))
                .collect::<Vec<_>>()
                .join(", "),
        })
}

/// Имена ВСЕХ работ каталога в порядке каталога (не умолчание: умолчание — [`baseline_names`]).
pub fn all_names() -> Vec<String> {
    entries().map(|entry| entry.name.to_owned()).collect()
}

/// Работы группы в порядке каталога.
pub fn group_entries(group: WorkloadGroup) -> Vec<&'static CatalogEntry> {
    entries().filter(|entry| entry.group == group).collect()
}

/// Имена работ группы `baseline` в порядке прогона: умолчание списка в конфиге. Новые работы каталога (абляции)
/// умолчание НЕ расширяют.
pub fn baseline_names() -> Vec<String> {
    group_entries(WorkloadGroup::Baseline)
        .into_iter()
        .map(|entry| entry.name.to_owned())
        .collect()
}

/// Раскрывает имя из конфига или флага: имя группы — в её работы, имя работы — в неё одну.
pub fn expand_name(name: &str) -> Result<Vec<&'static CatalogEntry>, UnknownWorkload> {
    match WorkloadGroup::by_name(name) {
        Some(group) => Ok(group_entries(group)),
        None => find_entry(name).map(|entry| vec![entry]),
    }
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
