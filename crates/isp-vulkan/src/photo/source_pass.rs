//! Входная стадия полосы проявления (`PhotoFrontPasses`): сырые отсчёты через `photo_levels` или
//! уже очищенная шумодавом мозаика `CleanedPhotoMosaic` через `photo_unpack_cleaned_cells`.

use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
use gpu_vulkan::compute::{BindingKind, BindingWrite, LocalSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::storage_image::StorageImage;
use isp_model::params::IspParams;
use still_contract::mirror::PixelFlip;
use still_contract::shot::StillRotation;

use super::capture::RawCapture;
use super::cleaned_mosaic::{CleanedPhotoMosaic, PhotoUnpackCleanedCells};
use super::config::{PhotoConfig, ToneModelSpecialization};
use super::error::PhotoError;
use super::slicing::{DevelopmentPlan, crop_outside, plan_development_with_halo};
use crate::frame_style::{FrameStyleBuffers, check_style_fits};
use crate::lens_shading_map::{LensShadingMapBuffer, check_lens_shading_step};
use crate::quality::frame_params::{
    FRAME_PARAMETERS_BYTES, OutputWindowOrigin, SourceAddressing, check_supported, frame_parameter_bytes,
};
use crate::quality::pass::{PassPushConstants, QualityPass};
use crate::shaders::blobs;

/// Единственный слот наборов дескрипторов проявителя.
const SLOT: usize = 0;

/// Привязки шейдера уровней: сырые отсчёты (чтение), uniform кадра, мозаика (запись), карта виньетирования.
const LEVELS_BINDINGS: [BindingKind; 4] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadWriteStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

/// Входное описание запроса проявки без привязки к способу хранения мозаики.
#[derive(Clone, Copy)]
pub(crate) enum PhotoDevelopInput<'a> {
    Raw {
        capture: &'a RawCapture,
        crop_in_buffer: PixelRect,
    },
    Cleaned {
        mosaic: &'a CleanedPhotoMosaic,
        crop_in_valid: PixelRect,
    },
}

impl<'a> PhotoDevelopInput<'a> {
    pub(crate) fn valid_size(self) -> PixelSize {
        match self {
            Self::Raw { capture, .. } => capture.size(),
            Self::Cleaned { mosaic, .. } => mosaic.valid_size(),
        }
    }

    pub(crate) fn crop_in_valid(self) -> Result<PixelRect, PhotoError> {
        match self {
            Self::Raw {
                capture,
                crop_in_buffer,
            } => {
                let valid = capture.valid_area();
                Ok(PixelRect {
                    left: crop_in_buffer
                        .left
                        .checked_sub(valid.left)
                        .ok_or_else(|| crop_outside(crop_in_buffer, valid.left))?,
                    top: crop_in_buffer
                        .top
                        .checked_sub(valid.top)
                        .ok_or_else(|| crop_outside(crop_in_buffer, valid.top))?,
                    size: crop_in_buffer.size,
                })
            }
            Self::Cleaned { mosaic, crop_in_valid } => Ok(mosaic_crop_checked(mosaic, crop_in_valid)?),
        }
    }
}

fn mosaic_crop_checked(mosaic: &CleanedPhotoMosaic, crop_in_valid: PixelRect) -> Result<PixelRect, PhotoError> {
    let valid = mosaic.valid_size();
    let right = u64::from(crop_in_valid.left) + u64::from(crop_in_valid.size.width);
    let bottom = u64::from(crop_in_valid.top) + u64::from(crop_in_valid.size.height);
    if crop_in_valid.size.width == 0
        || crop_in_valid.size.height == 0
        || right > u64::from(valid.width)
        || bottom > u64::from(valid.height)
    {
        return Err(PhotoError::InvalidInput {
            what: format!(
                "область снимка {crop_in_valid:?} пуста или выходит за очищенную мозаику {}x{}",
                valid.width, valid.height
            ),
        });
    }
    Ok(crop_in_valid)
}

/// Удерживаемый активным заданием проявки источник отсчётов.
pub(crate) enum ActivePhotoSource {
    Raw(RawCapture),
    Cleaned {
        mosaic: Arc<StorageImage>,
        valid_size: PixelSize,
    },
}

impl ActivePhotoSource {
    pub(crate) fn from_input(input: PhotoDevelopInput<'_>, params: &IspParams) -> Result<Self, PhotoError> {
        match input {
            PhotoDevelopInput::Raw { capture, .. } => Ok(Self::Raw(capture.clone())),
            PhotoDevelopInput::Cleaned { mosaic, .. } => {
                if mosaic.cfa() != params.pattern {
                    return Err(PhotoError::InvalidInput {
                        what: format!(
                            "раскладка CFA очищенной мозаики {:?} не совпадает с параметрами проявления {:?}",
                            mosaic.cfa(),
                            params.pattern
                        ),
                    });
                }
                Ok(Self::Cleaned {
                    mosaic: Arc::clone(mosaic.image()),
                    valid_size: mosaic.valid_size(),
                })
            }
        }
    }

    pub(crate) fn valid_size(&self) -> PixelSize {
        match self {
            Self::Raw(raw) => raw.size(),
            Self::Cleaned { valid_size, .. } => *valid_size,
        }
    }

    pub(crate) fn source_width(&self) -> u32 {
        self.valid_size().width
    }
}

/// Параметры цели проявки, общие для обоих источников.
#[derive(Clone, Copy)]
pub(crate) struct CommonDevelopTarget<'a> {
    pub params: &'a IspParams,
    pub readback: super::developed::RgbaReadback,
    pub rotation: StillRotation,
    pub flip: PixelFlip,
}

/// Буферы параметров кадра, стиля и карты виньетирования на время одной проявки.
pub(crate) struct JobUniformBuffers {
    pub parameters: HostBuffer,
    pub style: FrameStyleBuffers,
    pub lens_shading_map: LensShadingMapBuffer,
}

impl JobUniformBuffers {
    pub(crate) fn prepare(
        context: &GpuContext,
        config: &PhotoConfig,
        params: &IspParams,
        plan: &DevelopmentPlan,
        source: &ActivePhotoSource,
    ) -> Result<Self, PhotoError> {
        let valid_size = source.valid_size();
        let source_address = SourceAddressing {
            left: 0,
            top: 0,
            row_stride_bytes: source.source_width().saturating_mul(2),
        };
        let mut parameters = HostBuffer::new(context, FRAME_PARAMETERS_BYTES, HostBufferUsage::UniformParameters)?;
        let crop_origin = plan.crop_in_valid_area();
        let output_origin = OutputWindowOrigin {
            left: crop_origin.left,
            top: crop_origin.top,
        };
        parameters.write_bytes(0, &frame_parameter_bytes(params, source_address, output_origin))?;
        let mut style = FrameStyleBuffers::new(context, config.look_lut)?;
        style.prepare(params)?;
        let mut lens_shading_map = LensShadingMapBuffer::new(context, config.lens_shading_map)?;
        lens_shading_map.prepare(&params.lens_shading, valid_size)?;
        Ok(Self {
            parameters,
            style,
            lens_shading_map,
        })
    }
}

/// Валидирует вход проявки и строит план полос с учётом ореола выбранного демозаика.
pub(crate) fn validate_and_plan_input(
    config: &PhotoConfig,
    max_valid_width: u32,
    input: PhotoDevelopInput<'_>,
    target: &CommonDevelopTarget<'_>,
) -> Result<DevelopmentPlan, PhotoError> {
    check_supported(target.params)?;
    if let PhotoDevelopInput::Cleaned { mosaic, .. } = input
        && mosaic.cfa() != target.params.pattern
    {
        return Err(PhotoError::InvalidInput {
            what: format!(
                "раскладка CFA очищенной мозаики {:?} не совпадает с параметрами проявления {:?}",
                mosaic.cfa(),
                target.params.pattern
            ),
        });
    }
    if target.flip != PixelFlip::None && config.tone_model_specialization == ToneModelSpecialization::Runtime {
        return Err(PhotoError::InvalidInput {
            what: "переворот снимка (зеркало) не поддержан замороженным путём ToneModelSpecialization::Runtime"
                .to_owned(),
        });
    }
    let valid_size = input.valid_size();
    check_lens_shading_step(&target.params.lens_shading, valid_size, config.lens_shading_map)?;
    check_style_fits(target.params, config.look_lut)?;
    let crop_in_valid = input.crop_in_valid()?;
    let plan = plan_development_with_halo(valid_size, crop_in_valid, config.slice_rows, config.demosaic.halo())?;
    if plan.region_width > max_valid_width {
        return Err(PhotoError::InvalidInput {
            what: format!(
                "ширина области проявления {} больше ширины, под которую выделены плоскости ({})",
                plan.region_width, max_valid_width
            ),
        });
    }
    Ok(plan)
}

/// Пайплайны входного шага полосы (`levels` или `unpack_cleaned`).
pub(crate) struct PhotoFrontPasses {
    levels: QualityPass,
    unpack_cleaned: PhotoUnpackCleanedCells,
}

impl PhotoFrontPasses {
    pub(crate) fn new(context: &GpuContext, local: LocalSize) -> Result<Self, PhotoError> {
        let levels = QualityPass::new(
            context,
            "isp-photo-levels",
            blobs::PHOTO_LEVELS_COMP,
            &LEVELS_BINDINGS,
            local,
            1,
        )?;
        let unpack_cleaned = PhotoUnpackCleanedCells::new(context, local)?;
        Ok(Self { levels, unpack_cleaned })
    }

    pub(crate) fn bind(
        &mut self,
        source: &ActivePhotoSource,
        parameters: &HostBuffer,
        mosaic_plane: &DeviceBuffer,
        lens_shading_map: &LensShadingMapBuffer,
    ) -> Result<(), PhotoError> {
        match source {
            ActivePhotoSource::Raw(raw) => self.levels.bind(
                SLOT,
                &[
                    BindingWrite {
                        binding: 0,
                        resource: raw.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: parameters.binding(),
                    },
                    BindingWrite {
                        binding: 2,
                        resource: mosaic_plane.read_write_binding(),
                    },
                    BindingWrite {
                        binding: 3,
                        resource: lens_shading_map.binding(),
                    },
                ],
            )?,
            ActivePhotoSource::Cleaned { mosaic, .. } => self.unpack_cleaned.bind(mosaic, mosaic_plane)?,
        }
        Ok(())
    }

    pub(crate) fn check(&self, source: &ActivePhotoSource, push: &PassPushConstants) -> Result<(), PhotoError> {
        match source {
            ActivePhotoSource::Raw(_) => self.levels.check(SLOT, push)?,
            ActivePhotoSource::Cleaned { .. } => self.unpack_cleaned.check(push)?,
        }
        Ok(())
    }

    pub(crate) fn record(
        &self,
        source: &ActivePhotoSource,
        command_buffer: vk::CommandBuffer,
        push: &PassPushConstants,
    ) -> Result<(), PhotoError> {
        match source {
            ActivePhotoSource::Raw(_) => self.levels.record(command_buffer, SLOT, push)?,
            ActivePhotoSource::Cleaned { .. } => self.unpack_cleaned.record(command_buffer, push)?,
        }
        Ok(())
    }

    pub(crate) fn release_slot_after_fence(&self, source: &ActivePhotoSource) -> Result<(), PhotoError> {
        match source {
            ActivePhotoSource::Raw(_) => self.levels.release_slot_after_fence(SLOT)?,
            ActivePhotoSource::Cleaned { .. } => self.unpack_cleaned.release_slot_after_fence()?,
        }
        Ok(())
    }
}
