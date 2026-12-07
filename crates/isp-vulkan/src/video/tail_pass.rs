//! Вычислительные пайплайны видео-хвоста `16b`: предсобранные варианты по всем 4 основам тона
//! (`Legacy`, `AgX`, `ACES`, `filmic`), чтобы в живом видеопотоке не было компиляции шейдеров.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, DescriptorResource, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_model::output::OutputRendering;
use isp_model::params::IspParams;

use super::config::VideoTailColorMode;
use crate::frame_style::FrameStyleBindings;
use crate::normalized_plane::CleanedCellImage;
use crate::quality::fast_video::{ColorLutCache, FIXED_TONE_MODEL_ID, ShaperConstants, WhiteLevelRange};
use crate::quality::frame_params::CfaCode;
use crate::quality::pass::{PassPushConstants, QualityPass};
use crate::quality::tuning::LutWhiteScheme;
use crate::shaders::blobs;
use crate::tone_base::ToneBaseKind;

/// Размер рабочей группы в ячейках 2×2 (`32×4` = 128 нитей вдоль горизонтальной строки чтения на Adreno 740).
const VIDEO_LOCAL_CELLS_X: u32 = 32;
const VIDEO_LOCAL_CELLS_Y: u32 = 4;

const DUAL_LUT_BINDINGS: [BindingKind; 7] = [
    BindingKind::SampledImage,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::CombinedImageSampler,
    BindingKind::CombinedImageSampler,
];

const EXACT_BINDINGS: [BindingKind; 7] = [
    BindingKind::SampledImage,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

const ACESCCT_BINDINGS: [BindingKind; 3] = [
    BindingKind::SampledImage,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
];

pub(super) enum VideoTailPass {
    /// 4 заранее скомпилированных варианта (`[Legacy, AgX, ACES, filmic]`) + прямой проход `ACEScct LOG`.
    DualLutByToneBase {
        lut_passes: Box<[QualityPass; 4]>,
        acescct_pass: Box<QualityPass>,
    },
    Exact(Box<QualityPass>),
}

impl VideoTailPass {
    pub(super) fn new(
        context: &GpuContext,
        frame_slots: usize,
        color_mode: VideoTailColorMode,
    ) -> Result<Self, GpuError> {
        let local = LocalSize::new(VIDEO_LOCAL_CELLS_X, VIDEO_LOCAL_CELLS_Y)?;
        local.validate_for_device(context)?;
        match color_mode {
            VideoTailColorMode::DualLut65 => {
                let make = |kind: ToneBaseKind, label: &'static str| -> Result<QualityPass, GpuError> {
                    QualityPass::new_with_extra_specialization(
                        context,
                        label,
                        blobs::VIDEO_FUSED_HA_DUAL_LUT_RGB10A2_COMP,
                        &DUAL_LUT_BINDINGS,
                        local,
                        frame_slots,
                        &[SpecializationConstant {
                            constant_id: FIXED_TONE_MODEL_ID,
                            value: kind.model_id(),
                        }],
                    )
                };
                let lut_passes = Box::new([
                    make(ToneBaseKind::Legacy, "video_fused_ha_dual_lut_legacy")?,
                    make(ToneBaseKind::Agx, "video_fused_ha_dual_lut_agx")?,
                    make(ToneBaseKind::Aces, "video_fused_ha_dual_lut_aces")?,
                    make(ToneBaseKind::Filmic, "video_fused_ha_dual_lut_filmic")?,
                ]);
                let acescct_pass = Box::new(QualityPass::new(
                    context,
                    "video_fused_ha_acescct",
                    blobs::VIDEO_FUSED_HA_ACESCCT_RGB10A2_COMP,
                    &ACESCCT_BINDINGS,
                    local,
                    frame_slots,
                )?);
                Ok(Self::DualLutByToneBase {
                    lut_passes,
                    acescct_pass,
                })
            }
            VideoTailColorMode::Exact => Ok(Self::Exact(Box::new(QualityPass::new(
                context,
                "video_fused_ha_exact",
                blobs::VIDEO_FUSED_HA_EXACT_RGB10A2_COMP,
                &EXACT_BINDINGS,
                local,
                frame_slots,
            )?))),
        }
    }

    pub(super) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        match self {
            Self::DualLutByToneBase {
                lut_passes,
                acescct_pass,
            } => {
                for pass in lut_passes.iter() {
                    pass.release_slot_after_fence(frame_slot)?;
                }
                acescct_pass.release_slot_after_fence(frame_slot)?;
                Ok(())
            }
            Self::Exact(pass) => pass.release_slot_after_fence(frame_slot),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "привязка и проверка dispatch прохода видео-ISP"
    )]
    pub(super) fn prepare_and_check(
        &mut self,
        frame_slot: usize,
        params: &IspParams,
        cleaned_cell: CleanedCellImage<'_>,
        output_binding: DescriptorResource,
        frame_binding: DescriptorResource,
        style: FrameStyleBindings,
        lens_shading_binding: DescriptorResource,
        lut_cache: Option<&ColorLutCache>,
        effective_lut_params: Option<(ShaperConstants, WhiteLevelRange)>,
        target_extent: vk::Extent2D,
        crop_offset_cells: vk::Offset2D,
    ) -> Result<PassPushConstants, GpuError> {
        let out_cells = vk::Extent2D {
            width: target_extent.width / 2,
            height: target_extent.height / 2,
        };
        let crop_x = u32::try_from(crop_offset_cells.x).unwrap_or(0) & 0xFFFF;
        let crop_y = u32::try_from(crop_offset_cells.y).unwrap_or(0) & 0xFFFF;
        let packed_crop = (crop_y << 16) | crop_x;
        let cfa = CfaCode::from_pattern(params.pattern);

        match self {
            Self::DualLutByToneBase {
                lut_passes,
                acescct_pass,
            } => {
                if params.output_profile.rendering() == OutputRendering::SceneLog {
                    acescct_pass.bind(
                        frame_slot,
                        &[
                            BindingWrite {
                                binding: 0,
                                resource: cleaned_cell.read_only_binding(),
                            },
                            BindingWrite {
                                binding: 1,
                                resource: frame_binding,
                            },
                            BindingWrite {
                                binding: 2,
                                resource: output_binding,
                            },
                        ],
                    )?;
                    acescct_pass.check_with_dispatch_extent(frame_slot, out_cells)?;
                    return Ok(PassPushConstants {
                        extent: target_extent,
                        cfa,
                        pass_mode: packed_crop,
                        pass_parameters: [0.0; 4],
                    });
                }
                let cache = lut_cache.ok_or_else(|| GpuError::InvalidState {
                    what: "отсутствует ColorLutCache для VideoTailPass::DualLut65".to_owned(),
                })?;
                let high = cache.high_sampled_binding().ok_or_else(|| GpuError::InvalidState {
                    what: "отсутствует верхняя 3D-LUT для DualCenterCorner".to_owned(),
                })?;
                let pass = &mut lut_passes[tone_base_slot(ToneBaseKind::of(params))];
                pass.bind(
                    frame_slot,
                    &[
                        BindingWrite {
                            binding: 0,
                            resource: cleaned_cell.read_only_binding(),
                        },
                        BindingWrite {
                            binding: 1,
                            resource: frame_binding,
                        },
                        BindingWrite {
                            binding: 2,
                            resource: output_binding,
                        },
                        BindingWrite {
                            binding: 3,
                            resource: style.tone_base,
                        },
                        BindingWrite {
                            binding: 4,
                            resource: lens_shading_binding,
                        },
                        BindingWrite {
                            binding: 5,
                            resource: cache.low_sampled_binding(),
                        },
                        BindingWrite {
                            binding: 6,
                            resource: high,
                        },
                    ],
                )?;
                pass.check_with_dispatch_extent(frame_slot, out_cells)?;
                let (shaper, white_range) =
                    effective_lut_params.unwrap_or_else(|| (cache.shaper(), cache.white_range()));
                Ok(video_lut_push(
                    cache.white_scheme(),
                    shaper,
                    white_range,
                    target_extent,
                    cfa,
                    packed_crop,
                ))
            }
            Self::Exact(pass) => {
                pass.bind(
                    frame_slot,
                    &[
                        BindingWrite {
                            binding: 0,
                            resource: cleaned_cell.read_only_binding(),
                        },
                        BindingWrite {
                            binding: 1,
                            resource: frame_binding,
                        },
                        BindingWrite {
                            binding: 2,
                            resource: output_binding,
                        },
                        BindingWrite {
                            binding: 3,
                            resource: style.tone_base,
                        },
                        BindingWrite {
                            binding: 4,
                            resource: lens_shading_binding,
                        },
                        BindingWrite {
                            binding: 5,
                            resource: style.look,
                        },
                        BindingWrite {
                            binding: 6,
                            resource: style.look_lut,
                        },
                    ],
                )?;
                pass.check_with_dispatch_extent(frame_slot, out_cells)?;
                Ok(PassPushConstants {
                    extent: target_extent,
                    cfa,
                    pass_mode: packed_crop,
                    pass_parameters: [0.0; 4],
                })
            }
        }
    }

    pub(super) fn record(
        &self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        params: &IspParams,
        push: &PassPushConstants,
    ) -> Result<(), GpuError> {
        let out_cells = vk::Extent2D {
            width: push.extent.width / 2,
            height: push.extent.height / 2,
        };
        match self {
            Self::DualLutByToneBase {
                lut_passes,
                acescct_pass,
            } => {
                if params.output_profile.rendering() == OutputRendering::SceneLog {
                    acescct_pass.record_with_dispatch_extent(command_buffer, frame_slot, out_cells, push)
                } else {
                    let pass = &lut_passes[tone_base_slot(ToneBaseKind::of(params))];
                    pass.record_with_dispatch_extent(command_buffer, frame_slot, out_cells, push)
                }
            }
            Self::Exact(pass) => pass.record_with_dispatch_extent(command_buffer, frame_slot, out_cells, push),
        }
    }
}

fn tone_base_slot(kind: ToneBaseKind) -> usize {
    match kind {
        ToneBaseKind::Legacy => 0,
        ToneBaseKind::Agx => 1,
        ToneBaseKind::Aces => 2,
        ToneBaseKind::Filmic => 3,
    }
}

fn video_lut_push(
    white_scheme: LutWhiteScheme,
    shaper: ShaperConstants,
    range: WhiteLevelRange,
    target_extent: vk::Extent2D,
    cfa: CfaCode,
    packed_crop: u32,
) -> PassPushConstants {
    let parameters = match white_scheme {
        LutWhiteScheme::SingleCenter => [shaper.offset, shaper.log_min, shaper.inv_log_span, 0.0],
        LutWhiteScheme::DualCenterCorner => {
            let inv_white_span = if range.high > range.low + 1e-4 {
                1.0 / (range.high.log2() - range.low.log2())
            } else {
                0.0
            };
            [shaper.offset, shaper.inv_log_span, range.low.log2(), inv_white_span]
        }
    };
    PassPushConstants {
        extent: target_extent,
        cfa,
        pass_mode: packed_crop,
        pass_parameters: parameters,
    }
}
