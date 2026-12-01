//! Учебная стадия «среднее соседей одного цвета». НЕ шумодав и не кандидат: она доказывает режим шва «чтение
//! соседей» на настоящем GPU — стадия читает окрестность из входа и пишет весь выход (мозаику) без полнокадровой
//! копии (формулы — `shaders/teaching_neighbour_mean.comp`).
//!
//! `выход = текущий + s · (среднее одноцветных соседей 3×3 − текущий)`. На глаз — размытие мозаики по каналам.
//! При `s = 0` выход равен входу бит-в-бит.

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, NeighbourPlanes, QualityError,
};

use crate::descriptor::{StageDescriptor, StageId};
use crate::knob::{KnobId, KnobScale, KnobSpec, KnobUnit, StageKnob};
use crate::registry::{StageCreateError, StageFactory};
use crate::shaders::blobs;
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};

/// Ручка «Сила».
pub const STRENGTH: KnobSpec = KnobSpec {
    id: KnobId("strength"),
    title: "Сила",
    hint: "Насколько пиксель заменяется средним соседей того же цвета. 0 — картинка без изменений, 1 — полное \
           среднее. Учебная ручка: проверка шва «чтение соседей», не шумодав.",
    unit: KnobUnit::Fraction,
    min: 0.0,
    max: 1.0,
    default: 1.0,
    scale: KnobScale::Linear,
};

/// Описание стадии.
pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("teaching_neighbour_mean"),
    title: "Учебная: среднее соседей",
    hint: "Заменяет пиксель средним соседей того же цвета (3×3 по мозаике). Нужна, чтобы проверить шов «чтение \
           соседей»: вход читается целиком, выход пишется без копии.",
    knobs: &[StageKnob::Number(STRENGTH)],
    inputs: &[],
    // Читает окрестность пикселя: на месте гонялась бы сама с собой.
    access: MosaicStageAccess::ReadNeighbours,
};

/// Строка реестра.
pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create,
};

/// Размер push-констант (`MeanPush` в шейдере): ширина, высота, сила.
const PUSH_CONSTANT_BYTES: u32 = 12;
/// Рабочая группа 16×16: каждая нить пишет свой пиксель, форма группы на результат не влияет.
const WORKGROUP_SIDE: u32 = 16;
/// Привязки шейдера: вход (только чтение) и выход.
const BINDINGS: [BindingKind; 2] = [BindingKind::ReadOnlyStorageBuffer, BindingKind::ReadWriteStorageBuffer];

/// Учебная стадия (см. модуль).
pub struct TeachingNeighbourMean {
    descriptor: &'static StageDescriptor,
    pipeline: ComputePipeline,
    local: LocalSize,
    extent: vk::Extent2D,
    strength: f32,
}

impl std::fmt::Debug for TeachingNeighbourMean {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "TeachingNeighbourMean(`{}`, {:?}, s = {})",
            self.descriptor.id, self.extent, self.strength
        )
    }
}

fn create(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    TeachingNeighbourMean::new(setup, &STAGE).map(|stage| Box::new(stage) as Box<dyn LabStage>)
}

impl TeachingNeighbourMean {
    /// Создаёт пайплайн под описание `descriptor`: обычно [`STAGE`]; тесты подают копию под другим именем, чтобы
    /// поставить две такие стадии в одну цепочку. Описание обязано читать соседей и иметь ручку [`STRENGTH`].
    pub fn new(setup: &StageGpuSetup<'_>, descriptor: &'static StageDescriptor) -> Result<Self, StageCreateError> {
        validate_descriptor(descriptor)?;
        let gpu = |source| StageCreateError::Gpu {
            stage: descriptor.id.0,
            source,
        };
        let local = LocalSize::new(WORKGROUP_SIDE, WORKGROUP_SIDE).map_err(gpu)?;
        local.validate_for_device(setup.context).map_err(gpu)?;
        let pipeline = ComputePipeline::new(
            setup.context,
            &ComputePipelineDesc {
                label: "lab-teaching-neighbour-mean",
                spirv: blobs::TEACHING_NEIGHBOUR_MEAN_COMP,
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
                frame_slots: setup.frame_slots,
            },
        )
        .map_err(gpu)?;
        Ok(Self {
            descriptor,
            pipeline,
            local,
            extent: setup.extent,
            // f64 → f32: ручка 0…1, точность f32 с запасом.
            strength: STRENGTH.default as f32,
        })
    }

    fn push_bytes(&self) -> Vec<u8> {
        [self.extent.width, self.extent.height]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .chain(self.strength.to_ne_bytes())
            .collect()
    }

    fn groups(&self) -> WorkgroupCount {
        WorkgroupCount::covering(self.extent.width, self.extent.height, self.local)
    }

    /// Плоскости кадра стадии; кадр, разложенный «на месте», или три буфера, среди которых есть совпадающие, —
    /// отказ (на месте стадия гонялась бы сама с собой).
    fn neighbour_planes<'frame>(
        &self,
        frame: &MosaicStageFrame<'frame>,
    ) -> Result<NeighbourPlanes<'frame>, QualityError> {
        match frame.planes {
            MosaicStagePlanes::ReadNeighbours(planes) => {
                planes.check_distinct()?;
                Ok(planes)
            }
            MosaicStagePlanes::InPlace { .. } => Err(QualityError::InvalidInput {
                what: format!(
                    "стадия `{}` читает соседей, а кадр разложен «на месте»",
                    self.descriptor.id
                ),
            }),
        }
    }
}

/// Описание подходит этой стадии: режим «чтение соседей» и ручка силы (иначе ручка молча не действовала бы).
fn validate_descriptor(descriptor: &'static StageDescriptor) -> Result<(), StageCreateError> {
    let problem = if descriptor.access != MosaicStageAccess::ReadNeighbours {
        Some("описание должно объявлять режим «чтение соседей»")
    } else if descriptor.knob(STRENGTH.id.0).is_none() {
        Some("в описании нет ручки `strength`")
    } else {
        None
    };
    match problem {
        None => Ok(()),
        Some(what) => Err(StageCreateError::Input {
            stage: descriptor.id.0,
            source: QualityError::InvalidInput { what: what.to_owned() },
        }),
    }
}

impl MosaicStage for TeachingNeighbourMean {
    fn access(&self) -> MosaicStageAccess {
        self.descriptor.access
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.neighbour_planes(frame)?;
        if frame.extent != self.extent {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "стадия `{}` создана под {:?}, а мозаика {:?}",
                    self.descriptor.id, self.extent, frame.extent
                ),
            });
        }
        self.pipeline
            .check_dispatch_shape(PUSH_CONSTANT_BYTES as usize, self.groups())?;
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.check(frame)?;
        let planes = self.neighbour_planes(frame)?;
        // Вход — только для чтения (привязка `ReadOnlyStorageBuffer`): запись во вход отвергается ещё при записи
        // набора дескрипторов. Черновик стадии не нужен.
        self.pipeline.bind(
            frame.frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: planes.input.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: planes.output.read_write_binding(),
                },
            ],
        )?;
        self.pipeline
            .record_dispatch(command_buffer, frame.frame_slot, &self.push_bytes(), self.groups())?;
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipeline.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}

impl LabStage for TeachingNeighbourMean {
    fn descriptor(&self) -> &'static StageDescriptor {
        self.descriptor
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        if let Some(strength) = knobs.value(STRENGTH.id) {
            // f64 → f32: ручка 0…1, точность f32 с запасом.
            self.strength = strength.get() as f32;
        }
    }

    fn reset_memory(&mut self, _reason: MemoryReset) {}

    fn memory_state(&self) -> StageMemoryState {
        StageMemoryState::Stateless
    }
}
