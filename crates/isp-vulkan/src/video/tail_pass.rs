//! Вычислительные пайплайны видео-хвоста `16b`: предсобранные варианты по всем 4 основам тона
//! (`Legacy`, `AgX`, `ACES`, `filmic`) — как для прямого пути `HA 5×5`, так и для варпа `WarpGrid`,
//! чтобы в живом видеопотоке не было компиляции шейдеров.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, DescriptorResource, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_model::output::OutputRendering;
use isp_model::params::IspParams;

use super::config::{VideoTailColorMode, WarpWindowMode};
use super::tail_output::{TailExtraBindings, TailOutputKind, TailPassFlavor};
use crate::frame_style::FrameStyleBindings;
use crate::normalized_plane::CleanedCellImage;
use crate::quality::fast_video::{ColorLutCache, FIXED_TONE_MODEL_ID, ShaperConstants, WhiteLevelRange};
use crate::quality::frame_params::CfaCode;
use crate::quality::pass::{PassPushConstants, QualityPass};
use crate::quality::tuning::LutWhiteScheme;
use crate::tone_base::ToneBaseKind;

/// Размер рабочей группы в ячейках 2×2 (`32×4` = 128 нитей вдоль горизонтальной строки чтения на Adreno 740).
pub(super) const VIDEO_LOCAL_CELLS_X: u32 = 32;
pub(super) const VIDEO_LOCAL_CELLS_Y: u32 = 4;

const DUAL_LUT_BINDINGS: [BindingKind; 7] = [
    BindingKind::SampledImage,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::CombinedImageSampler,
    BindingKind::CombinedImageSampler,
];

const WARP_DUAL_LUT_BINDINGS: [BindingKind; 8] = [
    BindingKind::CombinedImageSampler,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::CombinedImageSampler,
    BindingKind::CombinedImageSampler,
    BindingKind::ReadOnlyStorageBuffer,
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

const WARP_EXACT_BINDINGS: [BindingKind; 8] = [
    BindingKind::CombinedImageSampler,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

const ACESCCT_BINDINGS: [BindingKind; 3] = [
    BindingKind::SampledImage,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
];

const WARP_ACESCCT_BINDINGS: [BindingKind; 4] = [
    BindingKind::CombinedImageSampler,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::ReadOnlyStorageBuffer,
];

/// Набор пайплайнов видео-хвоста одного варианта выхода ([`TailOutputKind`]).
pub(super) enum VideoTailPass {
    /// 4 заранее скомпилированных варианта (`[Legacy, AgX, ACES, filmic]`) + прямой проход `ACEScct LOG`,
    /// в двух наборах: без варпа (`HA 5×5`) и со стабилизационным варпом (`WarpGrid`).
    DualLutByToneBase {
        lut_passes: Box<[QualityPass; 4]>,
        acescct_pass: Box<QualityPass>,
        warp_lut_passes: Box<[QualityPass; 4]>,
        warp_acescct_pass: Box<QualityPass>,
    },
    Exact {
        unwarped: Box<QualityPass>,
        warped: Box<QualityPass>,
    },
}

impl VideoTailPass {
    pub(super) fn new(
        context: &GpuContext,
        frame_slots: usize,
        color_mode: VideoTailColorMode,
        output: TailOutputKind,
        flavor: TailPassFlavor,
    ) -> Result<Self, GpuError> {
        let spirv = output.spirv(flavor);
        // Прямой вариант: те же привязки плюс одна запись в картинку кодера в конце списка.
        let dual_lut_bindings = output.bindings(&DUAL_LUT_BINDINGS, flavor);
        let warp_dual_lut_bindings = output.bindings(&WARP_DUAL_LUT_BINDINGS, flavor);
        let exact_bindings = output.bindings(&EXACT_BINDINGS, flavor);
        let warp_exact_bindings = output.bindings(&WARP_EXACT_BINDINGS, flavor);
        let acescct_bindings = output.bindings(&ACESCCT_BINDINGS, flavor);
        let warp_acescct_bindings = output.bindings(&WARP_ACESCCT_BINDINGS, flavor);
        let local = LocalSize::new(VIDEO_LOCAL_CELLS_X, VIDEO_LOCAL_CELLS_Y)?;
        local.validate_for_device(context)?;
        // Варп-проходы также работают блоками 2×2 выходных пикселей (та же сетка `local`),
        // чтобы в 4 раза снизить чтение WarpGrid SSBO и накладные на Adreno 740.
        let warp_local = local;
        match color_mode {
            VideoTailColorMode::DualLut65 => {
                let make = |kind: ToneBaseKind,
                            label: &'static str,
                            spirv: &[u8],
                            bindings: &[BindingKind],
                            workgroup: LocalSize|
                 -> Result<QualityPass, GpuError> {
                    QualityPass::new_with_extra_specialization(
                        context,
                        label,
                        spirv,
                        bindings,
                        workgroup,
                        frame_slots,
                        &[SpecializationConstant {
                            constant_id: FIXED_TONE_MODEL_ID,
                            value: kind.model_id(),
                        }],
                    )
                };
                let lut_passes = Box::new([
                    make(
                        ToneBaseKind::Legacy,
                        "video_fused_ha_dual_lut_legacy",
                        spirv.ha_dual_lut,
                        &dual_lut_bindings,
                        local,
                    )?,
                    make(
                        ToneBaseKind::Agx,
                        "video_fused_ha_dual_lut_agx",
                        spirv.ha_dual_lut,
                        &dual_lut_bindings,
                        local,
                    )?,
                    make(
                        ToneBaseKind::Aces,
                        "video_fused_ha_dual_lut_aces",
                        spirv.ha_dual_lut,
                        &dual_lut_bindings,
                        local,
                    )?,
                    make(
                        ToneBaseKind::Filmic,
                        "video_fused_ha_dual_lut_filmic",
                        spirv.ha_dual_lut,
                        &dual_lut_bindings,
                        local,
                    )?,
                ]);
                let warp_lut_passes = Box::new([
                    make(
                        ToneBaseKind::Legacy,
                        "video_fused_warp_dual_lut_legacy",
                        spirv.warp_dual_lut,
                        &warp_dual_lut_bindings,
                        warp_local,
                    )?,
                    make(
                        ToneBaseKind::Agx,
                        "video_fused_warp_dual_lut_agx",
                        spirv.warp_dual_lut,
                        &warp_dual_lut_bindings,
                        warp_local,
                    )?,
                    make(
                        ToneBaseKind::Aces,
                        "video_fused_warp_dual_lut_aces",
                        spirv.warp_dual_lut,
                        &warp_dual_lut_bindings,
                        warp_local,
                    )?,
                    make(
                        ToneBaseKind::Filmic,
                        "video_fused_warp_dual_lut_filmic",
                        spirv.warp_dual_lut,
                        &warp_dual_lut_bindings,
                        warp_local,
                    )?,
                ]);
                let acescct_pass = Box::new(QualityPass::new(
                    context,
                    "video_fused_ha_acescct",
                    spirv.ha_acescct,
                    &acescct_bindings,
                    local,
                    frame_slots,
                )?);
                let warp_acescct_pass = Box::new(QualityPass::new(
                    context,
                    "video_fused_warp_acescct",
                    spirv.warp_acescct,
                    &warp_acescct_bindings,
                    warp_local,
                    frame_slots,
                )?);
                Ok(Self::DualLutByToneBase {
                    lut_passes,
                    acescct_pass,
                    warp_lut_passes,
                    warp_acescct_pass,
                })
            }
            VideoTailColorMode::Exact => Ok(Self::Exact {
                unwarped: Box::new(QualityPass::new(
                    context,
                    "video_fused_ha_exact",
                    spirv.ha_exact,
                    &exact_bindings,
                    local,
                    frame_slots,
                )?),
                warped: Box::new(QualityPass::new(
                    context,
                    "video_fused_warp_exact",
                    spirv.warp_exact,
                    &warp_exact_bindings,
                    warp_local,
                    frame_slots,
                )?),
            }),
        }
    }

    pub(super) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        match self {
            Self::DualLutByToneBase {
                lut_passes,
                acescct_pass,
                warp_lut_passes,
                warp_acescct_pass,
            } => {
                for pass in lut_passes.iter().chain(warp_lut_passes.iter()) {
                    pass.release_slot_after_fence(frame_slot)?;
                }
                acescct_pass.release_slot_after_fence(frame_slot)?;
                warp_acescct_pass.release_slot_after_fence(frame_slot)?;
                Ok(())
            }
            Self::Exact { unwarped, warped } => {
                unwarped.release_slot_after_fence(frame_slot)?;
                warped.release_slot_after_fence(frame_slot)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "привязка и проверка dispatch прохода видео-ISP (с варпом или без)"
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
        warp_binding: Option<DescriptorResource>,
        extra_bindings: TailExtraBindings,
    ) -> Result<PassPushConstants, GpuError> {
        let dispatch_extent = vk::Extent2D {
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
                warp_lut_passes,
                warp_acescct_pass,
            } => {
                if params.output_profile.rendering() == OutputRendering::SceneLog {
                    if let Some(warp) = warp_binding {
                        warp_acescct_pass.bind(
                            frame_slot,
                            &with_encoder_write(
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
                                        resource: warp,
                                    },
                                ],
                                extra_bindings,
                            ),
                        )?;
                        warp_acescct_pass.check_with_dispatch_extent(frame_slot, dispatch_extent)?;
                    } else {
                        acescct_pass.bind(
                            frame_slot,
                            &with_encoder_write(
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
                                extra_bindings,
                            ),
                        )?;
                        acescct_pass.check_with_dispatch_extent(frame_slot, dispatch_extent)?;
                    }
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
                let slot = tone_base_slot(ToneBaseKind::of(params));
                if let Some(warp) = warp_binding {
                    let pass = &mut warp_lut_passes[slot];
                    pass.bind(
                        frame_slot,
                        &with_encoder_write(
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
                                BindingWrite {
                                    binding: 7,
                                    resource: warp,
                                },
                            ],
                            extra_bindings,
                        ),
                    )?;
                    pass.check_with_dispatch_extent(frame_slot, dispatch_extent)?;
                } else {
                    let pass = &mut lut_passes[slot];
                    pass.bind(
                        frame_slot,
                        &with_encoder_write(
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
                            extra_bindings,
                        ),
                    )?;
                    pass.check_with_dispatch_extent(frame_slot, dispatch_extent)?;
                }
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
            Self::Exact { unwarped, warped } => {
                if let Some(warp) = warp_binding {
                    warped.bind(
                        frame_slot,
                        &with_encoder_write(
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
                                BindingWrite {
                                    binding: 7,
                                    resource: warp,
                                },
                            ],
                            extra_bindings,
                        ),
                    )?;
                    warped.check_with_dispatch_extent(frame_slot, dispatch_extent)?;
                } else {
                    unwarped.bind(
                        frame_slot,
                        &with_encoder_write(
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
                            extra_bindings,
                        ),
                    )?;
                    unwarped.check_with_dispatch_extent(frame_slot, dispatch_extent)?;
                }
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
        warp_mode: WarpWindowMode,
    ) -> Result<(), GpuError> {
        let with_warp = warp_mode == WarpWindowMode::Warped;
        let dispatch_extent = vk::Extent2D {
            width: push.extent.width / 2,
            height: push.extent.height / 2,
        };
        match self {
            Self::DualLutByToneBase {
                lut_passes,
                acescct_pass,
                warp_lut_passes,
                warp_acescct_pass,
            } => {
                if params.output_profile.rendering() == OutputRendering::SceneLog {
                    let pass = if with_warp { warp_acescct_pass } else { acescct_pass };
                    pass.record_with_dispatch_extent(command_buffer, frame_slot, dispatch_extent, push)
                } else {
                    let slot = tone_base_slot(ToneBaseKind::of(params));
                    let pass = if with_warp {
                        &warp_lut_passes[slot]
                    } else {
                        &lut_passes[slot]
                    };
                    pass.record_with_dispatch_extent(command_buffer, frame_slot, dispatch_extent, push)
                }
            }
            Self::Exact { unwarped, warped } => {
                let pass = if with_warp { warped } else { unwarped };
                pass.record_with_dispatch_extent(command_buffer, frame_slot, dispatch_extent, push)
            }
        }
    }
}

/// Записи привязок обычного варианта плюс (для прямого варианта) запись картинки кодера в привязку сразу за ними:
/// номер привязки основной картинки равен числу привязок обычного варианта (`VIDEO_DIRECT_ENCODER_OUTPUT_BINDING` в
/// шейдерах), следующая за ней — картинка дубля; последней (двойник со сводкой) — буфер сводки
/// (`SHADER_SUMMARY_BINDING` обёртки `*_summary.comp`).
fn with_encoder_write(base: &[BindingWrite], extra: TailExtraBindings) -> Vec<BindingWrite> {
    let mut writes = base.to_vec();
    if let Some(bindings) = extra.encoder {
        let first = u32::try_from(base.len()).unwrap_or(u32::MAX);
        writes.push(BindingWrite {
            binding: first,
            resource: bindings.main,
        });
        writes.push(BindingWrite {
            binding: first.saturating_add(1),
            resource: bindings.duplicate,
        });
    }
    if let Some(summary) = extra.summary {
        writes.push(BindingWrite {
            binding: u32::try_from(writes.len()).unwrap_or(u32::MAX),
            resource: summary,
        });
    }
    writes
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
