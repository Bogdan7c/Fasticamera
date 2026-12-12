//! «Сводка шейдера» уровней (flight-recorder 01a, стадия `front_levels`, решение владельца FR22): словарь стадии и
//! общий для двух проходов владелец буферов сводки и учёта ожидающих сводок слотов.
//!
//! Сводку «уровней» (чёрный, виньетирование, баланс белого) отдают ОБА прохода, которые эту работу делают:
//! * передний проход видоискателя ([`super::ViewfinderFrontPass`], шумодав выключен) — источник
//!   [`FrontLevelsProducer::FrontPass`];
//! * первый проход слитого шумодава (`denoise-vulkan`, шумодав включён) — [`FrontLevelsProducer::DenoisePack`].
//!
//! Механизм (зоны, буфер, барьеры, чтение) — `gpu_vulkan::shader_summary`; смысл пяти полей — шейдерный заголовок
//! `front_levels_summary.glsl`. Здесь — то, что не зависит от проходов:
//! * имена полей ([`FRONT_LEVELS_SUMMARY_FIELD_NAMES`]) — единственный источник правды для обоих проходов;
//! * явный выбор кадра ([`FrontSummary`]) вместо `bool`/`Option`: `Off` — прежний путь без единого изменения;
//! * вариант и единица записи журнала ([`FrontLevelsVariant`], [`FrontLevelsUnit`]);
//! * [`FrontLevelsSummaryBuffers`] — буферы по слотам + вариант ожидающей сводки;
//! * защита от переполнения `u32` ([`FrontLevelsSummaryBuffers::plan`]).
//!
//! # Почему словарь лежит здесь
//! `denoise-vulkan` уже зависит от `isp-vulkan` (передний проход — часть его входа), а `isp-vulkan` владеет
//! шейдерным заголовком и работой над уровнями; обратной зависимости нет, поэтому новая граница крейтов не нужна.
//!
//! # Инварианты
//! * сводка не меняет картинку: это отдельные пайплайны-близнецы, включаются выбором варианта;
//! * ожидающая сводка слота не переживает кадр без сводки, не отправленный сабмит и повторную запись слота;
//! * сетка, в которой сумма поля могла бы переполнить `u32`, отвергается ДО записи команд.

use ash::vk;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::shader_summary::{
    GroupCount2d, ShaderSummaryBuffers, SummaryActivation, SummaryCollect, SummaryDispatchShape, SummaryError,
    SummaryFields, SummaryGrid, SummaryReadout, SummaryZoneMap, UnitExtent,
};

use crate::viewfinder::preview_grid::PreviewSamplingMode;

/// Имена пяти полей сводки уровней по порядку полей шейдера (`front_levels_summary.glsl`, там же — определения).
pub const FRONT_LEVELS_SUMMARY_FIELD_NAMES: &[&str] = &[
    "sensor_clipped_cells",
    "below_black_cells",
    "wb_clipped_cells",
    "level_q1023_sum",
    "shading_gain_q256_sum",
];

/// Наибольший вклад одной ячейки в одно поле: у яркости — 1023, у усиления виньетирования — потолок шейдера
/// `FRONT_LEVELS_SHADING_GAIN_Q256_CAP` (усиление 16×). Зеркало `FRONT_LEVELS_MAX_CELL_CONTRIBUTION` в шейдере: по нему
/// проверяется, что сумма по зоне помещается в `u32`.
const MAX_CELL_CONTRIBUTION: u64 = 4096;

/// Как кадр пишет сводку уровней. Явный выбор вместо `bool`/`Option`: `Off` — ровно прежний путь и прежние пайплайны.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontSummary {
    /// Сводки нет: обычные пайплайны, ничего не пишется и не читается. Несобранный результат прошлого кадра слота
    /// сбрасывается (не достанется этому кадру).
    Off,
    /// Сводка включена: близнец со сводкой, сетка зон `grid` (урезается до числа рабочих групп).
    Collect(SummaryGrid),
    /// Только для стенда замера: близнец со сводкой, но заголовок буфера обнулён — шейдер не делает ничего. Меряет цену
    /// «переключателя внутри одного шейдера». Собирать нечего ([`FrontLevelsCollect::NothingPending`]).
    VariantWithSummaryDisabled,
}

/// Какой проход записал сводку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrontLevelsProducer {
    /// Передний проход видоискателя (шумодав выключен).
    FrontPass,
    /// Первый проход слитого шумодава (шумодав включён).
    DenoisePack,
}

/// Как проход читает источник: 1:1 или area-box уменьшение под экран.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrontLevelsSampling {
    /// Чтение ячеек 1:1.
    Native,
    /// Area-box усреднение по боксу источника.
    Area,
}

impl FrontLevelsSampling {
    /// Режим выборки сетки превью → режим сводки.
    pub fn of_preview(sampling: PreviewSamplingMode) -> Self {
        match sampling {
            PreviewSamplingMode::Native1x1 => Self::Native,
            PreviewSamplingMode::AreaBox { .. } => Self::Area,
        }
    }
}

/// Вариант прохода, в котором записан кадр (имя уходит в запись журнала).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrontLevelsVariant {
    /// Какой проход.
    pub producer: FrontLevelsProducer,
    /// Как он читал источник.
    pub sampling: FrontLevelsSampling,
}

impl FrontLevelsVariant {
    /// Имя варианта в журнале: `front_pass_native`, `front_pass_area`, `denoise_pack_native`, `denoise_pack_area`.
    pub const fn name(self) -> &'static str {
        match (self.producer, self.sampling) {
            (FrontLevelsProducer::FrontPass, FrontLevelsSampling::Native) => "front_pass_native",
            (FrontLevelsProducer::FrontPass, FrontLevelsSampling::Area) => "front_pass_area",
            (FrontLevelsProducer::DenoisePack, FrontLevelsSampling::Native) => "denoise_pack_native",
            (FrontLevelsProducer::DenoisePack, FrontLevelsSampling::Area) => "denoise_pack_area",
        }
    }
}

/// Единица зон сводки уровней.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontLevelsUnit {
    /// Ячейка 2×2 выхода прохода.
    Cell,
}

impl FrontLevelsUnit {
    /// Имя единицы в журнале.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cell => "cell",
        }
    }
}

/// Описание собранной сводки: по какой карте зон читать слова и каким проходом они записаны.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontLevelsSummaryInfo {
    /// Карта зон (эффективная сетка + прямоугольники в ячейках выхода).
    pub zone_map: SummaryZoneMap,
    /// Вариант прохода кадра.
    pub variant: FrontLevelsVariant,
    /// Единица зон.
    pub unit: FrontLevelsUnit,
}

/// Итог сбора сводки уровней слота.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontLevelsCollect {
    /// Сводка прочитана в приёмник.
    Ready(FrontLevelsSummaryInfo),
    /// В слоте нет ожидающей сводки (кадр без сводки, уже собрана, отброшена, не отправлена). Приёмник не тронут.
    NothingPending,
}

/// Какими пайплайнами проход исполняет кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontLevelsFlavor {
    /// Обычные пайплайны.
    Plain,
    /// Близнецы со сводкой.
    SummaryTwin,
}

/// Что кадр делает со сводкой: решается ДО записи команд ([`FrontLevelsSummaryBuffers::plan`]), исполняется вокруг
/// dispatch прохода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontLevelsPlan {
    /// Обычные пайплайны, сводки нет.
    Plain,
    /// Близнец со сводкой.
    Twin {
        /// Что записать в заголовок буфера.
        activation: SummaryActivation,
        /// Вариант прохода кадра.
        variant: FrontLevelsVariant,
    },
}

impl FrontLevelsPlan {
    /// Какие пайплайны исполняют кадр.
    pub fn flavor(&self) -> FrontLevelsFlavor {
        match self {
            Self::Plain => FrontLevelsFlavor::Plain,
            Self::Twin { .. } => FrontLevelsFlavor::SummaryTwin,
        }
    }
}

/// Форма dispatch прохода в ячейках выхода: по ней строится карта зон и проверяется переполнение.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontLevelsDispatch {
    /// Размер выхода прохода, ячейки (по X, по Y).
    pub output_cells: (u32, u32),
    /// Размер рабочей группы, ячейки (по X, по Y).
    pub local_cells: (u32, u32),
    /// Как проход читает источник.
    pub sampling: FrontLevelsSampling,
}

/// Ошибка сводки уровней. Причины различимы: вызывающий отличает «двойники не построены» от «неверный запрос» и от
/// «Vulkan отказал».
#[derive(Debug, thiserror::Error)]
pub enum FrontLevelsSummaryError {
    /// Сводка запрошена, но пайплайны-близнецы и буферы не построены (или для этой конфигурации их не бывает).
    #[error("сводка уровней запрошена, но её пайплайны не построены: {hint}")]
    NotBuilt {
        /// Что сделать (имя метода-строителя).
        hint: &'static str,
    },
    /// Близнецы есть только у ячейкового выхода `CellImageDn` и без внешней стадии шума.
    #[error("сводка уровней не поддерживается этой конфигурацией: {reason}")]
    UnsupportedConfig {
        /// Что именно не поддерживается.
        reason: &'static str,
    },
    /// Рабочая группа меньше числа полей: поле `i` сбрасывает нить `i`.
    #[error("рабочая группа {x}×{y} меньше числа полей сводки уровней ({fields})")]
    WorkgroupTooSmall {
        /// Размер группы по X.
        x: u32,
        /// Размер группы по Y.
        y: u32,
        /// Число полей.
        fields: usize,
    },
    /// Сумма поля в самой большой зоне могла бы переполнить 32 бита.
    #[error(
        "сетка сводки уровней {columns}×{rows} слишком крупна для выхода {width}×{height} ячеек: зона до {zone_cells} \
         ячеек, сумма не поместится в 32 бита"
    )]
    GridTooCoarse {
        /// Колонок эффективной сетки.
        columns: u32,
        /// Строк эффективной сетки.
        rows: u32,
        /// Ширина выхода, ячейки.
        width: u32,
        /// Высота выхода, ячейки.
        height: u32,
        /// Ячеек в самой большой зоне.
        zone_cells: u64,
    },
    /// Ошибка механизма сводки (неверная сетка или форма, слот вне кольца, Vulkan).
    #[error(transparent)]
    Summary(#[from] SummaryError),
}

impl FrontLevelsSummaryError {
    /// Ошибка Vulkan, если причина — она (вызывающие слои отображают её в свой тип отдельно от «неверного входа»).
    pub fn into_gpu_error(self) -> Result<GpuError, Self> {
        match self {
            Self::Summary(SummaryError::Gpu(gpu)) => Ok(gpu),
            other => Err(other),
        }
    }
}

/// Число нитей рабочей группы, не меньшее которого требует сводка (поле `i` сбрасывает нить `i`).
pub fn check_workgroup_fits_fields(local_x: u32, local_y: u32) -> Result<(), FrontLevelsSummaryError> {
    let invocations = u64::from(local_x) * u64::from(local_y);
    if invocations < FRONT_LEVELS_SUMMARY_FIELD_NAMES.len() as u64 {
        return Err(FrontLevelsSummaryError::WorkgroupTooSmall {
            x: local_x,
            y: local_y,
            fields: FRONT_LEVELS_SUMMARY_FIELD_NAMES.len(),
        });
    }
    Ok(())
}

/// Буферы сводки уровней по слотам кадров и вариант ожидающей сводки каждого слота. Один владелец на проход.
pub struct FrontLevelsSummaryBuffers {
    buffers: ShaderSummaryBuffers,
    producer: FrontLevelsProducer,
    /// Вариант ожидающей сводки слота (параллельно `ShaderSummaryBuffers::is_pending`).
    pending_variant: Vec<Option<FrontLevelsVariant>>,
}

impl std::fmt::Debug for FrontLevelsSummaryBuffers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "FrontLevelsSummaryBuffers({:?}, {:?})",
            self.producer, self.buffers
        )
    }
}

impl FrontLevelsSummaryBuffers {
    /// Выделяет по буферу сводки на каждый слот кадра.
    pub fn new(
        context: &GpuContext,
        frame_slots: usize,
        producer: FrontLevelsProducer,
    ) -> Result<Self, FrontLevelsSummaryError> {
        let fields = SummaryFields::new(FRONT_LEVELS_SUMMARY_FIELD_NAMES)?;
        let buffers = ShaderSummaryBuffers::new(context, frame_slots, fields)?;
        Ok(Self {
            buffers,
            producer,
            pending_variant: vec![None; frame_slots],
        })
    }

    /// Решает, что кадр делает со сводкой этого прохода ([`plan_levels_summary`]). Запрос без построенных буферов
    /// отвергает вызывающий (у него `Option` буферов).
    pub fn plan(
        &self,
        request: FrontSummary,
        dispatch: FrontLevelsDispatch,
    ) -> Result<FrontLevelsPlan, FrontLevelsSummaryError> {
        plan_levels_summary(self.producer, request, dispatch)
    }

    /// Ресурс буфера сводки слота для привязки последней привязки близнеца.
    pub fn binding(&self, frame_slot: usize) -> Result<DescriptorResource, FrontLevelsSummaryError> {
        Ok(self.buffers.binding(frame_slot)?)
    }

    /// Начало записи кадра: для близнеца — заголовок, обнуление, барьер и запоминание варианта ожидающей сводки; для
    /// обычного кадра — снимает ожидающую сводку слота (не достанется этому кадру).
    pub fn record_begin(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        plan: &FrontLevelsPlan,
    ) -> Result<(), FrontLevelsSummaryError> {
        match *plan {
            FrontLevelsPlan::Plain => self.discard_pending(frame_slot),
            FrontLevelsPlan::Twin { activation, variant } => {
                self.buffers.record_begin(command_buffer, frame_slot, activation)?;
                let pending = matches!(activation, SummaryActivation::Collect { .. });
                self.pending_variant[frame_slot] = pending.then_some(variant);
                Ok(())
            }
        }
    }

    /// Конец записи прохода: барьер «compute → чтение хоста» (у слота без ожидающей сводки — пустая операция).
    pub fn record_end(
        &self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
    ) -> Result<(), FrontLevelsSummaryError> {
        Ok(self.buffers.record_end(command_buffer, frame_slot)?)
    }

    /// Кадр без сводки (или не отправленный сабмит): ожидающая сводка слота снимается без чтения.
    pub fn discard_pending(&mut self, frame_slot: usize) -> Result<(), FrontLevelsSummaryError> {
        self.buffers.note_not_submitted(frame_slot)?;
        if let Some(variant) = self.pending_variant.get_mut(frame_slot) {
            *variant = None;
        }
        Ok(())
    }

    /// Собирает сводку слота (после fence) в `readout`. Память не выделяется.
    pub fn collect(
        &mut self,
        frame_slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<FrontLevelsCollect, FrontLevelsSummaryError> {
        match self.buffers.collect(frame_slot, readout)? {
            SummaryCollect::NothingPending => Ok(FrontLevelsCollect::NothingPending),
            SummaryCollect::Ready(zone_map) => {
                let variant = self.pending_variant.get_mut(frame_slot).and_then(Option::take).ok_or(
                    FrontLevelsSummaryError::UnsupportedConfig {
                        reason: "сводка собрана без записанного варианта: внутренний учёт нарушен",
                    },
                )?;
                Ok(FrontLevelsCollect::Ready(FrontLevelsSummaryInfo {
                    zone_map,
                    variant,
                    unit: FrontLevelsUnit::Cell,
                }))
            }
        }
    }

    /// Сырые накопители слота — для тестов выключенной сводки (см. `ShaderSummaryBuffers`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_raw_accumulators_for_tests(
        &self,
        frame_slot: usize,
        destination: &mut [u32],
    ) -> Result<(), FrontLevelsSummaryError> {
        Ok(self.buffers.read_raw_accumulators_for_tests(frame_slot, destination)?)
    }
}

/// Решает, что кадр делает со сводкой, и проверяет запрос ДО записи команд (чистая функция: GPU не нужен).
///
/// Ошибки различимы: сетка так крупна, что сумма поля зоны не поместится в `u32`
/// ([`FrontLevelsSummaryError::GridTooCoarse`]); форма dispatch не сходится ([`FrontLevelsSummaryError::Summary`]).
pub fn plan_levels_summary(
    producer: FrontLevelsProducer,
    request: FrontSummary,
    dispatch: FrontLevelsDispatch,
) -> Result<FrontLevelsPlan, FrontLevelsSummaryError> {
    let variant = FrontLevelsVariant {
        producer,
        sampling: dispatch.sampling,
    };
    let grid = match request {
        FrontSummary::Off => return Ok(FrontLevelsPlan::Plain),
        FrontSummary::Collect(grid) => grid,
        FrontSummary::VariantWithSummaryDisabled => {
            return Ok(FrontLevelsPlan::Twin {
                activation: SummaryActivation::DisabledInHeader,
                variant,
            });
        }
    };
    let shape = dispatch_shape(dispatch)?;
    check_sums_fit(&SummaryZoneMap::new(grid, shape), dispatch.output_cells)?;
    Ok(FrontLevelsPlan::Twin {
        activation: SummaryActivation::Collect { grid, shape },
        variant,
    })
}

/// Форма dispatch прохода в единицах механизма: группы покрывают выход ячеек.
fn dispatch_shape(dispatch: FrontLevelsDispatch) -> Result<SummaryDispatchShape, SummaryError> {
    let (width, height) = dispatch.output_cells;
    let (local_x, local_y) = dispatch.local_cells;
    SummaryDispatchShape::new(
        GroupCount2d {
            x: width.div_ceil(local_x.max(1)),
            y: height.div_ceil(local_y.max(1)),
        },
        UnitExtent {
            width: local_x,
            height: local_y,
        },
        UnitExtent { width, height },
    )
}

/// Сумма поля (до [`MAX_CELL_CONTRIBUTION`] на ячейку) самой большой зоны обязана помещаться в `u32` шейдера: иначе она
/// молча завернулась бы. На продуктовых выходах сетки 4×4 и мельче далеки от предела.
fn check_sums_fit(zone_map: &SummaryZoneMap, output_cells: (u32, u32)) -> Result<(), FrontLevelsSummaryError> {
    let zone_cells = zone_map.max_zone_units();
    if zone_cells * MAX_CELL_CONTRIBUTION > u64::from(u32::MAX) {
        return Err(FrontLevelsSummaryError::GridTooCoarse {
            columns: zone_map.columns(),
            rows: zone_map.rows(),
            width: output_cells.0,
            height: output_cells.1,
            zone_cells,
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "summary_tests.rs"]
mod tests;
