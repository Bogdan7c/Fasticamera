//! Опыты над цепочкой V4 (стенд «запас под видео»): форма группы, кандидаты демозаика, передние уровни
//! `Cell2x2`, 3D-LUT хвоста цвета (`LogShaperLut`), слитый выход `FusedDirect`, а также отключения/макеты 16a.
//!
//! Это ДАННЫЕ каталога ([`HeadroomExperiment`]), GPU они не знают: в настройки работы их превращает
//! `headroom_variant::apply` и `gpu_executor::demosaic_work`. Продукт ничего из этого не использует.

use serde::Serialize;

use super::bench_stage::BenchStageId;
use super::viewfinder_tuning::WorkgroupShape;

/// Чем заменены проходы Menon (зеркало `isp_vulkan::quality::DemosaicVariant`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DemosaicChoice {
    /// Настоящие проходы Menon 2007 (восемь).
    Real,
    /// Однопроходный билинейный 3×3.
    Bilinear,
    /// Однопроходный направленный Hamilton–Adams 5×5.
    HamiltonAdams,
    /// Полная направленная яркость G_full + половинная цветоразность.
    HalfResGuided,
    /// Пустые проходы: цена запуска групп и барьеров.
    ProbeEmpty,
    /// Те же чтения и записи плоскостей f32, без математики.
    ProbeCopyF32,
    /// Те же чтения и записи, но отсчёты 16-битные (трафик вдвое меньше).
    ProbeCopyHalf,
}

/// Передний проход уровней и баланса (зеркало `isp_vulkan::quality::LevelsVariant`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelsChoice {
    /// Поотсчётная выборка карты виньетирования (продукт).
    PerSample,
    /// По ячейкам 2×2 с одной выборкой карты на ячейку.
    Cell2x2,
}

/// Размер куба 3D-LUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LutSizeChoice {
    Grid33,
    Grid65,
}

/// Схема учёта белого точки карты виньетирования в 3D-LUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LutWhiteChoice {
    SingleCenter,
    DualCenterCorner,
}

/// Режим цветового хвоста на выходе (зеркало `isp_vulkan::quality::OutputColorTail`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorTailChoice {
    /// Точный попиксельный расчёт формул (продукт).
    Exact,
    /// Запечённая 3D-LUT с логарифмическим шейпером `ALLOCATION_LG2`.
    LogShaperLut { size: LutSizeChoice, white: LutWhiteChoice },
}

/// Связь демозаика и выхода (зеркало `isp_vulkan::quality::DemosaicOutputCoupling`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CouplingChoice {
    SeparatePlanes,
    FusedDirect,
}

/// Размер кадра для замера V4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadroomFrameSize {
    /// Видео 16:9 4K60 (`4096×2304`, основное умолчание V4).
    Video4k60,
    /// Видоискатель 4:3 12 Мп (`4096×3072`).
    Viewfinder12Mp,
}

/// Отключённые стадии вывода (зеркало `isp_vulkan::quality::OutputStageSkips`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct OutputSkipChoice {
    pub camera_matrix: bool,
    pub tone_base: bool,
    pub look: bool,
    pub output_gamut: bool,
    pub oetf: bool,
}

impl OutputSkipChoice {
    /// Всё включено, как в продукте.
    pub const NONE: Self = Self {
        camera_matrix: false,
        tone_base: false,
        look: false,
        output_gamut: false,
        oetf: false,
    };
}

/// Как выбирается модель основы тона на выходе (зеркало `isp_vulkan::quality::OutputToneModel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneModelChoice {
    /// Читается из блока основы на лету (продукт): в шейдере живут все модели.
    Dynamic,
    /// Пайплайн собран только под AgX.
    AgxOnly,
}

/// Макет перепроекции стабилизатора (зеркало `isp_vulkan::quality::StabilizerMock`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizerChoice {
    /// Нет макета.
    Off,
    /// Перепроекция слита с проходом вывода.
    MergedWithOutput,
}

/// Набор опытных настроек поверх продуктовой цепочки V4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct HeadroomExperiment {
    /// Размер кадра (4K60 или 12 Мп).
    pub frame_size: HeadroomFrameSize,
    /// Размер группы всех проходов (`None` — продуктовый 128×2).
    pub workgroup: Option<WorkgroupShape>,
    /// Что стоит на месте проходов демозаика.
    pub demosaic: DemosaicChoice,
    /// Передний проход уровней.
    pub levels: LevelsChoice,
    /// Цветовой хвост.
    pub color_tail: ColorTailChoice,
    /// Связь демозаика и выхода.
    pub coupling: CouplingChoice,
    /// Необязательная пространственная стадия над мозаикой (`sp_bil`, `sp_chalf` и т.п.).
    pub spatial_stage: Option<BenchStageId>,
    /// Какие стадии вывода выключены.
    pub output_skips: OutputSkipChoice,
    /// Как выбирается модель основы тона на выходе.
    pub tone_model: ToneModelChoice,
    /// Макет перепроекции стабилизатора в выводе.
    pub stabilizer: StabilizerChoice,
}

impl HeadroomExperiment {
    /// Продукт без изменений.
    pub const PRODUCT: Self = Self {
        frame_size: HeadroomFrameSize::Video4k60,
        workgroup: None,
        demosaic: DemosaicChoice::Real,
        levels: LevelsChoice::PerSample,
        color_tail: ColorTailChoice::Exact,
        coupling: CouplingChoice::SeparatePlanes,
        spatial_stage: None,
        output_skips: OutputSkipChoice::NONE,
        tone_model: ToneModelChoice::Dynamic,
        stabilizer: StabilizerChoice::Off,
    };

    /// Выбрать размер кадра (4K60 или 12 Мп).
    pub const fn frame_size(self, frame_size: HeadroomFrameSize) -> Self {
        Self { frame_size, ..self }
    }

    /// Изменить размер группы.
    pub const fn workgroup(self, x: u32, y: u32) -> Self {
        Self {
            workgroup: Some(WorkgroupShape { x, y }),
            ..self
        }
    }

    /// Заменить демозаик.
    pub const fn demosaic(self, demosaic: DemosaicChoice) -> Self {
        Self { demosaic, ..self }
    }

    /// Выбрать передний проход уровней.
    pub const fn levels(self, levels: LevelsChoice) -> Self {
        Self { levels, ..self }
    }

    /// Выбрать цветовой хвост (точный или 3D-LUT).
    pub const fn color_tail(self, color_tail: ColorTailChoice) -> Self {
        Self { color_tail, ..self }
    }

    /// Выбрать связь демозаика и выхода.
    pub const fn coupling(self, coupling: CouplingChoice) -> Self {
        Self { coupling, ..self }
    }

    /// Подставить стадию над мозаикой между уровнями и демозаиком.
    pub const fn spatial(self, id: BenchStageId) -> Self {
        Self {
            spatial_stage: Some(id),
            ..self
        }
    }

    /// Выключить стадию тона на выходе / выбрать модель.
    pub const fn tone_model(self, tone_model: ToneModelChoice) -> Self {
        Self { tone_model, ..self }
    }

    /// Включить макет перепроекции стабилизатора.
    pub const fn stabilizer(self, stabilizer: StabilizerChoice) -> Self {
        Self { stabilizer, ..self }
    }

    /// Выключить стадии вывода.
    pub const fn skip_output(self, output_skips: OutputSkipChoice) -> Self {
        Self { output_skips, ..self }
    }
}
