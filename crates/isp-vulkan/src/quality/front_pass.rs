//! [`NormalizedPlaneFrontPass`] — передний проход «разреза уровней» (план `denoise`, сессия 05, шаг 0): кадр камеры
//! (RAW10/RAW16) → нормированная плоскость мозаики f32 над всей полезной областью ([`crate::normalized_plane`]).
//!
//! # Что это и чего здесь нет
//! Это проход уровней V4 (`LevelsStage`, шейдер `quality_levels_main.glsl`) отдельным объектом: те же формулы, тот же
//! uniform кадра (`frame_parameter_bytes`) и та же карта виньетирования по слотам (`LensShadingMapBuffer`) — нового
//! шейдера нет. Следующий проход читает плоскость: видоискатель (`ViewfinderIsp::record_from_plane`), позже шумодав.
//! Стенд насыщения меряет им «цену разреза» (передний проход + видоискатель из плоскости против слитого прохода).
//! В продукт пока не встроен. Статистики AWB здесь нет (в продукте её возьмёт этот проход — сессия 08).
//!
//! # Владение
//! Плоскость одна на все слоты (как плоскости V4): кадры одной очереди упорядочены барьерами прохода. Слоты нужны
//! uniform-параметрам, карте виньетирования и наборам дескрипторов: их можно переписывать только после fence слота
//! ([`NormalizedPlaneFrontPass::release_slot_after_fence`]).
//!
//! # Стадия над плоскостью ([`NormalizedPlaneFrontPass::record_with_mosaic_stage`])
//! Тот же шов, что у цепочки V4 ([`super::MosaicStage`], модуль `mosaic_stage`): уровни → стадия → следующий проход,
//! та же раскладка [`super::MosaicStageAccess`] (`StageRoute`) и тот же [`super::MosaicStageFrame`] со смыслом плоскости
//! ([`crate::plane_meaning`]). Итог кадра всегда лежит в ОДНОЙ плоскости прохода (её отдаёт
//! [`NormalizedPlaneFrontPass::plane_for_next_pass`]):
//! * стадии нет — команды ровно те же, что у [`NormalizedPlaneFrontPass::record`], смысл не пишется;
//! * «на месте» — уровни пишут в плоскость, стадия правит её;
//! * «чтение соседей» — уровни пишут во вход стадии, стадия пишет плоскость целиком. Вход и черновик — две
//!   запасные плоскости, выделенные ОДИН раз при создании ([`NeighbourStagePlanes::Reserved`]): по
//!   `ширина × высота × 4` байта каждая (4096×3072 — 2 × 48 МиБ = 96 МиБ). Без запаса стадия «чтение соседей» —
//!   отказ до первой команды кадра, а не выделение памяти посреди кадра. Лишней полнокадровой копии нет.
//!
//! Барьеры шва — как у цепочки V4: compute → compute перед стадией и после неё (команды других стадий конвейера
//! стадия обрамляет сама). Ресурсы слота стадии освобождает её владелец после fence слота
//! ([`super::MosaicStage::release_slot_after_fence`]), рядом с [`NormalizedPlaneFrontPass::release_slot_after_fence`].
//!
//! # Параметры
//! Проход берёт из `IspParams` только уровни, баланс белого, политику белого и карту виньетирования; метод демозаика
//! ему не важен (виньетирование и белый точки всегда по отсчёту — так задумана плоскость). Поэтому одни и те же
//! параметры видоискателя (демозаик Preview) годятся и для него, и для видоискателя из плоскости.

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, ValidArea};
use isp_model::params::{CURRENT_ISP_PARAMS_VERSION, IspParams};

use super::config::{MAX_FRAME_SLOTS, WorkgroupSizeConfig, validate_workgroup};
use super::error::QualityError;
use super::frame_params::{CfaCode, FRAME_PARAMETERS_BYTES, OutputWindowOrigin, frame_parameter_bytes};
use super::input::{StreamGeneration, source_addressing};
use super::mosaic_stage::{
    LevelsTarget, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, MosaicStageSlot, NeighbourPlanes, StageRoute,
};
use super::pass::PassPushConstants;
use super::stages::LevelsStage;
use crate::lens_shading_map::{LensShadingMapBuffer, LensShadingMapLimits};
use crate::normalized_plane::NormalizedMosaicPlane;
use crate::plane_meaning::{PlaneMeaning, PlaneMeaningFacts, PlaneMeaningSlots};

/// Держит ли проход запасные плоскости для стадии «чтение соседей» (см. модуль: цена памяти).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeighbourStagePlanes {
    /// Запаса нет: годятся только стадии «на месте» (стенд цены разреза, продукт без шумодава).
    NotReserved,
    /// Две плоскости размера кадра (вход и черновик стадии) выделены при создании.
    Reserved,
}

/// Конфиг переднего прохода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalizedPlaneFrontPassConfig {
    /// Слотов кадров (uniform, карта виньетирования, наборы дескрипторов): 1…8.
    pub frame_slots: usize,
    /// Размер рабочей группы прохода.
    pub workgroup_size: WorkgroupSizeConfig,
    /// Наибольшая карта виньетирования (буфер на слот). Карта больше — ошибка кадра, а не молчаливый пропуск.
    pub lens_shading_map: LensShadingMapLimits,
    /// Запасные плоскости для стадии «чтение соседей».
    pub neighbour_stage_planes: NeighbourStagePlanes,
}

impl Default for NormalizedPlaneFrontPassConfig {
    /// Как у прохода уровней цепочки V4 (тот же шейдер — та же форма группы, см. `HEADROOM_WORKGROUP`).
    fn default() -> Self {
        Self {
            frame_slots: 2,
            workgroup_size: super::config::HEADROOM_WORKGROUP,
            lens_shading_map: LensShadingMapLimits::default(),
            neighbour_stage_planes: NeighbourStagePlanes::NotReserved,
        }
    }
}

impl NormalizedPlaneFrontPassConfig {
    /// Проверяет конфиг до создания объектов Vulkan.
    pub fn validate(&self) -> Result<(), QualityError> {
        if self.frame_slots == 0 || self.frame_slots > MAX_FRAME_SLOTS {
            return Err(QualityError::InvalidConfig {
                what: format!("frame_slots {} вне 1..={MAX_FRAME_SLOTS}", self.frame_slots),
            });
        }
        validate_workgroup(self.workgroup_size)?;
        self.lens_shading_map.validate()?;
        Ok(())
    }
}

/// Кадр переднего прохода.
#[derive(Debug, Clone, Copy)]
pub struct NormalizedPlaneFrontInput<'a> {
    /// Кадр камеры, уже забранный для compute вызывающим (`record_acquire_for(.., Compute)`); вернуть его — тоже
    /// работа вызывающего.
    pub source: &'a MosaicSource,
    /// Параметры обработки (см. модуль: важны уровни, баланс, политика белого, карта виньетирования).
    pub params: &'a IspParams,
    /// Полезная область кадра: её размер обязан совпасть с размером прохода.
    pub valid_area: ValidArea,
    /// Поколение потока (для стадии над плоскостью: сменилось — её память прошлых кадров чужая).
    pub stream: StreamGeneration,
    /// Номер кадра в потоке (для стадии над плоскостью).
    pub sequence: u64,
}

/// Передний проход (см. модуль).
///
/// Порядок полей = порядок уничтожения: проход (наборы дескрипторов ссылаются на буферы) раньше буферов.
pub struct NormalizedPlaneFrontPass {
    levels: LevelsStage,
    /// Плоскость итога кадра (её читает следующий проход при любом режиме стадии).
    plane: DeviceBuffer,
    /// Вход и черновик стадии «чтение соседей» (`None` — запас не выделен).
    neighbour_planes: Option<ReservedNeighbourPlanes>,
    frame_parameters: Vec<HostBuffer>,
    lens_shading_maps: Vec<LensShadingMapBuffer>,
    /// Смысл плоскости по слотам (пишется только в кадре со стадией).
    plane_meaning: PlaneMeaningSlots,
    extent: vk::Extent2D,
    /// Записан ли в плоскость хоть один кадр (до этого её содержимое не определено).
    plane_written: bool,
    context: GpuContext,
}

impl std::fmt::Debug for NormalizedPlaneFrontPass {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NormalizedPlaneFrontPass")
            .field("extent", &self.extent)
            .field("plane_written", &self.plane_written)
            .finish()
    }
}

impl NormalizedPlaneFrontPass {
    /// Создаёт проход для полезной области размера `extent` (чётного; на телефоне — 4096×3072 видоискателя).
    pub fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        config: &NormalizedPlaneFrontPassConfig,
    ) -> Result<Self, QualityError> {
        config.validate()?;
        // Плоскость из целых ячеек CFA 2×2 — та же проверка, что сделает читатель.
        crate::normalized_plane::check_plane_layout(extent, NormalizedMosaicPlane::bytes_for(extent)).map_err(
            |error| QualityError::InvalidConfig {
                what: error.to_string(),
            },
        )?;
        let local = validate_workgroup(config.workgroup_size)?;
        // Размер группы из конфига — против лимитов ЭТОГО устройства.
        local.validate_for_device(context)?;
        let slots = config.frame_slots;
        let frame_parameters = (0..slots)
            .map(|_| HostBuffer::new(context, FRAME_PARAMETERS_BYTES, HostBufferUsage::UniformParameters))
            .collect::<Result<Vec<_>, _>>()?;
        let lens_shading_maps = (0..slots)
            .map(|_| LensShadingMapBuffer::new(context, config.lens_shading_map))
            .collect::<Result<Vec<_>, _>>()?;
        let plane_bytes = NormalizedMosaicPlane::bytes_for(extent);
        let neighbour_planes = match config.neighbour_stage_planes {
            NeighbourStagePlanes::NotReserved => None,
            NeighbourStagePlanes::Reserved => Some(ReservedNeighbourPlanes {
                input: DeviceBuffer::new(context, plane_bytes)?,
                scratch: DeviceBuffer::new(context, plane_bytes)?,
            }),
        };
        Ok(Self {
            levels: LevelsStage::new(context, local, slots)?,
            plane: DeviceBuffer::new(context, plane_bytes)?,
            neighbour_planes,
            frame_parameters,
            lens_shading_maps,
            plane_meaning: PlaneMeaningSlots::new(context, slots)?,
            extent,
            plane_written: false,
            context: context.clone(),
        })
    }

    /// Размер полезной области (= размер плоскости).
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Плоскость последнего записанного кадра — для следующего прохода. До первой записи —
    /// [`QualityError::NormalizedPlaneNotWritten`]: читать там нечего.
    pub fn plane_for_next_pass(&self) -> Result<NormalizedMosaicPlane<'_>, QualityError> {
        if !self.plane_written {
            return Err(QualityError::NormalizedPlaneNotWritten);
        }
        Ok(NormalizedMosaicPlane::new(&self.plane, self.extent))
    }

    /// Записывает проход кадра в `command_buffer` (вне динамического рендеринга) и отдаёт плоскость для следующего
    /// прохода. Все проверки (слот, параметры, источник против полезной области, карта, привязки, лимит групп) — до
    /// первой команды: при ошибке командный буфер не тронут.
    ///
    /// Команды: барьер compute → compute (прошлые читатели плоскости закончили) → dispatch уровней → барьер
    /// compute → compute (запись плоскости видна compute-проходам, записанным после этого вызова).
    pub fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        input: &NormalizedPlaneFrontInput<'_>,
    ) -> Result<NormalizedMosaicPlane<'_>, QualityError> {
        self.record_with_mosaic_stage(command_buffer, frame_slot, input, MosaicStageSlot::Empty)
    }

    /// То же, что [`Self::record`], но после уровней записывается стадия над плоскостью (см. модуль). С
    /// [`MosaicStageSlot::Empty`] команды те же, что у [`Self::record`]. Проверки стадии ([`super::MosaicStage::check`])
    /// — вместе с проверками прохода, до первой команды; стадия «чтение соседей» без запасных плоскостей —
    /// [`QualityError::InvalidInput`] до команд.
    ///
    /// Команды со стадией: барьер → уровни → барьер → стадия → барьер (итог стадии виден следующему проходу).
    pub fn record_with_mosaic_stage(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        input: &NormalizedPlaneFrontInput<'_>,
        mut mosaic_stage: MosaicStageSlot<'_>,
    ) -> Result<NormalizedMosaicPlane<'_>, QualityError> {
        self.check_slot(frame_slot)?;
        check_params_version(input.params)?;
        let addressing = source_addressing(input.source, input.valid_area, self.extent)?;
        // Режим стадии — до всего остального: от него зависит, куда пишут уровни, и есть ли для него плоскости.
        let route = StageRoute::for_slot(&mosaic_stage);
        self.check_route_planes(route)?;
        // Uniform и карта слота свободны от GPU — контракт слота; это ещё не команды.
        let parameters = &mut self.frame_parameters[frame_slot];
        parameters.write_bytes(
            0,
            &frame_parameter_bytes(input.params, addressing, OutputWindowOrigin::WHOLE_FRAME),
        )?;
        let parameters_binding = parameters.binding();
        let shading_map = &mut self.lens_shading_maps[frame_slot];
        shading_map.prepare(
            &input.params.lens_shading,
            PixelSize::new(self.extent.width, self.extent.height),
        )?;
        let shading_binding = shading_map.binding();
        // Смысл плоскости — из тех же параметров и той же карты, что у уровней; без стадии не пишется.
        let meaning = match &mosaic_stage {
            MosaicStageSlot::Empty => None,
            MosaicStageSlot::Stage(_) => Some(self.plane_meaning.prepare(
                frame_slot,
                PlaneMeaningFacts::for_levels_pass(input.params, self.extent),
                shading_binding,
            )?),
        };
        let push = PassPushConstants::geometry(self.extent, CfaCode::from_pattern(input.params.pattern));
        // Поля по отдельности: уровни берутся изменяемо, плоскости — только для привязки.
        let levels_output = match route.levels_target() {
            LevelsTarget::FinalPlane => &self.plane,
            LevelsTarget::NeighbourStageInput => &reserved(self.neighbour_planes.as_ref())?.input,
        };
        self.levels.bind_and_check(
            frame_slot,
            input.source,
            parameters_binding,
            shading_binding,
            levels_output,
            &push,
        )?;
        if let (MosaicStageSlot::Stage(stage), Some(meaning)) = (&mosaic_stage, &meaning) {
            stage.check(&self.stage_frame(route, frame_slot, input, meaning)?)?;
        }

        // --- Команды: дальше ошибок проверки быть не может ---
        record_compute_pass_dependency(&self.context, command_buffer);
        self.levels.record(command_buffer, frame_slot, input.source, &push)?;
        record_compute_pass_dependency(&self.context, command_buffer);
        if let (MosaicStageSlot::Stage(stage), Some(meaning)) = (&mut mosaic_stage, &meaning) {
            let frame = self.stage_frame(route, frame_slot, input, meaning)?;
            stage.record(command_buffer, &frame)?;
            record_compute_pass_dependency(&self.context, command_buffer);
        }
        self.plane_written = true;
        Ok(NormalizedMosaicPlane::new(&self.plane, self.extent))
    }

    /// Fence слота сигнален: наборы дескрипторов слота снова можно переписывать. Звать ОБЯЗАТЕЛЬНО между двумя
    /// `record` одного слота (иначе второй — `InvalidState` из `ComputePipeline::bind`).
    pub fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), QualityError> {
        self.check_slot(frame_slot)?;
        Ok(self.levels.release_slot_after_fence(frame_slot)?)
    }

    /// Есть ли у прохода плоскости под раскладку `route` (до записи чего-либо в кадр).
    fn check_route_planes(&self, route: StageRoute) -> Result<(), QualityError> {
        if route.levels_target() == LevelsTarget::NeighbourStageInput && self.neighbour_planes.is_none() {
            return Err(QualityError::InvalidInput {
                what: "стадия «чтение соседей» над нормированной плоскостью, а запасные плоскости не выделены \
                       (NeighbourStagePlanes::Reserved в конфиге прохода)"
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn reserved_neighbour_planes(&self) -> Result<&ReservedNeighbourPlanes, QualityError> {
        reserved(self.neighbour_planes.as_ref())
    }

    /// Кадр стадии: плоскости по раскладке `route` (итог — всегда [`Self::plane`]), размер, CFA, слот, поток, смысл.
    fn stage_frame<'frame>(
        &'frame self,
        route: StageRoute,
        frame_slot: usize,
        input: &NormalizedPlaneFrontInput<'_>,
        meaning: &'frame PlaneMeaning,
    ) -> Result<MosaicStageFrame<'frame>, QualityError> {
        let planes = match route {
            StageRoute::NoStage => {
                // Сюда зовут только при поданной стадии: `NoStage` — дефект прохода, отказ, а не паника.
                return Err(QualityError::InvalidInput {
                    what: "стадия подана, а раскладка кадра — без стадии (дефект переднего прохода)".to_owned(),
                });
            }
            StageRoute::Stage(MosaicStageAccess::InPlace) => MosaicStagePlanes::InPlace { mosaic: &self.plane },
            StageRoute::Stage(MosaicStageAccess::ReadNeighbours) => {
                let reserved = self.reserved_neighbour_planes()?;
                MosaicStagePlanes::ReadNeighbours(NeighbourPlanes {
                    input: &reserved.input,
                    scratch: &reserved.scratch,
                    output: &self.plane,
                })
            }
        };
        Ok(MosaicStageFrame {
            planes,
            extent: self.extent,
            pattern: input.params.pattern,
            frame_slot,
            stream: input.stream,
            sequence: input.sequence,
            meaning,
        })
    }

    fn check_slot(&self, frame_slot: usize) -> Result<(), QualityError> {
        if frame_slot >= self.frame_parameters.len() {
            return Err(QualityError::InvalidInput {
                what: format!("слот {frame_slot} вне 0..{}", self.frame_parameters.len()),
            });
        }
        Ok(())
    }
}

/// Вход и черновик стадии «чтение соседей» (по плоскости размера кадра; см. модуль о цене памяти).
struct ReservedNeighbourPlanes {
    input: DeviceBuffer,
    scratch: DeviceBuffer,
}

/// Запасные плоскости или отказ (их нет — раскладка «чтение соседей» не проверена `check_route_planes`).
fn reserved(planes: Option<&ReservedNeighbourPlanes>) -> Result<&ReservedNeighbourPlanes, QualityError> {
    planes.ok_or_else(|| QualityError::InvalidInput {
        what: "запасные плоскости стадии «чтение соседей» не выделены".to_owned(),
    })
}

/// Параметры собраны той же моделью обработки, под которую написан шейдер уровней.
fn check_params_version(params: &IspParams) -> Result<(), QualityError> {
    if params.version != CURRENT_ISP_PARAMS_VERSION {
        return Err(QualityError::UnsupportedParams {
            what: format!(
                "версия параметров {:?}, шейдер уровней написан под {CURRENT_ISP_PARAMS_VERSION:?}",
                params.version
            ),
        });
    }
    Ok(())
}
