//! Быстрые проходы видеостенда V4 (сессия denoise 07 / 16b):
//!   * кэш запечённых 3D-LUT с логарифмическим шейпером (`ALLOCATION_LG2`, в подмодуле `lut_cache`);
//!   * раздельные выходные проходы через одиночную/двойную 3D-LUT;
//!   * слитые проходы «однопроходный демозаик + (точный хвост | одиночная LUT | двойная LUT)».

mod lut_cache;

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::frame_sink::FrameSinkTarget;
use gpu_vulkan::storage_image::StorageImageFormat;
pub(crate) use lut_cache::{ColorLutCache, FIXED_TONE_MODEL_ID, PendingLutBake, ShaperConstants, WhiteLevelRange};

use super::error::QualityError;
use super::frame_params::CfaCode;
use super::pass::{PassPushConstants, QualityPass};
use super::planes::LinearRgbPlanes;
use super::stages::OutputUniforms;
use super::tuning::{DemosaicOutputCoupling, DemosaicVariant, HeadroomTuning, LutWhiteScheme, OutputColorTail};
use crate::shaders::blobs;

const STAGE_SKIP_MASK_ID: u32 = 2;

/// Набор привязок для раздельных и слитых быстрых проходов.
const SINGLE_LUT_OUTPUT_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::CombinedImageSampler,
];

const DUAL_LUT_OUTPUT_BINDINGS: [BindingKind; 9] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::CombinedImageSampler,
    BindingKind::CombinedImageSampler,
];

const FUSED_EXACT_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

const FUSED_SINGLE_LUT_BINDINGS: [BindingKind; 5] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::CombinedImageSampler,
];

const FUSED_DUAL_LUT_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::CombinedImageSampler,
    BindingKind::CombinedImageSampler,
];

/// Режим исполнения выхода (раздельный с LUT или слитый «демозаик + выход»).
pub(crate) enum FastTailPass {
    SeparateSingleLut(QualityPass),
    SeparateDualLut(QualityPass),
    FusedExact(QualityPass),
    FusedSingleLut(QualityPass),
    FusedDualLut(QualityPass),
}

impl FastTailPass {
    /// Создаёт специализированный быстрый проход, если выбран 3D-LUT или `FusedDirect`.
    pub(crate) fn try_new(
        context: &GpuContext,
        local: LocalSize,
        frame_slots: usize,
        tuning: HeadroomTuning,
    ) -> Result<Option<Self>, QualityError> {
        let model_spec = SpecializationConstant {
            constant_id: FIXED_TONE_MODEL_ID,
            value: tuning.output_tone_model.specialization_value(),
        };
        match (tuning.coupling, tuning.color_tail) {
            (DemosaicOutputCoupling::SeparatePlanes, OutputColorTail::Exact) => Ok(None),
            (
                DemosaicOutputCoupling::SeparatePlanes,
                OutputColorTail::LogShaperLut {
                    white_scheme: LutWhiteScheme::SingleCenter,
                    ..
                },
            ) => Ok(Some(Self::SeparateSingleLut(
                QualityPass::new_with_extra_specialization(
                    context,
                    "v4_output_lut_rgb10a2",
                    blobs::V4_OUTPUT_LUT_RGB10A2_COMP,
                    &SINGLE_LUT_OUTPUT_BINDINGS,
                    local,
                    frame_slots,
                    &[model_spec],
                )?,
            ))),
            (
                DemosaicOutputCoupling::SeparatePlanes,
                OutputColorTail::LogShaperLut {
                    white_scheme: LutWhiteScheme::DualCenterCorner,
                    ..
                },
            ) => Ok(Some(Self::SeparateDualLut(QualityPass::new_with_extra_specialization(
                context,
                "v4_output_dual_lut_rgb10a2",
                blobs::V4_OUTPUT_DUAL_LUT_RGB10A2_COMP,
                &DUAL_LUT_OUTPUT_BINDINGS,
                local,
                frame_slots,
                &[model_spec],
            )?))),
            (DemosaicOutputCoupling::FusedDirect, OutputColorTail::Exact) => {
                let spirv = match tuning.demosaic {
                    DemosaicVariant::Bilinear => blobs::V4_FUSED_BIL_EXACT_RGB10A2_COMP,
                    DemosaicVariant::HamiltonAdams => blobs::V4_FUSED_HA_EXACT_RGB10A2_COMP,
                    DemosaicVariant::HalfResGuided => blobs::V4_FUSED_HRC_EXACT_RGB10A2_COMP,
                    _ => {
                        return Err(QualityError::InvalidConfig {
                            what: format!("FusedDirect требует однопроходный демозаик, а не {:?}", tuning.demosaic),
                        });
                    }
                };
                Ok(Some(Self::FusedExact(QualityPass::new_with_extra_specialization(
                    context,
                    "v4_fused_exact_rgb10a2",
                    spirv,
                    &FUSED_EXACT_BINDINGS,
                    local,
                    frame_slots,
                    &[
                        SpecializationConstant {
                            constant_id: STAGE_SKIP_MASK_ID,
                            value: tuning.output_skips.mask(),
                        },
                        model_spec,
                    ],
                )?)))
            }
            (
                DemosaicOutputCoupling::FusedDirect,
                OutputColorTail::LogShaperLut {
                    white_scheme: LutWhiteScheme::SingleCenter,
                    ..
                },
            ) => {
                let spirv = match tuning.demosaic {
                    DemosaicVariant::Bilinear => blobs::V4_FUSED_BIL_LUT_RGB10A2_COMP,
                    DemosaicVariant::HamiltonAdams => blobs::V4_FUSED_HA_LUT_RGB10A2_COMP,
                    DemosaicVariant::HalfResGuided => blobs::V4_FUSED_HRC_LUT_RGB10A2_COMP,
                    _ => {
                        return Err(QualityError::InvalidConfig {
                            what: format!("FusedDirect требует однопроходный демозаик, а не {:?}", tuning.demosaic),
                        });
                    }
                };
                Ok(Some(Self::FusedSingleLut(QualityPass::new_with_extra_specialization(
                    context,
                    "v4_fused_lut_rgb10a2",
                    spirv,
                    &FUSED_SINGLE_LUT_BINDINGS,
                    local,
                    frame_slots,
                    &[model_spec],
                )?)))
            }
            (
                DemosaicOutputCoupling::FusedDirect,
                OutputColorTail::LogShaperLut {
                    white_scheme: LutWhiteScheme::DualCenterCorner,
                    ..
                },
            ) => {
                let spirv = match tuning.demosaic {
                    DemosaicVariant::Bilinear => blobs::V4_FUSED_BIL_DUAL_LUT_RGB10A2_COMP,
                    DemosaicVariant::HamiltonAdams => blobs::V4_FUSED_HA_DUAL_LUT_RGB10A2_COMP,
                    DemosaicVariant::HalfResGuided => blobs::V4_FUSED_HRC_DUAL_LUT_RGB10A2_COMP,
                    _ => {
                        return Err(QualityError::InvalidConfig {
                            what: format!("FusedDirect требует однопроходный демозаик, а не {:?}", tuning.demosaic),
                        });
                    }
                };
                Ok(Some(Self::FusedDualLut(QualityPass::new_with_extra_specialization(
                    context,
                    "v4_fused_dual_lut_rgb10a2",
                    spirv,
                    &FUSED_DUAL_LUT_BINDINGS,
                    local,
                    frame_slots,
                    &[model_spec],
                )?)))
            }
        }
    }

    pub(crate) fn is_fused(&self) -> bool {
        matches!(
            self,
            Self::FusedExact(_) | Self::FusedSingleLut(_) | Self::FusedDualLut(_)
        )
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        match self {
            Self::SeparateSingleLut(p)
            | Self::SeparateDualLut(p)
            | Self::FusedExact(p)
            | Self::FusedSingleLut(p)
            | Self::FusedDualLut(p) => p.release_slot_after_fence(frame_slot),
        }
    }

    pub(crate) fn check(
        &self,
        format: StorageImageFormat,
        extent: vk::Extent2D,
        cfa: CfaCode,
    ) -> Result<(), QualityError> {
        if format != StorageImageFormat::A2B10G10R10Unorm {
            return Err(QualityError::InvalidInput {
                what: format!("цель приёмника {format:?}, а быстрый 3D-LUT/слитый путь требует A2B10G10R10Unorm"),
            });
        }
        let push = PassPushConstants::geometry(extent, cfa);
        let pass = match self {
            Self::SeparateSingleLut(p)
            | Self::SeparateDualLut(p)
            | Self::FusedExact(p)
            | Self::FusedSingleLut(p)
            | Self::FusedDualLut(p) => p,
        };
        Ok(pass.check_shape(&push)?)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_separate(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        input: LinearRgbPlanes<'_>,
        uniforms: OutputUniforms,
        lut_cache: &ColorLutCache,
        target: &FrameSinkTarget,
        extent: vk::Extent2D,
    ) -> Result<(), GpuError> {
        let cfa = CfaCode::from_pattern(isp_model::cfa::BayerPattern::RGGB);
        let push = lut_push(lut_cache, extent, cfa);
        match self {
            Self::SeparateSingleLut(pass) => {
                let writes = [
                    BindingWrite {
                        binding: 0,
                        resource: input.red.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: input.green.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 2,
                        resource: input.blue.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 3,
                        resource: uniforms.frame_parameters,
                    },
                    BindingWrite {
                        binding: 4,
                        resource: target.storage,
                    },
                    BindingWrite {
                        binding: 5,
                        resource: uniforms.style.tone_base,
                    },
                    BindingWrite {
                        binding: 6,
                        resource: lut_cache.low_sampled_binding(),
                    },
                ];
                pass.bind(frame_slot, &writes)?;
                pass.record(command_buffer, frame_slot, &push)
            }
            Self::SeparateDualLut(pass) => {
                let high = lut_cache.high_sampled_binding().ok_or_else(|| GpuError::InvalidState {
                    what: "отсутствует верхняя 3D-LUT для DualCenterCorner".to_owned(),
                })?;
                let writes = [
                    BindingWrite {
                        binding: 0,
                        resource: input.red.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: input.green.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 2,
                        resource: input.blue.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 3,
                        resource: uniforms.frame_parameters,
                    },
                    BindingWrite {
                        binding: 4,
                        resource: target.storage,
                    },
                    BindingWrite {
                        binding: 5,
                        resource: uniforms.style.tone_base,
                    },
                    BindingWrite {
                        binding: 6,
                        resource: uniforms.lens_shading_map,
                    },
                    BindingWrite {
                        binding: 7,
                        resource: lut_cache.low_sampled_binding(),
                    },
                    BindingWrite {
                        binding: 8,
                        resource: high,
                    },
                ];
                pass.bind(frame_slot, &writes)?;
                pass.record(command_buffer, frame_slot, &push)
            }
            _ => Err(GpuError::InvalidState {
                what: "record_separate вызван на слитом пайплайне".to_owned(),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_fused(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        mosaic: &DeviceBuffer,
        uniforms: OutputUniforms,
        lut_cache: Option<&ColorLutCache>,
        target: &FrameSinkTarget,
        extent: vk::Extent2D,
        cfa: CfaCode,
    ) -> Result<(), GpuError> {
        match self {
            Self::FusedExact(pass) => {
                let writes = [
                    BindingWrite {
                        binding: 0,
                        resource: mosaic.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: uniforms.frame_parameters,
                    },
                    BindingWrite {
                        binding: 2,
                        resource: target.storage,
                    },
                    BindingWrite {
                        binding: 3,
                        resource: uniforms.style.tone_base,
                    },
                    BindingWrite {
                        binding: 4,
                        resource: uniforms.lens_shading_map,
                    },
                    BindingWrite {
                        binding: 5,
                        resource: uniforms.style.look,
                    },
                    BindingWrite {
                        binding: 6,
                        resource: uniforms.style.look_lut,
                    },
                ];
                pass.bind(frame_slot, &writes)?;
                pass.record(command_buffer, frame_slot, &PassPushConstants::geometry(extent, cfa))
            }
            Self::FusedSingleLut(pass) => {
                let cache = lut_cache.ok_or_else(|| GpuError::InvalidState {
                    what: "отсутствует ColorLutCache для FusedSingleLut".to_owned(),
                })?;
                let writes = [
                    BindingWrite {
                        binding: 0,
                        resource: mosaic.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: uniforms.frame_parameters,
                    },
                    BindingWrite {
                        binding: 2,
                        resource: target.storage,
                    },
                    BindingWrite {
                        binding: 3,
                        resource: uniforms.style.tone_base,
                    },
                    BindingWrite {
                        binding: 4,
                        resource: cache.low_sampled_binding(),
                    },
                ];
                pass.bind(frame_slot, &writes)?;
                pass.record(command_buffer, frame_slot, &lut_push(cache, extent, cfa))
            }
            Self::FusedDualLut(pass) => {
                let cache = lut_cache.ok_or_else(|| GpuError::InvalidState {
                    what: "отсутствует ColorLutCache для FusedDualLut".to_owned(),
                })?;
                let high = cache.high_sampled_binding().ok_or_else(|| GpuError::InvalidState {
                    what: "отсутствует верхняя 3D-LUT для DualCenterCorner".to_owned(),
                })?;
                let writes = [
                    BindingWrite {
                        binding: 0,
                        resource: mosaic.read_only_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: uniforms.frame_parameters,
                    },
                    BindingWrite {
                        binding: 2,
                        resource: target.storage,
                    },
                    BindingWrite {
                        binding: 3,
                        resource: uniforms.style.tone_base,
                    },
                    BindingWrite {
                        binding: 4,
                        resource: uniforms.lens_shading_map,
                    },
                    BindingWrite {
                        binding: 5,
                        resource: cache.low_sampled_binding(),
                    },
                    BindingWrite {
                        binding: 6,
                        resource: high,
                    },
                ];
                pass.bind(frame_slot, &writes)?;
                pass.record(command_buffer, frame_slot, &lut_push(cache, extent, cfa))
            }
            _ => Err(GpuError::InvalidState {
                what: "record_fused вызван на раздельном пайплайне".to_owned(),
            }),
        }
    }
}

fn lut_push(cache: &ColorLutCache, extent: vk::Extent2D, cfa: CfaCode) -> PassPushConstants {
    let shaper = cache.shaper();
    let parameters = match cache.white_scheme() {
        LutWhiteScheme::SingleCenter => [shaper.offset, shaper.log_min, shaper.inv_log_span, 0.0],
        LutWhiteScheme::DualCenterCorner => {
            let range = cache.white_range();
            let inv_white_span = if range.high > range.low + 1e-4 {
                1.0 / (range.high.log2() - range.low.log2())
            } else {
                0.0
            };
            [shaper.offset, shaper.inv_log_span, range.low.log2(), inv_white_span]
        }
    };
    PassPushConstants {
        extent,
        cfa,
        pass_mode: 0,
        pass_parameters: parameters,
    }
}
