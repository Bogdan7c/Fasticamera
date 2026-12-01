//! Учебная стадия «эхо прошлого кадра». НЕ шумодав и не кандидат: она доказывает шов стадии на настоящем GPU —
//! ручку без пересборки шейдера и память прошлых кадров со сбросом (формулы — `shaders/teaching_echo.comp`).
//!
//! `выход = текущий + w · (память − текущий)`, `память = выход`. При движении видны «призраки» — так и задумано:
//! на глаз видно, что память работает и что перемотка её сбрасывает.

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::device_buffer::DeviceBuffer;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, QualityError, StreamGeneration,
};

use crate::descriptor::{StageDescriptor, StageId, StageInput};
use crate::knob::{KnobId, KnobScale, KnobSpec, KnobUnit, StageKnob};
use crate::registry::{StageCreateError, StageFactory};
use crate::shaders::blobs;
use crate::stage::{LabStage, MemoryReset, StageGpuSetup, StageKnobs, StageMemoryState};

/// Ручка «Доля прошлого кадра».
pub const HISTORY_WEIGHT: KnobSpec = KnobSpec {
    id: KnobId("history_weight"),
    title: "Доля прошлого кадра",
    hint: "Сколько прошлого кадра подмешивается к текущему. 0 — картинка без изменений; \
           ближе к 0,9 — длинный «хвост» за движением. Учебная ручка: проверка шва, не шумодав.",
    unit: KnobUnit::Fraction,
    min: 0.0,
    max: 0.9,
    default: 0.5,
    scale: KnobScale::Linear,
};

/// Описание стадии.
pub const STAGE: StageDescriptor = StageDescriptor {
    id: StageId("teaching_echo"),
    title: "Учебная: эхо прошлого кадра",
    hint: "Смешивает кадр с памятью прошлых кадров. Нужна, чтобы проверить ручки и сброс памяти при перемотке.",
    knobs: &[StageKnob::Number(HISTORY_WEIGHT)],
    inputs: &[StageInput::PreviousFrames],
    // Поэлементная: каждая нить читает и пишет только свой пиксель мозаики и памяти.
    access: MosaicStageAccess::InPlace,
};

/// Строка реестра.
pub const FACTORY: StageFactory = StageFactory {
    descriptor: &STAGE,
    create,
};

/// Размер push-констант (`EchoPush` в шейдере): ширина, высота, режим, вес.
const PUSH_CONSTANT_BYTES: u32 = 16;
/// Режим шейдера «памяти нет: начать её с текущего кадра».
const MODE_START_MEMORY: u32 = 0;
/// Режим шейдера «смешать с памятью».
const MODE_BLEND: u32 = 1;
/// Рабочая группа 16×16: стадия поэлементная, форма группы на результат не влияет.
const WORKGROUP_SIDE: u32 = 16;
/// Привязки шейдера: мозаика (на месте) и память.
const BINDINGS: [BindingKind; 2] = [BindingKind::ReadWriteStorageBuffer, BindingKind::ReadWriteStorageBuffer];

/// Что в памяти стадии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Memory {
    /// Памяти нет.
    Empty,
    /// Память начата на потоке `stream`, в неё вошло `frames` кадров.
    Holding { stream: StreamGeneration, frames: u64 },
}

/// Учебная стадия (см. модуль).
pub struct TeachingEcho {
    pipeline: ComputePipeline,
    memory_plane: DeviceBuffer,
    local: LocalSize,
    extent: vk::Extent2D,
    history_weight: f32,
    memory: Memory,
}

impl std::fmt::Debug for TeachingEcho {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "TeachingEcho({:?}, w = {}, {:?})",
            self.extent, self.history_weight, self.memory
        )
    }
}

fn create(setup: &StageGpuSetup<'_>) -> Result<Box<dyn LabStage>, StageCreateError> {
    TeachingEcho::new(setup).map(|stage| Box::new(stage) as Box<dyn LabStage>)
}

impl TeachingEcho {
    /// Создаёт пайплайн и плоскость памяти размера мозаики.
    pub fn new(setup: &StageGpuSetup<'_>) -> Result<Self, StageCreateError> {
        let gpu = |source| StageCreateError::Gpu {
            stage: STAGE.id.0,
            source,
        };
        let local = LocalSize::new(WORKGROUP_SIDE, WORKGROUP_SIDE).map_err(gpu)?;
        local.validate_for_device(setup.context).map_err(gpu)?;
        let pipeline = ComputePipeline::new(
            setup.context,
            &ComputePipelineDesc {
                label: "lab-teaching-echo",
                spirv: blobs::TEACHING_ECHO_COMP,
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
        let plane_bytes = u64::from(setup.extent.width) * u64::from(setup.extent.height) * 4;
        let memory_plane = DeviceBuffer::new(setup.context, plane_bytes).map_err(gpu)?;
        Ok(Self {
            pipeline,
            memory_plane,
            local,
            extent: setup.extent,
            history_weight: HISTORY_WEIGHT.default as f32,
            memory: Memory::Empty,
        })
    }

    /// Режим шейдера для кадра потока `stream`: памяти нет или она с другого потока — начать заново.
    fn mode_for(&self, stream: StreamGeneration) -> u32 {
        match self.memory {
            Memory::Holding { stream: held, .. } if held == stream => MODE_BLEND,
            Memory::Holding { .. } | Memory::Empty => MODE_START_MEMORY,
        }
    }

    fn push_bytes(&self, mode: u32) -> Vec<u8> {
        [self.extent.width, self.extent.height, mode]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .chain(self.history_weight.to_ne_bytes())
            .collect()
    }

    fn groups(&self) -> WorkgroupCount {
        WorkgroupCount::covering(self.extent.width, self.extent.height, self.local)
    }
}

/// Плоскость, которую стадия правит на месте; кадр, разложенный под другой режим, — отказ (дефект вызывающего).
fn in_place_mosaic<'frame>(frame: &MosaicStageFrame<'frame>) -> Result<&'frame DeviceBuffer, QualityError> {
    match frame.planes {
        MosaicStagePlanes::InPlace { mosaic } => Ok(mosaic),
        MosaicStagePlanes::ReadNeighbours(_) => Err(QualityError::InvalidInput {
            what: format!(
                "стадия `{}` поэлементная, а кадр разложен под «чтение соседей»",
                STAGE.id
            ),
        }),
    }
}

impl MosaicStage for TeachingEcho {
    fn access(&self) -> MosaicStageAccess {
        STAGE.access
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        in_place_mosaic(frame)?;
        if frame.extent != self.extent {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "стадия `{}` создана под {:?}, а мозаика {:?}",
                    STAGE.id, self.extent, frame.extent
                ),
            });
        }
        self.pipeline
            .check_dispatch_shape(PUSH_CONSTANT_BYTES as usize, self.groups())?;
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.check(frame)?;
        let mosaic = in_place_mosaic(frame)?;
        // Те же ресурсы, что уже в наборе слота, — пустая операция (контракт `ComputePipeline::bind`).
        self.pipeline.bind(
            frame.frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: mosaic.read_write_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: self.memory_plane.read_write_binding(),
                },
            ],
        )?;
        let mode = self.mode_for(frame.stream);
        self.pipeline
            .record_dispatch(command_buffer, frame.frame_slot, &self.push_bytes(mode), self.groups())?;
        self.memory = match (mode, self.memory) {
            (MODE_BLEND, Memory::Holding { stream, frames }) => Memory::Holding {
                stream,
                frames: frames + 1,
            },
            _ => Memory::Holding {
                stream: frame.stream,
                frames: 1,
            },
        };
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipeline.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}

impl LabStage for TeachingEcho {
    fn descriptor(&self) -> &'static StageDescriptor {
        &STAGE
    }

    fn apply_knobs(&mut self, knobs: &StageKnobs) {
        if let Some(weight) = knobs.value(HISTORY_WEIGHT.id) {
            // f64 → f32: ручка 0…0,9, точность f32 с запасом.
            self.history_weight = weight.get() as f32;
        }
    }

    fn reset_memory(&mut self, _reason: MemoryReset) {
        self.memory = Memory::Empty;
    }

    fn memory_state(&self) -> StageMemoryState {
        match self.memory {
            Memory::Empty => StageMemoryState::Empty,
            Memory::Holding { frames, .. } => StageMemoryState::Holding { frames },
        }
    }
}
