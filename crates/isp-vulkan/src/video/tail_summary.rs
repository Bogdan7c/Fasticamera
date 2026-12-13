//! «Сводка шейдера» видео-хвоста (flight-recorder 01a, стадия `video_tail`): владелец двойников пайплайнов со сводкой,
//! буферов сводки по слотам и учёта ожидающих сводок.
//!
//! Механизм (зоны, буфер, барьеры, чтение) — `gpu_vulkan::shader_summary`; смысл одиннадцати полей (семь `video_tail`
//! и четыре поля варпа, из которых журнал режет две записи) — шейдер `video_tail_summary.glsl` и `tail_summary_fields.rs`.
//! Здесь — только склейка с хвостом:
//! * двойники `*_summary.comp` строятся ТОЛЬКО по запросу ([`super::VideoFastIsp::ensure_tail_summary`]); обычный
//!   `VideoFastIsp::new` их не строит, поэтому число пайплайнов при взведении камеры не меняется;
//! * кадр выбирает исполнение явным [`TailSummary`]: `Off` — ровно прежний путь и прежние пайплайны;
//! * смена сетки зон (4×4 ↔ 16×16) пайплайнов не добавляет: сетка живёт в заголовке буфера, а не в шейдере;
//! * ожидающая сводка слота не переживает кадр без сводки, не отправленный сабмит и повторную запись слота.

use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::shader_summary::{
    GroupCount2d, ShaderSummaryBuffers, SummaryActivation, SummaryCollect, SummaryDispatchShape, SummaryError,
    SummaryFields, SummaryGrid, SummaryReadout, SummaryStageWords, SummaryZoneMap, UnitExtent,
};
use isp_model::output::OutputRendering;
use isp_model::params::IspParams;

use super::VideoFastIsp;
use super::config::{VideoEncoderWriteSupport, VideoTailColorMode, WarpWindowMode};
use super::tail_output::TailPassFlavor;
use super::tail_pass::{VIDEO_LOCAL_CELLS_X, VIDEO_LOCAL_CELLS_Y};
use super::tail_passes::{TailOutputChoice, VideoTailPasses};
use super::tail_summary_fields::{MAX_SUM_FIELD_VALUE_PER_PIXEL, SHADER_FIELD_KINDS, SHADER_FIELD_NAMES};
use super::warp::VideoWarpInput;
use super::warp_still::{still_in_plane_coordinates, still_stage_words};
use crate::plane_mapping::PlaneMapping;
use crate::quality::QualityError;
use crate::quality::pass::PassPushConstants;

/// Размер рабочей группы хвоста в пикселях выхода: группа `32×4` ячеек 2×2 = `64×8` пикселей.
const GROUP_PIXELS_X: u32 = VIDEO_LOCAL_CELLS_X * 2;
const GROUP_PIXELS_Y: u32 = VIDEO_LOCAL_CELLS_Y * 2;

/// Как кадр пишет сводку хвоста. Явный выбор вместо `bool`/`Option`: `Off` — прежний путь без единого изменения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailSummary {
    /// Сводки нет: обычные пайплайны, ничего не пишется и не читается. Если в слоте остался несобранный результат
    /// прошлого кадра, он сбрасывается (не достанется этому кадру).
    Off,
    /// Сводка включена: двойник со сводкой, сетка зон `grid` (урезается до числа рабочих групп).
    Collect(SummaryGrid),
    /// Только для стенда замера: двойник со сводкой, но заголовок буфера обнулён — шейдер не делает ничего. Меряет цену
    /// «переключателя внутри одного шейдера». Собирать нечего ([`TailSummaryCollect::NothingPending`]).
    VariantWithSummaryDisabled,
}

/// Вариант хвоста, в котором записан кадр (имя уходит в запись журнала).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TailSummaryVariant {
    /// Без варпа, двойная 3D-LUT.
    HaDualLut,
    /// С варпом, двойная 3D-LUT.
    WarpDualLut,
    /// Без варпа, ACEScct.
    HaAcescct,
    /// С варпом, ACEScct.
    WarpAcescct,
}

impl TailSummaryVariant {
    /// Имя варианта в журнале.
    pub const fn name(self) -> &'static str {
        match self {
            Self::HaDualLut => "ha_dual_lut",
            Self::WarpDualLut => "warp_dual_lut",
            Self::HaAcescct => "ha_acescct",
            Self::WarpAcescct => "warp_acescct",
        }
    }

    /// Вариант по тому, что записывает кадр.
    fn of_frame(params: &IspParams, warp_mode: WarpWindowMode) -> Self {
        let scene_log = params.output_profile.rendering() == OutputRendering::SceneLog;
        match (scene_log, warp_mode) {
            (false, WarpWindowMode::Unwarped) => Self::HaDualLut,
            (false, WarpWindowMode::Warped) => Self::WarpDualLut,
            (true, WarpWindowMode::Unwarped) => Self::HaAcescct,
            (true, WarpWindowMode::Warped) => Self::WarpAcescct,
        }
    }
}

/// Единица зон сводки хвоста.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailSummaryUnit {
    /// Пиксель выхода цепочки.
    Pixel,
}

impl TailSummaryUnit {
    /// Имя единицы в журнале.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pixel => "px",
        }
    }
}

/// Есть ли у собранной сводки поля варпа (запись `video_warp` слоя `stabilization`) и чем они заполнены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpSummaryState {
    /// Хвост без варпа (`ha`): полей варпа нет, записи `video_warp` не будет.
    NotWarped,
    /// Варп есть, но «неподвижная камера» сетке не приложена ([`super::VideoWarpGrid::with_still_reference`]): запас до
    /// края и `edge_px` посчитаны, а сдвиг — нет (нули). Писать из такой сводки `video_warp` нельзя: нули выглядели бы
    /// как «выборка стоит ровно на неподвижной камере».
    StillReferenceMissing,
    /// Варп с «неподвижной камерой»: все поля `video_warp` посчитаны.
    Complete,
}

impl WarpSummaryState {
    /// Годится ли сводка для записи `video_warp`.
    pub const fn has_warp_record(self) -> bool {
        matches!(self, Self::Complete)
    }
}

/// Описание собранной сводки хвоста: по какой карте зон читать слова и где они записаны.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailSummaryInfo {
    /// Карта зон (эффективная сетка + прямоугольники в пикселях выхода).
    pub zone_map: SummaryZoneMap,
    /// Вариант хвоста кадра.
    pub variant: TailSummaryVariant,
    /// Единица зон.
    pub unit: TailSummaryUnit,
    /// Что в сводке про варп.
    pub warp: WarpSummaryState,
}

/// Итог [`super::VideoFastIsp::collect_tail_summary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailSummaryCollect {
    /// Сводка прочитана в приёмник.
    Ready(TailSummaryInfo),
    /// В слоте нет ожидающей сводки (кадр без сводки, уже собрана, отброшена, не отправлена). Приёмник не тронут.
    NothingPending,
}

/// Что кадр делает со сводкой: решается ДО записи команд (`plan_frame`), исполняется вокруг записи хвоста.
pub(super) enum TailSummaryFrame {
    /// Обычные пайплайны.
    Plain,
    /// Двойник со сводкой.
    Twin {
        activation: SummaryActivation,
        variant: TailSummaryVariant,
    },
}

/// Двойники пайплайнов хвоста, буферы сводки и учёт ожидающих сводок слотов.
pub(super) struct TailSummaryStage {
    passes: VideoTailPasses,
    buffers: ShaderSummaryBuffers,
    /// Вариант хвоста и состояние полей варпа ожидающей сводки слота (параллельно `ShaderSummaryBuffers::is_pending`).
    pending_frame: Vec<Option<PendingTailFrame>>,
}

/// Что стадия помнит о записанном, но не собранном кадре слота.
#[derive(Debug, Clone, Copy)]
struct PendingTailFrame {
    variant: TailSummaryVariant,
    warp: WarpSummaryState,
}

/// Что кадр передаёт сводке про варп: состояние полей и слова стадии заголовка («неподвижная камера» в координатах
/// мозаики). Считается ДО записи команд; у `NotWarped` и `StillReferenceMissing` слова пустые.
#[derive(Debug, Clone, Copy)]
pub(super) struct WarpSummaryInputs {
    pub state: WarpSummaryState,
    pub stage_words: SummaryStageWords,
}

impl WarpSummaryInputs {
    /// По варпу кадра: без сетки — `NotWarped`; сетка без «неподвижной камеры» — `StillReferenceMissing`; иначе
    /// камера переводится в координаты мозаики плоскости теми же формулами, что узлы сетки (`warp_still.rs`).
    pub(super) fn of_frame(
        warp: VideoWarpInput<'_>,
        plane: PlaneMapping,
        valid_area_size: camera_contract::geometry::PixelSize,
        cell_origin_in_valid: ash::vk::Offset2D,
    ) -> Self {
        let VideoWarpInput::Grid(grid) = warp else {
            return Self {
                state: WarpSummaryState::NotWarped,
                stage_words: SummaryStageWords::NONE,
            };
        };
        let Some(still) = grid.still_reference() else {
            return Self {
                state: WarpSummaryState::StillReferenceMissing,
                stage_words: SummaryStageWords::NONE,
            };
        };
        let in_plane = still_in_plane_coordinates(still, plane, valid_area_size, cell_origin_in_valid);
        let stage_words = still_stage_words(in_plane);
        // Не конечное отображение (порча входа) шейдер не получит: сдвиг не считался бы, и сводка про это скажет.
        let state = if stage_words == SummaryStageWords::NONE {
            WarpSummaryState::StillReferenceMissing
        } else {
            WarpSummaryState::Complete
        };
        Self { state, stage_words }
    }
}

impl TailSummaryStage {
    /// Строит двойники (те же наборы выходов, что у обычных пайплайнов) и буферы сводки. Только цветовой режим
    /// `DualLut65`: точный хвост сводки не имеет.
    pub(super) fn build(
        context: &GpuContext,
        frame_slots: usize,
        color_mode: VideoTailColorMode,
        encoder_write: VideoEncoderWriteSupport,
    ) -> Result<Self, QualityError> {
        require_dual_lut(color_mode)?;
        let fields = SummaryFields::with_kinds(SHADER_FIELD_NAMES, SHADER_FIELD_KINDS).map_err(summary_error)?;
        let passes = VideoTailPasses::new(
            context,
            frame_slots,
            color_mode,
            encoder_write,
            TailPassFlavor::WithSummary,
        )?;
        let buffers = ShaderSummaryBuffers::new(context, frame_slots, fields).map_err(summary_error)?;
        Ok(Self {
            passes,
            buffers,
            pending_frame: vec![None; frame_slots],
        })
    }

    pub(super) fn passes_mut(&mut self) -> &mut VideoTailPasses {
        &mut self.passes
    }

    /// Ресурс буфера сводки слота для привязки последней привязки двойника.
    pub(super) fn summary_binding(&self, frame_slot: usize) -> Result<DescriptorResource, QualityError> {
        self.buffers.binding(frame_slot).map_err(summary_error)
    }

    /// Записывает хвост кадра со сводкой: заголовок и обнуление → dispatch двойника → барьер чтения хоста.
    /// `summary` — что записать в заголовок, какой вариант хвоста пишется и что кадр передаёт про варп.
    #[expect(
        clippy::too_many_arguments,
        reason = "параметры записи хвоста кадра, как у `VideoTailPasses::record`"
    )]
    pub(super) fn record_tail(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        frame_slot: usize,
        summary: (SummaryActivation, TailSummaryVariant, WarpSummaryInputs),
        params: &IspParams,
        push: &PassPushConstants,
        warp_mode: WarpWindowMode,
        output: TailOutputChoice,
    ) -> Result<(), QualityError> {
        let (activation, variant, warp) = summary;
        self.record_begin(command_buffer, frame_slot, activation, variant, warp)?;
        self.passes
            .record(command_buffer, frame_slot, params, push, warp_mode, output)?;
        self.record_end(command_buffer, frame_slot)
    }

    /// Освобождает наборы дескрипторов двойников после fence слота (параллельно обычным).
    pub(super) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.passes.release_slot_after_fence(frame_slot)
    }

    /// Начало записи кадра со сводкой в слот: заголовок, обнуление, барьер; запоминает вариант ожидающей сводки.
    fn record_begin(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        frame_slot: usize,
        activation: SummaryActivation,
        variant: TailSummaryVariant,
        warp: WarpSummaryInputs,
    ) -> Result<(), QualityError> {
        self.buffers
            .record_begin_with_stage_words(command_buffer, frame_slot, activation, warp.stage_words)
            .map_err(summary_error)?;
        let pending = matches!(activation, SummaryActivation::Collect { .. });
        self.pending_frame[frame_slot] = pending.then_some(PendingTailFrame {
            variant,
            warp: warp.state,
        });
        Ok(())
    }

    /// Конец записи хвоста: барьер «compute → чтение хоста».
    fn record_end(&self, command_buffer: ash::vk::CommandBuffer, frame_slot: usize) -> Result<(), QualityError> {
        self.buffers
            .record_end(command_buffer, frame_slot)
            .map_err(summary_error)
    }

    /// Кадр без сводки (или не отправленный сабмит): ожидающая сводка слота снимается без чтения.
    pub(super) fn discard_pending(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.buffers.note_not_submitted(frame_slot).map_err(summary_error)?;
        if let Some(pending) = self.pending_frame.get_mut(frame_slot) {
            *pending = None;
        }
        Ok(())
    }

    /// Собирает сводку слота (после fence) в `readout`.
    pub(super) fn collect(
        &mut self,
        frame_slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<TailSummaryCollect, QualityError> {
        match self.buffers.collect(frame_slot, readout).map_err(summary_error)? {
            SummaryCollect::NothingPending => Ok(TailSummaryCollect::NothingPending),
            SummaryCollect::Ready(zone_map) => {
                let pending = self
                    .pending_frame
                    .get_mut(frame_slot)
                    .and_then(Option::take)
                    .ok_or_else(|| QualityError::InvalidInput {
                        what: "сводка хвоста собрана без записанного варианта: внутренний учёт нарушен".to_owned(),
                    })?;
                Ok(TailSummaryCollect::Ready(TailSummaryInfo {
                    zone_map,
                    variant: pending.variant,
                    unit: TailSummaryUnit::Pixel,
                    warp: pending.warp,
                }))
            }
        }
    }
}

/// Решает, что кадр делает со сводкой, и проверяет запрос ДО записи команд.
///
/// Ошибки различимы: сводка запрошена, но двойники не построены ([`QualityError::InvalidConfig`]); режим цвета `Exact`
/// сводки не имеет; сетка так крупна, что сумма яркости зоны не поместится в `u32` ([`QualityError::InvalidInput`]).
pub(super) fn plan_frame(
    stage: Option<&TailSummaryStage>,
    request: TailSummary,
    color_mode: VideoTailColorMode,
    params: &IspParams,
    warp_mode: WarpWindowMode,
    target_extent: ash::vk::Extent2D,
) -> Result<TailSummaryFrame, QualityError> {
    let grid = match request {
        TailSummary::Off => return Ok(TailSummaryFrame::Plain),
        TailSummary::Collect(grid) => Some(grid),
        TailSummary::VariantWithSummaryDisabled => None,
    };
    require_dual_lut(color_mode)?;
    if stage.is_none() {
        return Err(QualityError::InvalidConfig {
            what: "сводка хвоста запрошена, но её пайплайны не построены: сначала VideoFastIsp::ensure_tail_summary"
                .to_owned(),
        });
    }
    let variant = TailSummaryVariant::of_frame(params, warp_mode);
    let activation = match grid {
        None => SummaryActivation::DisabledInHeader,
        Some(grid) => {
            let shape = check_grid_fits_frame(grid, target_extent)?;
            SummaryActivation::Collect { grid, shape }
        }
    };
    Ok(TailSummaryFrame::Twin { activation, variant })
}

/// Единственная проверка «сетка `grid` годится для кадра `target_extent`»: форма dispatch и защита суммы яркости от
/// переполнения `u32`. Её вызывает и запись кадра (`plan_frame`), и заранее [`VideoFastIsp::check_tail_summary_grid`].
fn check_grid_fits_frame(
    grid: SummaryGrid,
    target_extent: ash::vk::Extent2D,
) -> Result<SummaryDispatchShape, QualityError> {
    let shape = dispatch_shape(target_extent)?;
    check_sums_fit(&SummaryZoneMap::new(grid, shape), target_extent)?;
    Ok(shape)
}

/// Сумма яркости и сумма сдвигов (до 1023 на пиксель) самой большой зоны обязаны помещаться в `u32` шейдера: иначе
/// они молча завернулись бы (поля «максимум» переполнения не знают). На 4K это значит «сетка не крупнее 2×1»; сетки продукта (4×4 и мельче) далеки от предела.
fn check_sums_fit(zone_map: &SummaryZoneMap, target_extent: ash::vk::Extent2D) -> Result<(), QualityError> {
    if zone_map.max_zone_units() * MAX_SUM_FIELD_VALUE_PER_PIXEL > u64::from(u32::MAX) {
        return Err(QualityError::InvalidInput {
            what: format!(
                "сетка сводки {}×{} слишком крупна для кадра {}×{}: зона до {} пикселей, сумма яркости не поместится в \
                 32 бита",
                zone_map.columns(),
                zone_map.rows(),
                target_extent.width,
                target_extent.height,
                zone_map.max_zone_units()
            ),
        });
    }
    Ok(())
}

/// Форма dispatch хвоста в пикселях выхода: группа 64×8 пикселей, групп по ячейкам 2×2 цели.
fn dispatch_shape(target_extent: ash::vk::Extent2D) -> Result<SummaryDispatchShape, QualityError> {
    let cells = (target_extent.width / 2, target_extent.height / 2);
    SummaryDispatchShape::new(
        GroupCount2d {
            x: cells.0.div_ceil(VIDEO_LOCAL_CELLS_X),
            y: cells.1.div_ceil(VIDEO_LOCAL_CELLS_Y),
        },
        UnitExtent {
            width: GROUP_PIXELS_X,
            height: GROUP_PIXELS_Y,
        },
        UnitExtent {
            width: cells.0 * 2,
            height: cells.1 * 2,
        },
    )
    .map_err(summary_error)
}

fn require_dual_lut(color_mode: VideoTailColorMode) -> Result<(), QualityError> {
    match color_mode {
        VideoTailColorMode::DualLut65 => Ok(()),
        VideoTailColorMode::Exact => Err(QualityError::InvalidConfig {
            what: "сводка хвоста есть только у цветового режима DualLut65: у точного хвоста (Exact) сводки нет"
                .to_owned(),
        }),
    }
}

/// Ошибка механизма сводки → ошибка видео-ISP: Vulkan остаётся Vulkan, остальное — неверный вход.
fn summary_error(error: SummaryError) -> QualityError {
    match error {
        SummaryError::Gpu(gpu) => QualityError::Gpu(gpu),
        other => QualityError::InvalidInput {
            what: format!("сводка хвоста: {other}"),
        },
    }
}

impl VideoFastIsp {
    /// Строит двойники хвоста со сводкой и буферы сводки (идемпотентно). Вызывать при ВЗВОДЕ камеры, а не посреди
    /// кадров: сборка пайплайнов на Adreno 740 стоит сотни миллисекунд. Обычный [`VideoFastIsp::new`] их не строит —
    /// слой сводки выключен по умолчанию и тогда не стоит ничего. Число пайплайнов не зависит от сетки зон.
    ///
    /// Режим цвета `Exact` — [`QualityError::InvalidConfig`]: у точного хвоста сводки нет.
    pub fn ensure_tail_summary(&mut self) -> Result<(), QualityError> {
        if self.tail_summary.is_some() {
            return Ok(());
        }
        let stage = TailSummaryStage::build(
            &self.context,
            self.config.frame_slots,
            self.config.color_mode,
            self.config.encoder_write,
        )?;
        self.tail_summary = Some(stage);
        Ok(())
    }

    /// Заранее проверяет, что сетка зон `grid` годится для кадра цепочки: той же проверкой, которой запись кадра
    /// отвергает запрос (`plan_frame`). Ничего не записывает и не требует двойников. Отказ — [`QualityError::InvalidInput`]
    /// («сетка слишком крупна: сумма яркости зоны не поместилась бы в 32 бита»). Вызывающий, для которого сводка — лишь
    /// наблюдение за кадром, проверяет запрос здесь и при отказе пишет кадр без сводки (`TailSummary::Off`): запись
    /// кадра с отвергнутым запросом провалила бы сам кадр.
    pub fn check_tail_summary_grid(&self, grid: SummaryGrid) -> Result<(), QualityError> {
        check_grid_fits_frame(grid, self.config.target_extent).map(|_shape| ())
    }

    /// Построены ли двойники со сводкой ([`Self::ensure_tail_summary`]).
    pub fn has_tail_summary(&self) -> bool {
        self.tail_summary.is_some()
    }

    /// Собирает сводку хвоста слота в `readout` (приёмник выделяется читателем один раз; здесь память не выделяется).
    /// Контракт: fence сабмита слота дождались. Двойники не построены — [`QualityError::InvalidConfig`] (это
    /// отдельный случай, а не «нечего собирать»); кадр без сводки, уже собранная или отброшенная —
    /// [`TailSummaryCollect::NothingPending`].
    pub fn collect_tail_summary(
        &mut self,
        frame_slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<TailSummaryCollect, QualityError> {
        let stage = self.tail_summary.as_mut().ok_or_else(|| QualityError::InvalidConfig {
            what: "сводка хвоста не построена: сначала VideoFastIsp::ensure_tail_summary".to_owned(),
        })?;
        stage.collect(frame_slot, readout)
    }

    /// Сырые накопители слота — для тестов выключенной сводки (см. `ShaderSummaryBuffers`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_raw_tail_summary_accumulators_for_tests(
        &self,
        frame_slot: usize,
        destination: &mut [u32],
    ) -> Result<(), QualityError> {
        let stage = self.tail_summary.as_ref().ok_or_else(|| QualityError::InvalidConfig {
            what: "сводка хвоста не построена".to_owned(),
        })?;
        stage
            .buffers
            .read_raw_accumulators_for_tests(frame_slot, destination)
            .map_err(summary_error)
    }
}

#[cfg(test)]
mod tests {
    use ash::vk::Extent2D;

    use super::*;

    const UHD_4K: Extent2D = Extent2D {
        width: 3840,
        height: 2160,
    };

    fn zone_map(extent: Extent2D, columns: u32, rows: u32) -> SummaryZoneMap {
        SummaryZoneMap::new(
            SummaryGrid::new(columns, rows).unwrap(),
            dispatch_shape(extent).unwrap(),
        )
    }

    #[test]
    fn dispatch_shape_of_4k_is_the_real_tail_group_layout() {
        // Группа 32×4 ячейки 2×2 = 64×8 пикселей; ячеек 1920×1080 → 60×270 групп.
        let shape = dispatch_shape(UHD_4K).unwrap();
        assert_eq!((shape.group_count().x, shape.group_count().y), (60, 270));
        assert_eq!((shape.group_extent().width, shape.group_extent().height), (64, 8));
        assert_eq!(
            (shape.output_extent().width, shape.output_extent().height),
            (3840, 2160)
        );
        // 1080p: 1080/8 = 135 групп по Y ровно.
        let shape = dispatch_shape(Extent2D {
            width: 1920,
            height: 1080,
        })
        .unwrap();
        assert_eq!((shape.group_count().x, shape.group_count().y), (30, 135));
    }

    #[test]
    fn luma_sum_guard_rejects_only_grids_where_a_zone_could_wrap_u32() {
        assert!(check_sums_fit(&zone_map(UHD_4K, 4, 4), UHD_4K).is_ok());
        assert!(
            check_sums_fit(&zone_map(UHD_4K, 2, 1), UHD_4K).is_ok(),
            "4,15 млн пикселей × 1023 < 2^32"
        );
        let error = check_sums_fit(&zone_map(UHD_4K, 1, 1), UHD_4K).unwrap_err();
        assert!(matches!(error, QualityError::InvalidInput { .. }), "{error:?}");
    }

    #[test]
    fn the_shared_grid_check_rejects_a_grid_too_coarse_for_the_frame_and_accepts_product_grids() {
        let grid = |side| SummaryGrid::square(side).unwrap();
        for side in [4, 8, 16] {
            let shape = check_grid_fits_frame(grid(side), UHD_4K).expect("сетка продукта годится для 4K");
            assert_eq!(shape.output_extent().width, 3840);
        }
        let error = check_grid_fits_frame(grid(1), UHD_4K).unwrap_err();
        assert!(matches!(error, QualityError::InvalidInput { .. }), "{error:?}");
    }

    #[test]
    fn plan_frame_distinguishes_off_missing_twins_and_exact_color_mode() {
        let params = crate::quality::test_params::quality_params(isp_model::cfa::BayerPattern::RGGB);
        let grid = SummaryGrid::square(4).unwrap();
        let plan =
            |request, color_mode| plan_frame(None, request, color_mode, &params, WarpWindowMode::Unwarped, UHD_4K);
        assert!(matches!(
            plan(TailSummary::Off, VideoTailColorMode::DualLut65),
            Ok(TailSummaryFrame::Plain)
        ));
        // Запрос без построенных двойников — отказ конфигурации, а не молчаливый `Off`.
        for request in [TailSummary::Collect(grid), TailSummary::VariantWithSummaryDisabled] {
            let error = plan(request, VideoTailColorMode::DualLut65).err().unwrap();
            assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
        }
        let error = plan(TailSummary::Collect(grid), VideoTailColorMode::Exact)
            .err()
            .unwrap();
        assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    }

    #[test]
    fn variant_names_and_unit_are_the_journal_vocabulary() {
        assert_eq!(TailSummaryVariant::HaDualLut.name(), "ha_dual_lut");
        assert_eq!(TailSummaryVariant::WarpDualLut.name(), "warp_dual_lut");
        assert_eq!(TailSummaryVariant::HaAcescct.name(), "ha_acescct");
        assert_eq!(TailSummaryVariant::WarpAcescct.name(), "warp_acescct");
        assert_eq!(TailSummaryUnit::Pixel.name(), "px");
        assert_eq!(
            super::super::tail_summary_fields::VIDEO_TAIL_SUMMARY_FIELD_NAMES.len(),
            7
        );
        assert!(SummaryFields::new(super::super::tail_summary_fields::VIDEO_TAIL_SUMMARY_FIELD_NAMES).is_ok());
    }
}
