//! Срез мозаики стенда: копия плоскости мозаики «до» и «после» стадий набора, чтобы по ней строить вид «что
//! убрано» и считать меры шумодава (план `denoise`, сессия 03).
//!
//! # Владение
//! * Срез принадлежит стороне стенда ([`super::quality_side::QualitySide`]), а не продукту: продуктовый шов
//!   `MosaicStage` остаётся как есть, срез — обёртка [`TappedChain`] вокруг цепочки стадий (режим шва — режим
//!   цепочки: «до» читается из входа стадии, «после» — из её выхода, то есть из мозаики).
//! * Буферы выделяются лениво и только когда срез просили ([`TapDemand::Wanted`]): плоскость кадра 12 Мп — 48 МБ,
//!   «до» и «после» вместе ≈ 100 МБ видеопамяти, держать их всегда нельзя.
//!
//! # Что в срезе
//! Плоскость на входе шва: `f32` на отсчёт, после уровней (чёрный вычтен и обрезан снизу нулём, виньетирование и
//! баланс белого применены, сверху — белая точка). Это значения ДО Menon, тона и вида.
//! * «До» — плоскость как её получила цепочка стадий (вход шва: мозаика или, при стадии «чтение соседей», отдельная
//!   плоскость выхода уровней).
//! * «После» — она же после включённых стадий. Если включённых стадий нет, «после» равно «до» по определению:
//!   второй буфер не создаётся и не копируется, [`MosaicTap::planes`] отдаёт «до» дважды ([`AfterPlane::SameAsBefore`]).
//!
//! # Порядок команд кадра
//! копия «до» → барьер → стадии → барьер → копия «после». Барьер перед копией «до» и после копии «после» ставит
//! цепочка V4 продукта (контракт `MosaicStage`). Запись «после» в буфер видна последующим проходам стенда барьером,
//! который ставит владелец кадра (`frame_job`) перед ними.

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use lab_stages::StageChain;

use super::shader_blobs as blobs;

/// Размер рабочей группы по каждой оси: копия поэлементная, форма группы на результат не влияет.
const WORKGROUP_SIDE: u32 = 16;
/// Размер push-констант (`CopyPush`): ширина и высота плоскости.
const PUSH_CONSTANT_BYTES: u32 = 8;
/// Привязки шейдера: источник (только чтение) и приёмник.
const BINDINGS: [BindingKind; 2] = [BindingKind::ReadOnlyStorageBuffer, BindingKind::ReadWriteStorageBuffer];
/// Байт на отсчёт плоскости (`f32`).
const BYTES_PER_SAMPLE: u64 = 4;
/// Номера наборов дескрипторов пайплайна: у каждой копии кадра свой (в одном командном буфере наборы не
/// переписываются).
const SLOT_BEFORE: usize = 0;
const SLOT_AFTER: usize = 1;

/// Нужен ли срез.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TapDemand {
    /// Срез не нужен: цепочка стадий записывается как в продукте, ни одной лишней команды.
    #[default]
    Off,
    /// Срез нужен: «до» и (если стадии включены) «после» копируются каждый кадр.
    Wanted,
}

/// Ошибка среза.
#[derive(Debug, thiserror::Error)]
pub enum TapError {
    /// Ошибка GPU (создание буфера или пайплайна, привязка, чтение).
    #[error("срез мозаики: GPU: {0}")]
    Gpu(#[from] GpuError),
    /// Срез просили, но кадр ещё не записан, или буферы не подготовлены под размер кадра.
    #[error("срез мозаики: {what}")]
    NotReady {
        /// Что именно не готово.
        what: &'static str,
    },
}

/// Какие плоскости записал последний кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recorded {
    /// Кадр со срезом не записывался.
    Nothing,
    /// Записано только «до» (набор без включённых стадий).
    BeforeOnly,
    /// Записаны «до» и «после».
    BeforeAndAfter,
}

/// Откуда читать «после».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterPlane {
    /// «После» — отдельный буфер.
    Separate,
    /// Включённых стадий не было: «после» равно «до» по определению (читается тот же буфер).
    SameAsBefore,
}

/// Плоскости последнего кадра со срезом.
pub struct TapPlanes<'a> {
    /// Плоскость «до».
    pub before: &'a DeviceBuffer,
    /// Плоскость «после» (тот же буфер, что «до», если стадий не было).
    pub after: &'a DeviceBuffer,
    /// Как получено «после».
    pub after_kind: AfterPlane,
    /// Размер плоскости (полезная область кадра).
    pub extent: vk::Extent2D,
}

/// Срез мозаики (см. модуль).
pub struct MosaicTap {
    pipeline: ComputePipeline,
    local: LocalSize,
    context: GpuContext,
    demand: TapDemand,
    before: Option<DeviceBuffer>,
    after: Option<DeviceBuffer>,
    /// Размер, под который выделены буферы.
    extent: Option<vk::Extent2D>,
    recorded: Recorded,
}

impl std::fmt::Debug for MosaicTap {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "MosaicTap({:?}, {:?}, {:?})",
            self.demand, self.extent, self.recorded
        )
    }
}

impl MosaicTap {
    /// Создаёт пайплайн копии. Буферы среза не выделяются, пока срез не просили.
    pub fn new(context: &GpuContext) -> Result<Self, TapError> {
        let local = LocalSize::new(WORKGROUP_SIDE, WORKGROUP_SIDE)?;
        local.validate_for_device(context)?;
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-tap-copy",
                spirv: blobs::TAP_COPY_COMP,
                bindings: &BINDINGS,
                push_constant_bytes: PUSH_CONSTANT_BYTES,
                specialization: &[
                    SpecializationConstant {
                        constant_id: 0,
                        value: local.x.get(),
                    },
                    SpecializationConstant {
                        constant_id: 1,
                        value: local.y.get(),
                    },
                ],
                frame_slots: 2,
            },
        )?;
        Ok(Self {
            pipeline,
            local,
            context: context.clone(),
            demand: TapDemand::Off,
            before: None,
            after: None,
            extent: None,
            recorded: Recorded::Nothing,
        })
    }

    /// Нужен ли срез. Выключение освобождает буферы (видеопамять под них больше не нужна).
    pub fn set_demand(&mut self, demand: TapDemand) {
        self.demand = demand;
        if demand == TapDemand::Off {
            self.before = None;
            self.after = None;
            self.extent = None;
            self.recorded = Recorded::Nothing;
        }
    }

    /// Нужен ли срез сейчас.
    pub fn demand(&self) -> TapDemand {
        self.demand
    }

    /// Готовит буферы под кадр `extent` (до записи команд кадра): «до» всегда, «после» — только если в кадре будут
    /// включённые стадии. Звать, когда GPU не читает буферы (кадр дождан).
    pub fn prepare(&mut self, extent: vk::Extent2D, needs_after: bool) -> Result<(), TapError> {
        if self.demand == TapDemand::Off {
            return Ok(());
        }
        if self.extent != Some(extent) {
            self.before = None;
            self.after = None;
            self.extent = Some(extent);
        }
        let plane_bytes = u64::from(extent.width) * u64::from(extent.height) * BYTES_PER_SAMPLE;
        if self.before.is_none() {
            self.before = Some(DeviceBuffer::new(&self.context, plane_bytes)?);
        }
        if needs_after && self.after.is_none() {
            self.after = Some(DeviceBuffer::new(&self.context, plane_bytes)?);
        }
        Ok(())
    }

    /// Плоскости последнего записанного кадра со срезом (`None` — такого кадра нет).
    pub fn planes(&self) -> Option<TapPlanes<'_>> {
        let extent = self.extent?;
        let before = self.before.as_ref()?;
        match self.recorded {
            Recorded::Nothing => None,
            Recorded::BeforeOnly => Some(TapPlanes {
                before,
                after: before,
                after_kind: AfterPlane::SameAsBefore,
                extent,
            }),
            Recorded::BeforeAndAfter => Some(TapPlanes {
                before,
                after: self.after.as_ref()?,
                after_kind: AfterPlane::Separate,
                extent,
            }),
        }
    }

    /// Читает «до» на CPU (блокирует до завершения GPU; кадр должен быть дождан).
    pub fn read_before_blocking(&self) -> Result<Vec<f32>, TapError> {
        let planes = self.planes().ok_or(TapError::NotReady {
            what: "кадра со срезом ещё не было",
        })?;
        read_plane(planes.before)
    }

    /// Читает «после» на CPU. Без включённых стадий — то же, что «до».
    pub fn read_after_blocking(&self) -> Result<Vec<f32>, TapError> {
        let planes = self.planes().ok_or(TapError::NotReady {
            what: "кадра со срезом ещё не было",
        })?;
        read_plane(planes.after)
    }

    /// Fence кадра сигнален: наборы дескрипторов копий снова можно переписывать.
    pub fn release_slots_after_fence(&mut self) -> Result<(), TapError> {
        self.pipeline.release_slot_after_fence(SLOT_BEFORE)?;
        self.pipeline.release_slot_after_fence(SLOT_AFTER)?;
        Ok(())
    }

    /// Записывает копию `source` → `target` через набор `slot`.
    fn record_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        source: &DeviceBuffer,
        target: CopyTarget,
        extent: vk::Extent2D,
    ) -> Result<(), QualityError> {
        let target = match target {
            CopyTarget::Before => self.before.as_ref(),
            CopyTarget::After => self.after.as_ref(),
        }
        .ok_or_else(|| QualityError::InvalidInput {
            what: "буфер среза не подготовлен (prepare не звали)".to_owned(),
        })?;
        self.pipeline.bind(
            slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: source.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: target.read_write_binding(),
                },
            ],
        )?;
        let push: Vec<u8> = [extent.width, extent.height]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .collect();
        let groups = WorkgroupCount::covering(extent.width, extent.height, self.local);
        self.pipeline.record_dispatch(command_buffer, slot, &push, groups)?;
        Ok(())
    }
}

/// Куда копировать.
#[derive(Debug, Clone, Copy)]
enum CopyTarget {
    Before,
    After,
}

/// Читает плоскость `f32` целиком.
fn read_plane(buffer: &DeviceBuffer) -> Result<Vec<f32>, TapError> {
    let bytes = buffer.read_back_blocking()?;
    Ok(bytes
        .chunks_exact(4)
        .map(|word| f32::from_ne_bytes([word[0], word[1], word[2], word[3]]))
        .collect())
}

/// Цепочка стадий со срезом: сама — стадия над мозаикой, которая копирует плоскость до и после цепочки.
pub struct TappedChain<'a> {
    chain: &'a mut StageChain,
    tap: &'a mut MosaicTap,
}

impl<'a> TappedChain<'a> {
    /// Оборачивает цепочку и срез на время записи одного кадра.
    pub fn new(chain: &'a mut StageChain, tap: &'a mut MosaicTap) -> Self {
        Self { chain, tap }
    }
}

impl MosaicStage for TappedChain<'_> {
    fn access(&self) -> MosaicStageAccess {
        // Срез только читает вход и выход шва: раскладку буферов решает цепочка стадий.
        self.chain.access()
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        if self.tap.extent != Some(frame.extent) || self.tap.before.is_none() {
            return Err(QualityError::InvalidInput {
                what: "срез не подготовлен под размер кадра".to_owned(),
            });
        }
        if self.chain.has_enabled_stages() && self.tap.after.is_none() {
            return Err(QualityError::InvalidInput {
                what: "у кадра есть включённые стадии, а буфера «после» нет".to_owned(),
            });
        }
        self.chain.check(frame)
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.tap.recorded = Recorded::Nothing;
        self.tap.record_copy(
            command_buffer,
            SLOT_BEFORE,
            frame.planes.input(),
            CopyTarget::Before,
            frame.extent,
        )?;
        if !self.chain.has_enabled_stages() {
            self.tap.recorded = Recorded::BeforeOnly;
            return Ok(());
        }
        // Стадии пишут в плоскость, которую только что читала копия «до»: чтение должно закончиться раньше.
        record_compute_pass_dependency(&self.tap.context, command_buffer);
        self.chain.record(command_buffer, frame)?;
        // Записи стадий видны копии «после».
        record_compute_pass_dependency(&self.tap.context, command_buffer);
        self.tap.record_copy(
            command_buffer,
            SLOT_AFTER,
            frame.planes.output(),
            CopyTarget::After,
            frame.extent,
        )?;
        self.tap.recorded = Recorded::BeforeAndAfter;
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.chain.release_slot_after_fence(frame_slot)
    }
}
