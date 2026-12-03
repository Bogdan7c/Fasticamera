//! GPU-стадия коррекции горячих, холодных и статически дефектных пикселей (`MosaicStage`).
//!
//! Работает в режиме [`MosaicStageAccess::ReadNeighbours`]: читает окно 5×5 на входной плоскости
//! и целиком записывает выходную плоскость. При отсутствии модели шума или выключении ручкой
//! делает побитовую копию входа на выход.

mod pipelines;
pub mod uniforms;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::PixelSize;
use denoise_model::NoiseThresholds;
use denoise_model::hot_pixels::{DefectMapError, HotPixelParams, StaticDefectMap};
use gpu_vulkan::compute::BindingWrite;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, QualityError};
use noise_model::NoModelReason;

use self::pipelines::{HotPixelPipelines, binding};
use self::uniforms::{HOT_PIXEL_FRAME_UNIFORM_BYTES, hot_pixel_uniform_bytes};
use crate::layout::ExtentError;

/// Настройка стадии коррекции горячих пикселей.
#[derive(Debug, Clone)]
pub struct HotPixelConfig {
    pub extent: vk::Extent2D,
    pub frame_slots: usize,
    pub static_defect_map: Option<StaticDefectMap>,
}

/// Ошибка создания GPU-стадии горячих пикселей.
#[derive(Debug, thiserror::Error)]
pub enum HotPixelCreateError {
    #[error(transparent)]
    Extent(#[from] ExtentError),
    #[error("стадии горячих пикселей нужен хотя бы один слот кадра")]
    NoFrameSlots,
    #[error("статическая карта дефектов ({map_w}×{map_h}) не совпадает с плоскостью ({expected_w}×{expected_h})")]
    StaticMapExtentMismatch {
        expected_w: u32,
        expected_h: u32,
        map_w: u32,
        map_h: u32,
    },
    #[error(transparent)]
    DefectMap(#[from] DefectMapError),
    #[error("GPU: {0}")]
    Gpu(#[from] gpu_vulkan::error::GpuError),
}

/// Почему стадия отказала до записи команд.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HotPixelRefusal {
    #[error("горячие пиксели: факты кадра не поданы")]
    FactsMissing,
    #[error("горячие пиксели: факты для кадра {prepared}, а записывается кадр {frame}")]
    FactsForAnotherFrame { prepared: u64, frame: u64 },
    #[error("горячие пиксели: плоскость {actual:?} не совпадает с настроенной {expected:?}")]
    ExtentMismatch { expected: (u32, u32), actual: (u32, u32) },
    #[error("горячие пиксели: ожидается режим ReadNeighbours")]
    WrongPlaneLayout,
    #[error("горячие пиксели: входная и выходная плоскости должны различаться")]
    NeighbourPlanesShared,
    #[error("горячие пиксели: буфер плоскости {actual_bytes} байт, нужно {needed_bytes}")]
    PlaneTooSmall { needed_bytes: u64, actual_bytes: u64 },
    #[error("горячие пиксели: слот {slot} вне 0..{slots}")]
    FrameSlotOutOfRange { slot: usize, slots: usize },
}

/// Итог последнего кадра на стадии горячих пикселей.
#[derive(Debug, Clone, PartialEq)]
pub enum HotPixelGpuOutcome {
    NoFrameYet,
    Applied { static_map_used: bool },
    Bypassed(NoModelReason),
    Disabled,
    Refused(HotPixelRefusal),
    Failed,
}

#[derive(Debug, Clone)]
struct PreparedHotPixelFrame {
    sequence: u64,
    noise: NoiseThresholds,
    enabled: bool,
}

/// Исполнитель коррекции горячих, холодных и статических пикселей на GPU.
pub struct HotPixelCorrector {
    extent: vk::Extent2D,
    params: HotPixelParams,
    pipelines: HotPixelPipelines,
    frame_uniforms: Vec<HostBuffer>,
    defect_mask_buffer: DeviceBuffer,
    static_map_active: bool,
    pending: Option<PreparedHotPixelFrame>,
    outcome: HotPixelGpuOutcome,
    last_outcome_before_record: Option<HotPixelGpuOutcome>,
}

impl HotPixelCorrector {
    /// Создать стадию и заранее скомпилировать пайплайн и залить битовую карту статических дефектов.
    pub fn new(context: &GpuContext, config: HotPixelConfig) -> Result<Self, HotPixelCreateError> {
        let whole_cells = |side: u32| side >= 2 && side.is_multiple_of(2);
        if !(whole_cells(config.extent.width) && whole_cells(config.extent.height)) {
            return Err(ExtentError::NotWholeCells {
                width: config.extent.width,
                height: config.extent.height,
            }
            .into());
        }
        if config.frame_slots == 0 {
            return Err(HotPixelCreateError::NoFrameSlots);
        }
        if let Some(map) = &config.static_defect_map
            && (map.frame_size().width != config.extent.width || map.frame_size().height != config.extent.height)
        {
            return Err(HotPixelCreateError::StaticMapExtentMismatch {
                expected_w: config.extent.width,
                expected_h: config.extent.height,
                map_w: map.frame_size().width,
                map_h: map.frame_size().height,
            });
        }

        let pipelines = HotPixelPipelines::new(context, config.frame_slots)?;
        let frame_uniforms = (0..config.frame_slots)
            .map(|_| {
                HostBuffer::new(
                    context,
                    HOT_PIXEL_FRAME_UNIFORM_BYTES,
                    HostBufferUsage::UniformParameters,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        let (static_map_active, mask_bytes) = match &config.static_defect_map {
            Some(map) if !map.is_empty() => {
                let words = map.pack_bitmask(PixelSize::new(config.extent.width, config.extent.height))?;
                let mut bytes = Vec::with_capacity(words.len() * 4);
                for word in words {
                    bytes.extend_from_slice(&word.to_le_bytes());
                }
                (true, bytes)
            }
            _ => (false, vec![0u8; 4]),
        };
        let defect_mask_buffer = DeviceBuffer::new(context, mask_bytes.len() as u64)?;
        defect_mask_buffer.upload_blocking(&mask_bytes)?;

        Ok(Self {
            extent: config.extent,
            params: HotPixelParams::default(),
            pipelines,
            frame_uniforms,
            defect_mask_buffer,
            static_map_active,
            pending: None,
            outcome: HotPixelGpuOutcome::NoFrameYet,
            last_outcome_before_record: None,
        })
    }

    pub fn set_params(&mut self, params: HotPixelParams) {
        self.params = params;
    }

    pub fn params(&self) -> &HotPixelParams {
        &self.params
    }

    pub fn last_outcome(&self) -> &HotPixelGpuOutcome {
        &self.outcome
    }

    /// Откатить итог последнего записанного кадра, если командный буфер не отправили на GPU (бэклог № 27).
    pub fn note_frame_not_submitted(&mut self) {
        self.pending = None;
        if let Some(prev) = self.last_outcome_before_record.take() {
            self.outcome = prev;
        }
    }

    pub fn memory_bytes(&self) -> u64 {
        let uniforms: u64 = self.frame_uniforms.iter().map(HostBuffer::size_bytes).sum();
        self.defect_mask_buffer.size_bytes() + uniforms
    }

    /// Подать модель шума и признак включения перед записью кадра.
    pub fn prepare_frame(&mut self, sequence: FrameSequence, noise: NoiseThresholds, enabled: bool) {
        self.pending = Some(PreparedHotPixelFrame {
            sequence: sequence.0,
            noise,
            enabled,
        });
    }

    pub fn refusal_for(&self, frame: &MosaicStageFrame<'_>) -> Result<(), HotPixelRefusal> {
        let Some(prepared) = &self.pending else {
            return Err(HotPixelRefusal::FactsMissing);
        };
        if prepared.sequence != frame.sequence {
            return Err(HotPixelRefusal::FactsForAnotherFrame {
                prepared: prepared.sequence,
                frame: frame.sequence,
            });
        }
        if frame.planes.access() != self.access() {
            return Err(HotPixelRefusal::WrongPlaneLayout);
        }
        if let MosaicStagePlanes::ReadNeighbours(planes) = frame.planes
            && planes.check_distinct().is_err()
        {
            return Err(HotPixelRefusal::NeighbourPlanesShared);
        }
        if frame.extent != self.extent {
            return Err(HotPixelRefusal::ExtentMismatch {
                expected: (self.extent.width, self.extent.height),
                actual: (frame.extent.width, frame.extent.height),
            });
        }
        let needed_bytes = u64::from(self.extent.width) * u64::from(self.extent.height) * 4;
        for plane in [frame.planes.input(), frame.planes.output()] {
            if plane.size_bytes() < needed_bytes {
                return Err(HotPixelRefusal::PlaneTooSmall {
                    needed_bytes,
                    actual_bytes: plane.size_bytes(),
                });
            }
        }
        if frame.frame_slot >= self.frame_uniforms.len() {
            return Err(HotPixelRefusal::FrameSlotOutOfRange {
                slot: frame.frame_slot,
                slots: self.frame_uniforms.len(),
            });
        }
        Ok(())
    }
}

impl MosaicStage for HotPixelCorrector {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::ReadNeighbours
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.refusal_for(frame).map_err(|refusal| QualityError::InvalidInput {
            what: refusal.to_string(),
        })?;
        let groups = self.pipelines.groups(self.extent.width / 2, self.extent.height / 2);
        self.pipelines.pipeline.check_dispatch_shape(0, groups)?;
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        if let Err(refusal) = self.refusal_for(frame) {
            self.pending = None;
            self.outcome = HotPixelGpuOutcome::Refused(refusal.clone());
            return Err(QualityError::InvalidInput {
                what: refusal.to_string(),
            });
        }
        let Some(prepared) = self.pending.take() else {
            self.outcome = HotPixelGpuOutcome::Refused(HotPixelRefusal::FactsMissing);
            return Err(QualityError::InvalidInput {
                what: HotPixelRefusal::FactsMissing.to_string(),
            });
        };

        let slot = frame.frame_slot;
        let bytes = hot_pixel_uniform_bytes(
            self.extent,
            &self.params,
            &prepared.noise,
            self.static_map_active,
            prepared.enabled,
        );
        if let Err(error) = self.frame_uniforms[slot].write_bytes(0, &bytes) {
            self.outcome = HotPixelGpuOutcome::Failed;
            return Err(error.into());
        }

        let meaning = frame.meaning.bindings();
        let writes = [
            BindingWrite {
                binding: binding::PLANE_IN,
                resource: frame.planes.input().read_only_binding(),
            },
            BindingWrite {
                binding: binding::PLANE_OUT,
                resource: frame.planes.output().read_write_binding(),
            },
            BindingWrite {
                binding: binding::STATIC_MASK,
                resource: self.defect_mask_buffer.read_only_binding(),
            },
            BindingWrite {
                binding: binding::FRAME,
                resource: self.frame_uniforms[slot].binding(),
            },
            BindingWrite {
                binding: binding::MEANING,
                resource: meaning.parameters(),
            },
            BindingWrite {
                binding: binding::LENS_SHADING,
                resource: meaning.lens_shading_map(),
            },
        ];
        let groups = self.pipelines.groups(self.extent.width / 2, self.extent.height / 2);
        if let Err(error) = self.pipelines.pipeline.bind(slot, &writes) {
            self.outcome = HotPixelGpuOutcome::Failed;
            return Err(error.into());
        }
        if let Err(error) = self
            .pipelines
            .pipeline
            .record_dispatch(command_buffer, slot, &[], groups)
        {
            self.outcome = HotPixelGpuOutcome::Failed;
            return Err(error.into());
        }

        let prev_outcome = self.outcome.clone();
        self.outcome = if !prepared.enabled {
            HotPixelGpuOutcome::Disabled
        } else {
            match prepared.noise {
                NoiseThresholds::Ready(_) => HotPixelGpuOutcome::Applied {
                    static_map_used: self.static_map_active,
                },
                NoiseThresholds::Unavailable(reason) => HotPixelGpuOutcome::Bypassed(reason),
            }
        };
        self.last_outcome_before_record = Some(prev_outcome);
        Ok(())
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.pipelines.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}
