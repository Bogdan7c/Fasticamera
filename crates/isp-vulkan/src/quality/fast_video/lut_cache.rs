//! Быстрые проходы видеостенда V4 (сессия denoise 07 / 16b):
//!   * кэш запечённых 3D-LUT с логарифмическим шейпером (`ALLOCATION_LG2`);
//!   * раздельные выходные проходы через одиночную/двойную 3D-LUT;
//!   * слитые проходы «однопроходный демозаик + (точный хвост | одиночная LUT | двойная LUT)».
//!
//! Модуль вынесен отдельно от `workload.rs` и `stages.rs`, чтобы не раздувать центральные файлы.

use std::hash::{Hash, Hasher};

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::{BindingKind, BindingWrite, DescriptorResource, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::lut3d_image::Lut3dImage;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::color_lut_probe::shaper_max_for_white_level;
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling};
use isp_model::params::IspParams;
use isp_model::tone::base::ResolvedToneBase;
use isp_model::white_level::WhiteLevelField;

use crate::look::pack_look_uniforms;
use crate::quality::error::QualityError;
use crate::quality::frame_params::CfaCode;
use crate::quality::pass::{PassPushConstants, QualityPass};
use crate::quality::stages::OutputUniforms;
use crate::quality::tuning::{HeadroomTuning, LutWhiteScheme};
use crate::shaders::blobs;
use crate::tone_base::pack_tone_base_uniforms;

pub(crate) const FIXED_TONE_MODEL_ID: u32 = 3;

/// Логарифмический шейпер 3D-LUT (`offset = 2^-10`, верх — из `shaper_max_for_white_level`).
const LUT_SHAPER_OFFSET: f32 = 1.0 / 1024.0;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ShaperConstants {
    pub offset: f32,
    pub log_min: f32,
    pub inv_log_span: f32,
}

impl ShaperConstants {
    pub(crate) fn for_white_level(max_white_level: f32) -> Self {
        let log_min = LUT_SHAPER_OFFSET.log2();
        let max_value = shaper_max_for_white_level(max_white_level);
        let log_max = (max_value + LUT_SHAPER_OFFSET).log2();
        Self {
            offset: LUT_SHAPER_OFFSET,
            log_min,
            inv_log_span: 1.0 / (log_max - log_min),
        }
    }

    pub(crate) fn default_10bit() -> Self {
        Self::for_white_level(1.0)
    }
}

/// Диапазон собственного белого точки виньетирования `L(pos)` для запекания 3D-LUT.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WhiteLevelRange {
    pub low: f32,
    pub high: f32,
}

impl WhiteLevelRange {
    /// Считает центральный белый (`SingleCenter`) или пару `(min, max)` по сетке вырезки `crop` (`DualCenterCorner`).
    /// Для `Legacy` белый уровень фиксирован (`1.0`).
    pub(crate) fn from_crop(
        params: &IspParams,
        crop: CropInValidArea,
        crop_extent: vk::Extent2D,
        scheme: LutWhiteScheme,
    ) -> Self {
        if matches!(params.tone_base, ResolvedToneBase::Legacy) {
            return Self { low: 1.0, high: 1.0 };
        }
        let field = WhiteLevelField::new(
            &params.lens_shading,
            &params.white_balance,
            crop,
            LensShadingSampling::PerSample,
        );
        match scheme {
            LutWhiteScheme::SingleCenter => {
                let center = field.level_at(crop_extent.width / 2, crop_extent.height / 2).max(1.0);
                Self {
                    low: center,
                    high: center,
                }
            }
            LutWhiteScheme::DualCenterCorner => {
                let mut low = f32::INFINITY;
                let mut high = 1.0_f32;
                let grid_steps = 8_u32;
                let max_x = crop_extent.width.saturating_sub(1);
                let max_y = crop_extent.height.saturating_sub(1);
                for iy in 0..=grid_steps {
                    let y = (iy * max_y) / grid_steps;
                    for ix in 0..=grid_steps {
                        let x = (ix * max_x) / grid_steps;
                        let level = field.level_at(x, y).max(1.0);
                        low = low.min(level);
                        high = high.max(level);
                    }
                }
                Self {
                    low: low.max(1.0),
                    high: high.max(low.max(1.0)),
                }
            }
        }
    }

    /// Считает центральный белый (`SingleCenter`) или пару `(min, max)` по сетке всего кадра (`DualCenterCorner`).
    /// Для `Legacy` белый уровень фиксирован (`1.0`).
    #[cfg(test)]
    pub(crate) fn from_params(params: &IspParams, extent: vk::Extent2D, scheme: LutWhiteScheme) -> Self {
        let valid_size = PixelSize::new(extent.width, extent.height);
        Self::from_crop(params, CropInValidArea::whole(valid_size), extent, scheme)
    }
}

/// Хеш всех параметров кадра, от которых зависит запечённая 3D-LUT.
pub(crate) fn color_lut_fingerprint(
    params: &IspParams,
    frame_bytes: &[u8],
    white_range: WhiteLevelRange,
    shaper: ShaperConstants,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // Пропускаем source_area / black_levels / sensor white_and_gains (первые 48 байт): цвет зависит от матриц, охвата, тона и политики белого.
    let color_tail_frame = frame_bytes.get(48..).unwrap_or(frame_bytes);
    color_tail_frame.hash(&mut hasher);
    pack_tone_base_uniforms(params).hash(&mut hasher);
    pack_look_uniforms(params).hash(&mut hasher);
    if let Some(lut) = &params.look.lut {
        lut.size().hash(&mut hasher);
        for node in lut.nodes() {
            for channel in node {
                channel.to_bits().hash(&mut hasher);
            }
        }
    }
    white_range.low.to_bits().hash(&mut hasher);
    white_range.high.to_bits().hash(&mut hasher);
    shaper.inv_log_span.to_bits().hash(&mut hasher);
    hasher.finish()
}

/// Привязки выпечки: 0=image3D, 1=FrameParams, 2=ToneBase, 3=LensShading, 4=LookParams, 5=LookLut.
const BAKE_BINDINGS: [BindingKind; 6] = [
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

/// Хранит 1 или 2 3D-LUT и запекает их по требованию при первом кадре или смене стиля.
pub(crate) struct ColorLutCache {
    lut_low: Lut3dImage,
    lut_high: Option<Lut3dImage>,
    bake_low: QualityPass,
    bake_high: Option<QualityPass>,
    grid_size: u32,
    white_scheme: LutWhiteScheme,
    shaper: ShaperConstants,
    last_fingerprint: Option<u64>,
    last_white_range: WhiteLevelRange,
    has_baked: bool,
}

impl ColorLutCache {
    pub(crate) fn new(
        context: &GpuContext,
        frame_slots: usize,
        size: u32,
        white_scheme: LutWhiteScheme,
        tuning: HeadroomTuning,
    ) -> Result<Self, QualityError> {
        let bake_local = LocalSize::new(8, 8)?;
        bake_local.validate_for_device(context)?;
        let spec = [SpecializationConstant {
            constant_id: FIXED_TONE_MODEL_ID,
            value: tuning.output_tone_model.specialization_value(),
        }];
        let lut_low = Lut3dImage::new(context, size)?;
        let bake_low = QualityPass::new_with_extra_specialization(
            context,
            "v4_color_lut_bake_low",
            blobs::V4_COLOR_LUT_BAKE_COMP,
            &BAKE_BINDINGS,
            bake_local,
            frame_slots,
            &spec,
        )?;
        let (lut_high, bake_high) = match white_scheme {
            LutWhiteScheme::SingleCenter => (None, None),
            LutWhiteScheme::DualCenterCorner => {
                let high = Lut3dImage::new(context, size)?;
                let pass = QualityPass::new_with_extra_specialization(
                    context,
                    "v4_color_lut_bake_high",
                    blobs::V4_COLOR_LUT_BAKE_COMP,
                    &BAKE_BINDINGS,
                    bake_local,
                    frame_slots,
                    &spec,
                )?;
                (Some(high), Some(pass))
            }
        };
        Ok(Self {
            lut_low,
            lut_high,
            bake_low,
            bake_high,
            grid_size: size,
            white_scheme,
            shaper: ShaperConstants::default_10bit(),
            last_fingerprint: None,
            last_white_range: WhiteLevelRange { low: 1.0, high: 1.0 },
            has_baked: false,
        })
    }

    pub(crate) fn gpu_bytes(&self) -> u64 {
        self.lut_low.size_bytes() + self.lut_high.as_ref().map_or(0, Lut3dImage::size_bytes)
    }

    pub(crate) fn invalidate(&mut self) {
        self.last_fingerprint = None;
        self.has_baked = false;
    }

    pub(crate) fn white_scheme(&self) -> LutWhiteScheme {
        self.white_scheme
    }

    pub(crate) fn shaper(&self) -> ShaperConstants {
        self.shaper
    }

    pub(crate) fn white_range(&self) -> WhiteLevelRange {
        self.last_white_range
    }

    pub(crate) fn low_sampled_binding(&self) -> DescriptorResource {
        self.lut_low.sampled_binding()
    }

    pub(crate) fn high_sampled_binding(&self) -> Option<DescriptorResource> {
        self.lut_high.as_ref().map(Lut3dImage::sampled_binding)
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.bake_low.release_slot_after_fence(frame_slot)?;
        if let Some(high) = &self.bake_high {
            high.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }

    /// Проверяет необходимость перепекания для всего кадра, при необходимости привязывает и проверяет 3D dispatch.
    pub(crate) fn prepare_if_dirty(
        &mut self,
        frame_slot: usize,
        params: &IspParams,
        extent: vk::Extent2D,
        frame_bytes: &[u8],
        uniforms: OutputUniforms,
    ) -> Result<Option<PendingLutBake>, QualityError> {
        let valid_size = PixelSize::new(extent.width, extent.height);
        self.prepare_if_dirty_for_crop(
            frame_slot,
            params,
            CropInValidArea::whole(valid_size),
            extent,
            frame_bytes,
            uniforms,
        )
    }

    /// Проверяет необходимость перепекания с учётом диапазона белого именно внутри активной вырезки `crop`.
    pub(crate) fn prepare_if_dirty_for_crop(
        &mut self,
        frame_slot: usize,
        params: &IspParams,
        crop: CropInValidArea,
        crop_extent: vk::Extent2D,
        frame_bytes: &[u8],
        uniforms: OutputUniforms,
    ) -> Result<Option<PendingLutBake>, QualityError> {
        let white_range = WhiteLevelRange::from_crop(params, crop, crop_extent, self.white_scheme);
        let shaper = ShaperConstants::for_white_level(white_range.high);
        let fingerprint = color_lut_fingerprint(params, frame_bytes, white_range, shaper);
        if self.has_baked && self.last_fingerprint == Some(fingerprint) {
            return Ok(None);
        }

        let extent_3d = vk::Extent2D {
            width: self.grid_size,
            height: self.grid_size,
        };
        let cfa = CfaCode::from_pattern(params.pattern);
        let push_low = PassPushConstants {
            extent: extent_3d,
            cfa,
            pass_mode: 0,
            pass_parameters: [shaper.offset, shaper.log_min, shaper.inv_log_span, white_range.low],
        };
        self.bake_low.bind(
            frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: self.lut_low.storage_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: uniforms.frame_parameters,
                },
                BindingWrite {
                    binding: 2,
                    resource: uniforms.style.tone_base,
                },
                BindingWrite {
                    binding: 3,
                    resource: uniforms.lens_shading_map,
                },
                BindingWrite {
                    binding: 4,
                    resource: uniforms.style.look,
                },
                BindingWrite {
                    binding: 5,
                    resource: uniforms.style.look_lut,
                },
            ],
        )?;
        self.bake_low.check_volume(frame_slot, &push_low, self.grid_size)?;

        let push_high = match (&mut self.bake_high, &self.lut_high) {
            (Some(pass_high), Some(lut_high)) => {
                let push = PassPushConstants {
                    pass_parameters: [shaper.offset, shaper.log_min, shaper.inv_log_span, white_range.high],
                    ..push_low
                };
                pass_high.bind(
                    frame_slot,
                    &[
                        BindingWrite {
                            binding: 0,
                            resource: lut_high.storage_binding(),
                        },
                        BindingWrite {
                            binding: 1,
                            resource: uniforms.frame_parameters,
                        },
                        BindingWrite {
                            binding: 2,
                            resource: uniforms.style.tone_base,
                        },
                        BindingWrite {
                            binding: 3,
                            resource: uniforms.lens_shading_map,
                        },
                        BindingWrite {
                            binding: 4,
                            resource: uniforms.style.look,
                        },
                        BindingWrite {
                            binding: 5,
                            resource: uniforms.style.look_lut,
                        },
                    ],
                )?;
                pass_high.check_volume(frame_slot, &push, self.grid_size)?;
                Some(push)
            }
            _ => None,
        };

        Ok(Some(PendingLutBake {
            fingerprint,
            white_range,
            shaper,
            push_low,
            push_high,
        }))
    }

    /// Записывает команды выпечки 3D-LUT и барьер `GENERAL -> SHADER_READ_ONLY_OPTIMAL`.
    pub(crate) fn record_bake(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        pending: PendingLutBake,
    ) -> Result<(), GpuError> {
        let prev = if self.has_baked {
            StorageImagePreviousUse::SampledRead(ConsumerStage::Compute)
        } else {
            StorageImagePreviousUse::NotUsedYet
        };
        self.lut_low.record_prepare_for_compute_write(command_buffer, prev);
        if let Some(lut_high) = &self.lut_high {
            lut_high.record_prepare_for_compute_write(command_buffer, prev);
        }

        self.bake_low
            .record_volume(command_buffer, frame_slot, &pending.push_low, self.grid_size)?;
        if let (Some(pass_high), Some(lut_high), Some(push_high)) = (&self.bake_high, &self.lut_high, pending.push_high)
        {
            pass_high.record_volume(command_buffer, frame_slot, &push_high, self.grid_size)?;
            lut_high.record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        }
        self.lut_low
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);

        self.last_fingerprint = Some(pending.fingerprint);
        self.last_white_range = pending.white_range;
        self.shaper = pending.shaper;
        self.has_baked = true;
        Ok(())
    }
}

pub(crate) struct PendingLutBake {
    fingerprint: u64,
    white_range: WhiteLevelRange,
    shaper: ShaperConstants,
    push_low: PassPushConstants,
    push_high: Option<PassPushConstants>,
}

impl PendingLutBake {
    pub(crate) fn white_range(&self) -> WhiteLevelRange {
        self.white_range
    }

    pub(crate) fn shaper(&self) -> ShaperConstants {
        self.shaper
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use isp_model::cfa::BayerPattern;
    use isp_model::exposure::ExposureGain;
    use isp_model::image::DisplayGamut;
    use isp_model::lens_shading::{LensShadingGainMap, LensShadingStep};
    use isp_model::look::LookControls;
    use isp_model::tone::base::ToneBase;

    use super::*;
    use crate::quality::test_params::quality_params_with_look;

    #[test]
    fn crop_white_range_is_tighter_than_full_sensor_when_corners_vignette() {
        let mut points = Vec::new();
        for y in 0..9_u32 {
            for x in 0..12_u32 {
                let dx = (x as f32 - 5.5) / 5.5;
                let dy = (y as f32 - 4.0) / 4.0;
                let g = 1.0 + 4.5 * (dx * dx + dy * dy);
                points.push([g; 4]);
            }
        }
        let map = Arc::new(LensShadingGainMap::new(12, 9, points).unwrap());
        let mut params = quality_params_with_look(
            BayerPattern::RGGB,
            ToneBase::Agx(Default::default()),
            LookControls::default(),
        );
        params.lens_shading = LensShadingStep::Apply(map);

        let full_extent = vk::Extent2D {
            width: 4096,
            height: 3072,
        };
        let full_range = WhiteLevelRange::from_params(&params, full_extent, LutWhiteScheme::DualCenterCorner);
        let crop_extent = vk::Extent2D {
            width: 3840,
            height: 2160,
        };
        let crop = CropInValidArea::at(128, 456, PixelSize::new(4096, 3072)).unwrap();
        let crop_range = WhiteLevelRange::from_crop(&params, crop, crop_extent, LutWhiteScheme::DualCenterCorner);
        assert!(
            crop_range.high < full_range.high,
            "диапазон белого в центре 16:9 должен быть уже полного 4:3: crop={}, full={}",
            crop_range.high,
            full_range.high
        );

        let mut legacy = params;
        legacy.tone_base = ToneBase::Legacy
            .resolve(ExposureGain::UNITY, DisplayGamut::Srgb)
            .unwrap();
        let legacy_range = WhiteLevelRange::from_crop(&legacy, crop, crop_extent, LutWhiteScheme::DualCenterCorner);
        assert_eq!(legacy_range.low, 1.0);
        assert_eq!(legacy_range.high, 1.0);
    }
}
