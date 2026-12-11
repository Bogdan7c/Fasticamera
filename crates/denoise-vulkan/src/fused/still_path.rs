//! Путь снимка поверх [`FusedDenoiser`] (сессия 10 `denoise`, DN8/DN9):
//! * [`FusedSpatialStage::RunupTemporalOnly`] — прогон кадра разбега только до Прохода 2 (обновление памяти),
//!   без Проходов 3a/3b и без записи `cell_output`;
//! * [`FusedSpatialStage::FullSpatial`] — финальный кадр снимка: полный проход до `cell_output`;
//! * [`FusedDenoiser::record_copy_cell_output_to`] — копия `cell_output` в `CleanedPhotoMosaic` без блокировки;
//! * [`FusedDenoiser::record_export_cleaned_raw16`] — обратный экспорт в `Raw16` для Cleaned DNG.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
use gpu_vulkan::compute::DescriptorResource;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};
use isp_vulkan::normalized_plane::CleanedMosaic;
use isp_vulkan::plane_mapping::PlaneMapping;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::front_pass::{CheckedFrontGeometry, FrontPassAwbShape, FrontPreviewPacking};
use isp_vulkan::viewfinder::{AwbGroupLayout, FrontPassAwbMode, PreviewGridPlan, PreviewSamplingMode};
use noise_model::SampleAveragingFactor;

use super::FusedDenoiser;
use super::export_pipeline::{CleanedRaw16Exporter, PendingCleanedRaw16};
use super::grid_carry::GridPlacement;
use super::inline_align::InlineAlignmentHook;
use super::pipelines;
use super::raw_path::{FusedRawConfig, FusedRawFrame};

/// Запланированная геометрия прямого прохода RAW (полный кадр или экранная сетка).
pub(super) struct ResolvedPreviewPlan {
    pub sampling: PreviewSamplingMode,
    pub active_cells: (u32, u32),
    pub active_extent: vk::Extent2D,
    pub origin_in_valid: vk::Offset2D,
    pub lens_shading_size: PixelSize,
    pub front_packing: Option<FrontPreviewPacking>,
    pub awb_extent: PixelSize,
    pub preview_key: Option<GridPlacement>,
    /// Как плоскость легла на сенсор (точное начало и шаг для уменьшенной): едет к хвосту ISP вместе с очищенной мозаикой.
    pub plane_mapping: PlaneMapping,
    pub effective_crop: PixelRect,
    pub averaging_factor: Option<SampleAveragingFactor>,
    pub static_map_active: bool,
}

pub(super) fn resolve_preview_plan(
    denoiser_extent: vk::Extent2D,
    capacity_cells: (u32, u32),
    static_map_active: bool,
    valid_area: PixelRect,
    checked_geom: &CheckedFrontGeometry,
    preview_grid: Option<&PreviewGridPlan>,
) -> Result<ResolvedPreviewPlan, QualityError> {
    let Some(grid) = preview_grid else {
        if checked_geom.valid_extent != denoiser_extent {
            return Err(QualityError::InvalidInput {
                what: crate::frame::TemporalRefusal::ExtentMismatch {
                    expected: (denoiser_extent.width, denoiser_extent.height),
                    actual: (checked_geom.valid_extent.width, checked_geom.valid_extent.height),
                }
                .to_string(),
            });
        }
        return Ok(ResolvedPreviewPlan {
            sampling: PreviewSamplingMode::Native1x1,
            active_cells: capacity_cells,
            active_extent: denoiser_extent,
            origin_in_valid: vk::Offset2D { x: 0, y: 0 },
            lens_shading_size: checked_geom.valid_area.size,
            front_packing: None,
            awb_extent: checked_geom.crop.size,
            preview_key: None,
            plane_mapping: PlaneMapping::Native,
            effective_crop: checked_geom.crop,
            averaging_factor: None,
            static_map_active,
        });
    };
    if !grid.fits_within_crop(checked_geom.crop) {
        return Err(QualityError::InvalidInput {
            what: format!(
                "кадрирование сетки превью {:?} не укладывается в геометрию кадра {:?}",
                grid.source_crop, checked_geom.crop
            ),
        });
    }
    if grid.output_cells.width == 0
        || grid.output_cells.height == 0
        || grid.output_cells.width > capacity_cells.0
        || grid.output_cells.height > capacity_cells.1
    {
        return Err(QualityError::InvalidInput {
            what: format!(
                "размер сетки превью {}x{} превышает ёмкость шумодава {}x{}",
                grid.output_cells.width, grid.output_cells.height, capacity_cells.0, capacity_cells.1
            ),
        });
    }
    let active_extent = vk::Extent2D {
        width: grid.output_cells.width * 2,
        height: grid.output_cells.height * 2,
    };
    let packing = FrontPreviewPacking::from_plan(grid, valid_area);
    let awb_extent = if packing.offset_cells == (0, 0) && grid.sampling == PreviewSamplingMode::Native1x1 {
        checked_geom.crop.size
    } else {
        PixelSize::new(active_extent.width, active_extent.height)
    };
    let averaging_factor = if grid.noise_averaging_factor > 1.0 {
        Some(
            SampleAveragingFactor::new(grid.noise_averaging_factor).map_err(|e| QualityError::InvalidInput {
                what: format!("коэффициент усреднения сетки превью: {e}"),
            })?,
        )
    } else {
        None
    };
    // Статическая карта дефектов 12 Мп привязана к координатам полного сенсора 1:1.
    let grid_static_map = static_map_active
        && matches!(grid.sampling, PreviewSamplingMode::Native1x1)
        && grid.cell_image_origin_in_valid == vk::Offset2D { x: 0, y: 0 };
    Ok(ResolvedPreviewPlan {
        sampling: grid.sampling,
        active_cells: (grid.output_cells.width, grid.output_cells.height),
        active_extent,
        origin_in_valid: grid.cell_image_origin_in_valid,
        lens_shading_size: grid.isp_geometry.valid_area.size,
        front_packing: Some(packing),
        awb_extent,
        preview_key: Some(GridPlacement::of_plan(grid)),
        plane_mapping: grid.plane_mapping(valid_area),
        effective_crop: grid.source_crop,
        averaging_factor,
        static_map_active: grid_static_map,
    })
}

/// Нужны ли финальные проходы 3a/3b с записью `cell_output` на текущем шаге RAW-пути.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FusedSpatialStage {
    /// Прогон кадра разбега по кольцу: Проход 1 + совмещение + Проход 2 (обновление истории), проходы 3a/3b пропущены.
    RunupTemporalOnly,
    /// Целевой кадр снимка или кадр видоискателя: полный конвейер с записью `cell_output`.
    #[default]
    FullSpatial,
}

pub(super) fn awb_layout_for_raw(
    sampling: PreviewSamplingMode,
    front_packing: Option<FrontPreviewPacking>,
    awb_mode: FrontPassAwbMode,
    valid_cells: (u32, u32),
    crop_offset_cells: (u32, u32),
    crop_cells: (u32, u32),
    raw_cfg: FusedRawConfig,
) -> AwbGroupLayout {
    if awb_mode == FrontPassAwbMode::Skip {
        return AwbGroupLayout::General;
    }
    let packed_cropped = matches!(
        front_packing,
        Some(packing) if !(packing.offset_cells == (0, 0) && sampling == PreviewSamplingMode::Native1x1)
    );
    let shape = if packed_cropped {
        FrontPassAwbShape {
            valid_cells,
            crop_offset_cells: (0, 0),
            crop_cells: valid_cells,
            group: (pipelines::PASS1_RAW_WG_X, pipelines::PASS1_RAW_WG_Y),
            grid: raw_cfg.awb_statistics.grid,
        }
    } else {
        match sampling {
            PreviewSamplingMode::AreaBox { .. } => FrontPassAwbShape {
                valid_cells,
                crop_offset_cells: (0, 0),
                crop_cells: valid_cells,
                group: (pipelines::PASS1_RAW_WG_X, pipelines::PASS1_RAW_WG_Y),
                grid: raw_cfg.awb_statistics.grid,
            },
            PreviewSamplingMode::Native1x1 => FrontPassAwbShape {
                valid_cells,
                crop_offset_cells,
                crop_cells,
                group: (pipelines::PASS1_RAW_WG_X, pipelines::PASS1_RAW_WG_Y),
                grid: raw_cfg.awb_statistics.grid,
            },
        }
    };
    shape.group_layout()
}

impl FusedDenoiser {
    /// Шаг шумодава снимка в полном разрешении полезной области:
    /// `RunupTemporalOnly` обновляет только временную память (без Проходов 3a/3b),
    /// `FullSpatial` доводит кадр до `cell_output` и возвращает готовую [`CleanedMosaic`].
    pub fn record_still_raw_step(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        stage: FusedSpatialStage,
        inline_align: Option<InlineAlignmentHook<'_>>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(command_buffer, raw_frame, None, inline_align, stage)
    }

    /// Копирует `cell_output` текущего слота в `destination` (обычно `CleanedPhotoMosaic::image`)
    /// и сразу переводит приёмник в `SHADER_READ_ONLY_OPTIMAL` для чтения проявителем.
    pub fn record_copy_cell_output_to(
        &mut self,
        command_buffer: vk::CommandBuffer,
        destination: &StorageImage,
        destination_previous: StorageImagePreviousUse,
    ) -> Result<(), QualityError> {
        let Some(cell_img) = self.resources.cell_output.as_ref() else {
            return Err(QualityError::InvalidConfig {
                what: "FusedDenoiser: CellImageDn не выделен (нет raw_support)".to_owned(),
            });
        };
        if self.resources.cell_output_prev_use != StorageImagePreviousUse::SampledRead(ConsumerStage::Compute) {
            return Err(QualityError::InvalidInput {
                what: "cell_output ещё не записан полным проходом FullSpatial".to_owned(),
            });
        }
        cell_img.record_copy_to(
            command_buffer,
            self.resources.cell_output_prev_use,
            destination,
            destination_previous,
            ConsumerStage::Compute,
        )?;
        self.resources.cell_output_prev_use = StorageImagePreviousUse::TransferRead;
        Ok(())
    }

    /// Записывает обратный экспорт текущего `cell_output` в 16-битные сырые отсчёты сенсора с масштабом `level_scale`.
    /// Звать ПОСЛЕ `record_still_raw_step(..., FullSpatial)` и ДО `record_copy_cell_output_to` (пока `cell_output`
    /// в раскладке `SHADER_READ_ONLY_OPTIMAL` для compute).
    pub fn record_export_cleaned_raw16(
        &self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        exporter: &mut CleanedRaw16Exporter,
        level_scale: u16,
        raw_fallback: Option<DescriptorResource>,
    ) -> Result<PendingCleanedRaw16, QualityError> {
        let Some(cell_img) = self.resources.cell_output.as_ref() else {
            return Err(QualityError::InvalidConfig {
                what: "FusedDenoiser: CellImageDn не выделен (нет raw_support)".to_owned(),
            });
        };
        if self.resources.cell_output_prev_use != StorageImagePreviousUse::SampledRead(ConsumerStage::Compute) {
            return Err(QualityError::InvalidInput {
                what: "экспорт Cleaned DNG требует cell_output в раскладке чтения (до record_copy_cell_output_to)"
                    .to_owned(),
            });
        }
        let Some(raw_state) = self.raw.as_ref() else {
            return Err(QualityError::InvalidConfig {
                what: "FusedDenoiser создан без raw_support".to_owned(),
            });
        };
        let Some(uniform_buf) = self.fused_uniforms.get(slot) else {
            return Err(QualityError::InvalidInput {
                what: format!("слот {slot} вне диапазона FusedDenoiser"),
            });
        };
        let lsm = raw_state
            .lens_shading_maps
            .get(slot)
            .ok_or_else(|| QualityError::InvalidInput {
                what: format!("слот виньетирования {slot} вне диапазона"),
            })?;
        let meaning = PlaneMeaningBindings::new(raw_state.meaning_slots.slot_binding(slot)?, lsm.binding())?;
        exporter.record_from_resources(
            command_buffer,
            slot,
            self.extent,
            level_scale,
            cell_img.read_only_binding(),
            self.resources.current_flags.sampled_binding(),
            raw_fallback,
            meaning,
            uniform_buf.binding(),
        )
    }
}
