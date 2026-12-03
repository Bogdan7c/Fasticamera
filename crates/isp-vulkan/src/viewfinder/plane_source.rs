//! Кадр видоискателя из нормированной плоскости мозаики (план `denoise`, сессия 05, шаг 0 «разрез уровней»).
//!
//! # Зачем
//! Шумодав должен работать над мозаикой ДО обрезки пересвета (инвариант «среднее сохраняется»), а слитый проход
//! видоискателя делает уровни, виньетирование, баланс и обрезку внутри себя. Разрез: отдельный проход пишет
//! нормированную плоскость ([`crate::normalized_plane`]), а видоискатель читает её и делает только демозаик 2×2 и
//! хвост цвета. Этот модуль — вход видоискателя для такого кадра; камерный путь ([`ViewfinderIsp::record`]) не меняется
//! (тот же SPIR-V бит в бит, те же команды).
//!
//! # Чем кадр плоскости отличается от кадра камеры
//! * Источник — [`NormalizedMosaicPlane`] над ВСЕЙ полезной областью кадра (размер плоскости = размер
//!   `geometry.valid_area`); кадрирование, поворот и ёмкость выхода — как у камеры.
//! * Уровни, виньетирование и баланс белого уже применены писателем плоскости — выключить их у кадра плоскости
//!   нельзя ([`ViewfinderError::StageAppliedByPlaneWriter`]).
//! * Статистики AWB нет ([`ViewfinderError::AwbStatisticsNeedCameraSource`]): пересвет судится по отсчёту ДО
//!   виньетирования, а его в плоскости нет. В продукте (сессия 08) её считает проход, пишущий плоскость.
//! * Белый точки `L` основы тона (AgX, ACES, filmic) видоискатель считает, как всегда, в ЦЕНТРЕ ячейки по карте
//!   виньетирования из `params`, а обрезку отсчётов писатель плоскости сделал белым ТОЧКИ ОТСЧЁТА. Поэтому `params`
//!   кадра обязаны быть теми же, с какими писалась плоскость (контракт вызывающего).
//!
//! # Контракт вызывающего
//! Тот же, что у [`ViewfinderIsp::record`], плюс: запись плоскости видна compute-чтению ДО команд этого кадра (проход-
//! писатель ставит барьер после себя — `NormalizedPlaneFrontPass::record`), а писатель не перепишет плоскость, пока
//! этот кадр её читает (его барьер перед записью ждёт всех прошлых compute-команд очереди).

use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::params::IspParams;

use ash::vk;

use super::error::ViewfinderError;
use super::geometry::{
    CheckedGeometry, ViewfinderGeometry, check_geometry, check_geometry_for_cell_image, check_geometry_for_plane,
};
use super::isp::{RecordedViewfinderFrame, ViewfinderFrame, ViewfinderIsp};
use super::stages::{IspStage, IspStageSet};
use super::variants::SourceKind;
use crate::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicStorage, NormalizedMosaicPlane};
use crate::quality::StreamGeneration;

/// Стадии, которые уже сделал писатель плоскости: у кадра плоскости они обязаны быть включены.
const STAGES_APPLIED_BY_PLANE_WRITER: [IspStage; 3] = [IspStage::Levels, IspStage::LensShading, IspStage::WhiteBalance];

/// Всё, что нужно для записи кадра из нормированной плоскости (поля — как у [`ViewfinderFrame`], кроме источника).
#[derive(Debug, Clone, Copy)]
pub struct ViewfinderPlaneFrame<'a> {
    /// Нормированная плоскость над всей полезной областью `geometry.valid_area`.
    pub plane: NormalizedMosaicPlane<'a>,
    /// Параметры обработки — ТЕ ЖЕ, с какими писалась плоскость (демозаик Preview, гамма экрана).
    pub params: &'a IspParams,
    /// Полезная область, кадрирование и ориентация сенсора.
    pub geometry: ViewfinderGeometry,
    /// Цветовое пространство цели показа.
    pub display_color_space: DisplayColorSpace,
    /// Включённые стадии: без [`IspStage::AwbStatistics`] (её у плоскости нет), с уровнями, виньетированием и
    /// балансом (их уже сделал писатель). Для замера «цены разреза» — `IspStageSet::ALL.without(AwbStatistics)`.
    pub stages: IspStageSet,
    /// Номер кадра (для подложки стекла).
    pub frame: BackdropFrameNumber,
    /// Слот кадра: его fence вызывающий дождался (или слот ещё не использовался).
    pub frame_slot: usize,
    /// Кто читает изображение после записи.
    pub reader: ConsumerStage,
}

/// Кадр из очищенной мозаики с проверкой принадлежности потоку (единый контракт `CleanedMosaic`, сессия 08).
#[derive(Debug, Clone, Copy)]
pub struct ViewfinderCleanedFrame<'a> {
    /// Очищенная мозаика (`Absent`, `NotReady`, `Ready`).
    pub mosaic: CleanedMosaic<'a>,
    /// Ожидаемое поколение потока кадра: плоскость чужого потока отвергается до команд.
    pub expected_stream: StreamGeneration,
    /// Параметры обработки — те же, с какими писалась мозаика.
    pub params: &'a IspParams,
    /// Полезная область, кадрирование и ориентация сенсора.
    pub geometry: ViewfinderGeometry,
    /// Цветовое пространство цели показа.
    pub display_color_space: DisplayColorSpace,
    /// Включённые стадии (без [`IspStage::AwbStatistics`]).
    pub stages: IspStageSet,
    /// Номер кадра (для подложки стекла).
    pub frame: BackdropFrameNumber,
    /// Слот кадра.
    pub frame_slot: usize,
    /// Кто читает изображение после записи.
    pub reader: ConsumerStage,
}

/// Откуда кадр берёт мозаику (внутренний выбор `ViewfinderIsp`; продуктовый вход — кадр камеры).
#[derive(Debug, Clone, Copy)]
pub(super) enum FrameInput<'a> {
    /// Кадр камеры (RAW10 или RAW16): все стадии в слитом проходе.
    Camera(&'a MosaicSource),
    /// Нормированная плоскость: демозаик и хвост цвета.
    NormalizedPlane(NormalizedMosaicPlane<'a>),
    /// Ячейковое изображение `RGBA16F` (`DN 0..1024`): демозаик и хвост цвета.
    CleanedCellImage(CleanedCellImage<'a>),
}

impl FrameInput<'_> {
    /// Вид источника в ключе варианта (другой SPIR-V).
    pub(super) fn source_kind(&self) -> SourceKind {
        match self {
            Self::Camera(source) => SourceKind::of(source),
            Self::NormalizedPlane(_) => SourceKind::NormalizedPlane,
            Self::CleanedCellImage(_) => SourceKind::CleanedCellImage,
        }
    }

    /// Ресурс привязки 0 шейдера.
    pub(super) fn binding(&self) -> DescriptorResource {
        match self {
            Self::Camera(source) => source.compute_binding(),
            Self::NormalizedPlane(plane) => plane.read_only_binding(),
            Self::CleanedCellImage(cell) => cell.read_only_binding(),
        }
    }

    /// Проверяет геометрию против источника; у очищенной мозаики сначала — её собственная раскладка.
    pub(super) fn check_geometry(&self, geometry: &ViewfinderGeometry) -> Result<CheckedGeometry, ViewfinderError> {
        match self {
            Self::Camera(source) => check_geometry(geometry, source),
            Self::NormalizedPlane(plane) => {
                plane.check_layout()?;
                check_geometry_for_plane(geometry, plane.extent())
            }
            Self::CleanedCellImage(cell) => {
                cell.check_layout()?;
                check_geometry_for_cell_image(geometry, cell.mosaic_extent(), cell.origin_in_valid_area())
            }
        }
    }
}

/// Кадр к записи с выбранным источником: общая часть `record` и `record_from_plane`.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameRequest<'a> {
    pub input: FrameInput<'a>,
    pub params: &'a IspParams,
    pub geometry: ViewfinderGeometry,
    pub display_color_space: DisplayColorSpace,
    pub stages: IspStageSet,
    pub frame: BackdropFrameNumber,
    pub frame_slot: usize,
    pub reader: ConsumerStage,
}

impl<'a> FrameRequest<'a> {
    /// Кадр камеры как есть.
    pub(super) fn camera(frame: &ViewfinderFrame<'a>) -> Self {
        Self {
            input: FrameInput::Camera(frame.source),
            params: frame.params,
            geometry: frame.geometry,
            display_color_space: frame.display_color_space,
            stages: frame.stages,
            frame: frame.frame,
            frame_slot: frame.frame_slot,
            reader: frame.reader,
        }
    }

    /// Кадр плоскости: сначала отказы, которые есть только у плоскости (стадии), — до любых других проверок.
    fn normalized_plane(frame: &ViewfinderPlaneFrame<'a>) -> Result<Self, ViewfinderError> {
        check_plane_stages(frame.stages)?;
        Ok(Self {
            input: FrameInput::NormalizedPlane(frame.plane),
            params: frame.params,
            geometry: frame.geometry,
            display_color_space: frame.display_color_space,
            stages: frame.stages,
            frame: frame.frame,
            frame_slot: frame.frame_slot,
            reader: frame.reader,
        })
    }
}

/// Набор стадий кадра плоскости: без статистики AWB, с тем, что уже сделал писатель (чистая функция).
pub(super) fn check_plane_stages(stages: IspStageSet) -> Result<(), ViewfinderError> {
    if stages.contains(IspStage::AwbStatistics) {
        return Err(ViewfinderError::AwbStatisticsNeedCameraSource);
    }
    match STAGES_APPLIED_BY_PLANE_WRITER
        .into_iter()
        .find(|stage| !stages.contains(*stage))
    {
        Some(stage) => Err(ViewfinderError::StageAppliedByPlaneWriter { stage }),
        None => Ok(()),
    }
}

impl ViewfinderIsp {
    /// Записывает кадр из нормированной плоскости (см. модуль): демозаик 2×2 и хвост цвета, без статистики AWB.
    ///
    /// Порядок команд и контракт слотов — как у [`ViewfinderIsp::record`]; `collect` слота вернёт
    /// `awb_statistics: None`. Все отказы — до первой команды и до создания пайплайна: статистика или выключенная
    /// стадия писателя, слот, параметры, раскладка плоскости (размер буфера, чётность), её размер против полезной
    /// области, геометрия кадрирования.
    pub fn record_from_plane(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &ViewfinderPlaneFrame<'_>,
    ) -> Result<RecordedViewfinderFrame, ViewfinderError> {
        let request = FrameRequest::normalized_plane(frame)?;
        self.record_request(command_buffer, &request)
    }

    /// Записывает кадр из единого контракта очищенной мозаики (`CleanedMosaic`): сначала проверяет стадии и
    /// наличие/готовность/поток плоскости (`Absent` / `NotReady` / `StreamMismatch`), не трогая пайплайны и команды.
    pub fn record_from_cleaned_mosaic(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &ViewfinderCleanedFrame<'_>,
    ) -> Result<RecordedViewfinderFrame, ViewfinderError> {
        check_plane_stages(frame.stages)?;
        let input = match frame.mosaic.resolve_storage_for_stream(frame.expected_stream)? {
            CleanedMosaicStorage::FloatPlane(plane) => FrameInput::NormalizedPlane(plane),
            CleanedMosaicStorage::CellImageDn(cell) => FrameInput::CleanedCellImage(cell),
        };
        let request = FrameRequest {
            input,
            params: frame.params,
            geometry: frame.geometry,
            display_color_space: frame.display_color_space,
            stages: frame.stages,
            frame: frame.frame,
            frame_slot: frame.frame_slot,
            reader: frame.reader,
        };
        self.record_request(command_buffer, &request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_stages_without_statistics_are_accepted() {
        assert_eq!(
            check_plane_stages(IspStageSet::ALL.without(IspStage::AwbStatistics)),
            Ok(())
        );
        // Стадии хвоста можно выключать как обычно (A/B-замер цены).
        let without_tone = IspStageSet::ALL
            .without(IspStage::AwbStatistics)
            .without(IspStage::Tone)
            .without(IspStage::LookLut);
        assert_eq!(check_plane_stages(without_tone), Ok(()));
    }

    #[test]
    fn statistics_request_is_its_own_refusal() {
        assert_eq!(
            check_plane_stages(IspStageSet::ALL),
            Err(ViewfinderError::AwbStatisticsNeedCameraSource)
        );
    }

    #[test]
    fn switching_off_a_stage_of_the_plane_writer_names_that_stage() {
        for stage in STAGES_APPLIED_BY_PLANE_WRITER {
            let stages = IspStageSet::ALL.without(IspStage::AwbStatistics).without(stage);
            assert_eq!(
                check_plane_stages(stages),
                Err(ViewfinderError::StageAppliedByPlaneWriter { stage }),
                "{stage:?}"
            );
        }
    }
}
