//! Стадия-пробник смысла плоскости для GPU-тестов (`tests/plane_meaning.rs`): встаёт в шов над мозаикой любого
//! писателя (цепочка V4, передний проход), запоминает CPU-факты, которые ей одолжили, и шейдером
//! `test_plane_meaning_probe.comp` записывает для каждого отсчёта ответы заголовка `mosaic_plane_meaning.glsl`.
//!
//! Подключается тестовым бинарём (`mod plane_meaning_support;`).

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "помощник тестов: падение — способ сообщить о провале; не всё нужно каждому бинарю"
)]

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use isp_vulkan::plane_meaning::{PlaneMeaningBindings, PlaneMeaningFacts};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, QualityError};
use isp_vulkan::shaders::blobs;

/// Сторона группы шейдера пробника (литерал `local_size` в шейдере).
const PROBE_WORKGROUP_SIDE: u32 = 8;
/// Байт на отсчёт в выходе пробника (`ProbeSample`).
const PROBE_SAMPLE_BYTES: u64 = 20;
/// Push-константы: ширина и высота.
const PROBE_PUSH_BYTES: u32 = 8;
/// Привязки: uniform смысла, карта, плоскость (чтение), выход пробника.
const PROBE_BINDINGS: [BindingKind; 4] = [
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadWriteStorageBuffer,
];

/// Ответы заголовка для одного отсчёта плоскости.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbedSample {
    /// Значение плоскости, которое видела стадия.
    pub value: f32,
    /// `plane_sample_gain`.
    pub sample_gain: f32,
    /// `plane_clip_level`.
    pub clip_level: f32,
    /// `plane_shading_gain`.
    pub shading_gain: f32,
    /// `plane_sample_clipped(xy, значение плоскости)`.
    pub clipped: bool,
    /// `plane_sample_saturated_or_clipped(xy, значение плоскости)`.
    pub saturated_or_clipped: bool,
    /// `plane_lens_shading_applied()`.
    pub shading_applied: bool,
    /// `plane_sample_color` (0 красный, 1 зелёный, 2 синий).
    pub color: u32,
}

/// Стадия-пробник «на месте»: плоскость только читает, ничего в ней не меняет.
pub struct MeaningProbe {
    pipeline: ComputePipeline,
    output: DeviceBuffer,
    extent: vk::Extent2D,
    local: LocalSize,
    /// Факты, которые стадия получила в последнем записанном кадре.
    seen: Option<PlaneMeaningFacts>,
}

impl MeaningProbe {
    pub fn new(context: &GpuContext, extent: vk::Extent2D) -> Self {
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "test-plane-meaning-probe",
                spirv: blobs::TEST_PLANE_MEANING_PROBE_COMP,
                bindings: &PROBE_BINDINGS,
                push_constant_bytes: PROBE_PUSH_BYTES,
                specialization: &[],
                frame_slots: 1,
            },
        )
        .unwrap();
        let samples = u64::from(extent.width) * u64::from(extent.height);
        Self {
            pipeline,
            output: DeviceBuffer::new(context, samples * PROBE_SAMPLE_BYTES).unwrap(),
            extent,
            local: LocalSize::new(PROBE_WORKGROUP_SIDE, PROBE_WORKGROUP_SIDE).unwrap(),
            seen: None,
        }
    }

    /// Факты последнего кадра (паника, если кадр не записан).
    pub fn seen_facts(&self) -> &PlaneMeaningFacts {
        self.seen.as_ref().expect("пробник не записал ни одного кадра")
    }

    /// Ответы шейдера построчно (кадр дождан).
    pub fn read(&self) -> Vec<ProbedSample> {
        let bytes = self.output.read_back_blocking().unwrap();
        bytes
            .chunks_exact(PROBE_SAMPLE_BYTES as usize)
            .map(|chunk| {
                let word = |index: usize| {
                    u32::from_ne_bytes([
                        chunk[index * 4],
                        chunk[index * 4 + 1],
                        chunk[index * 4 + 2],
                        chunk[index * 4 + 3],
                    ])
                };
                let flags = word(4);
                ProbedSample {
                    value: f32::from_bits(word(0)),
                    sample_gain: f32::from_bits(word(1)),
                    clip_level: f32::from_bits(word(2)),
                    shading_gain: f32::from_bits(word(3)),
                    clipped: flags & 1 != 0,
                    saturated_or_clipped: flags & 2 != 0,
                    shading_applied: flags & 4 != 0,
                    color: (flags >> 8) & 0xFF,
                }
            })
            .collect()
    }

    fn groups(&self) -> WorkgroupCount {
        WorkgroupCount::covering(self.extent.width, self.extent.height, self.local)
    }

    fn push_bytes(&self) -> Vec<u8> {
        [self.extent.width, self.extent.height]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .collect()
    }
}

impl MosaicStage for MeaningProbe {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::InPlace
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        if frame.extent != self.extent || frame.planes.access() != MosaicStageAccess::InPlace {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "пробник создан под {:?} «на месте», кадр {:?}",
                    self.extent, frame.extent
                ),
            });
        }
        // Смысл обязан описывать ту же плоскость, что в кадре (размер и раскладка CFA).
        let facts = frame.meaning.facts();
        if facts.extent() != frame.extent || facts.pattern() != frame.pattern {
            return Err(QualityError::InvalidInput {
                what: "смысл плоскости не про эту плоскость".to_owned(),
            });
        }
        self.pipeline
            .check_dispatch_shape(PROBE_PUSH_BYTES as usize, self.groups())?;
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.check(frame)?;
        let bindings = frame.meaning.bindings();
        self.pipeline.bind(
            frame.frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: bindings.parameters(),
                },
                BindingWrite {
                    binding: 1,
                    resource: bindings.lens_shading_map(),
                },
                BindingWrite {
                    binding: 2,
                    resource: frame.planes.input().read_only_binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: self.output.read_write_binding(),
                },
            ],
        )?;
        self.pipeline
            .record_dispatch(command_buffer, frame.frame_slot, &self.push_bytes(), self.groups())?;
        self.seen = Some(frame.meaning.facts().clone());
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipeline.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}

/// Стадия «чтение соседей», которая годна по проверкам, но команд не пишет: ею проверяют отказы ДО команд.
pub struct NeighbourReaderStub;

impl MosaicStage for NeighbourReaderStub {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::ReadNeighbours
    }

    fn check(&self, _frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        Ok(())
    }

    fn record(
        &mut self,
        _command_buffer: vk::CommandBuffer,
        _frame: &MosaicStageFrame<'_>,
    ) -> Result<(), QualityError> {
        panic!("отказ обязан случиться до записи стадии")
    }

    fn release_slot_after_fence(&mut self, _frame_slot: usize) -> Result<(), QualityError> {
        Ok(())
    }
}
