//! Помощники GPU-тестов видоискателя из нормированной плоскости (план `denoise`, сессия 05, шаг 0): плоскость на CPU
//! (те же формулы `isp-model`, что у прохода уровней V4), её загрузка на GPU, прогон `ViewfinderIsp::record_from_plane`
//! и эталон «семантики плоскости».
//!
//! # Эталон семантики плоскости
//! Писатель плоскости делает виньетирование и белый точки ПО ОТСЧЁТУ (`LensShadingSampling::PerSample`), обрезку
//! баланса — у прежней основы по 1,0, у основ в рабочем пространстве — белым точки отсчёта. Видоискатель из плоскости
//! затем делает демозаик Preview 2×2 и хвост цвета, а белый точки `L` основы тона берёт в ЦЕНТРЕ ячейки (как слитый
//! проход). Эталон повторяет ровно это: та же цепочка, что у `reference_upright_encoded_in_valid_area`, но обрезка —
//! полем `PerSample`, а плоскость белого для тона — полем `PerCellCentre`.
//!
//! Подключается тестовым бинарём рядом с `viewfinder_support` (`mod viewfinder_support; mod plane_support;`).

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "помощник тестов: каждый бинарь берёт свою часть; падение — способ сообщить о провале"
)]

use ash::vk;
use camera_contract::geometry::{PixelRect, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::color::stage::{camera_rgb_to_xyz_d50, xyz_d50_to_scene_linear};
use isp_model::demosaic::{DemosaicMethod, demosaic};
use isp_model::gamut::compress_to_display_gamut;
use isp_model::image::WhiteBalancedMosaic;
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, apply_lens_shading_sampled};
use isp_model::levels::normalize_levels;
use isp_model::look::stage::apply_look;
use isp_model::params::IspParams;
use isp_model::tone::apply_tone_curve;
use isp_model::tone::base::WhitePolicy;
use isp_model::tone::working_stage::{apply_working_base, working_display_to_output, xyz_d50_to_working_scene};
use isp_model::transfer::encode_display;
use isp_model::white_balance::apply_white_balance;
use isp_model::white_level::{WhiteLevelField, WhiteLevelPlane, apply_white_balance_per_point};
use isp_vulkan::normalized_plane::NormalizedMosaicPlane;
use isp_vulkan::viewfinder::{IspStageSet, ViewfinderError, ViewfinderGeometry, ViewfinderIsp, ViewfinderPlaneFrame};

use crate::viewfinder_support::{RawFrame, UprightPixels, ViewfinderRun, readback, upright_pixels};

/// Стадии кадра плоскости в продукте и на стенде «цены разреза»: всё, кроме статистики AWB.
pub fn plane_stages() -> IspStageSet {
    IspStageSet::ALL.without(isp_vulkan::viewfinder::IspStage::AwbStatistics)
}

/// Мозаика после уровней, виньетирования с выборкой `sampling` и баланса с обрезкой — для
/// кадрирования `region`, лежащего в полезной области `valid_area`.
pub fn plane_semantics_mosaic_sampled(
    raw: &RawFrame,
    valid_area: PixelRect,
    region: PixelRect,
    params: &IspParams,
    sampling: LensShadingSampling,
) -> WhiteBalancedMosaic {
    let normalized = normalize_levels(&raw.mosaic(region).unwrap(), &params.levels);
    let place = CropInValidArea::at(
        region.left - valid_area.left,
        region.top - valid_area.top,
        valid_area.size,
    )
    .unwrap();
    let (shaded, _) = apply_lens_shading_sampled(&normalized, &params.lens_shading, place, sampling).unwrap();
    match params.white_policy {
        WhitePolicy::SensorLevel => apply_white_balance(&shaded, &params.white_balance),
        WhitePolicy::PerPoint => {
            let field = WhiteLevelField::new(&params.lens_shading, &params.white_balance, place, sampling);
            apply_white_balance_per_point(&shaded, &params.white_balance, &field)
        }
    }
}

/// Мозаика после уровней, виньетирования ПО ОТСЧЁТУ и баланса с обрезкой (семантика V4 и фото).
pub fn plane_semantics_mosaic(
    raw: &RawFrame,
    valid_area: PixelRect,
    region: PixelRect,
    params: &IspParams,
) -> WhiteBalancedMosaic {
    plane_semantics_mosaic_sampled(raw, valid_area, region, params, LensShadingSampling::PerSample)
}

/// Нормированная плоскость над всей полезной областью по отсчётам (`PerSample`, V4 и фото).
pub fn cpu_plane(raw: &RawFrame, valid_area: PixelRect, params: &IspParams) -> Vec<f32> {
    plane_semantics_mosaic(raw, valid_area, valid_area, params)
        .samples()
        .to_vec()
}

/// Нормированная плоскость над всей полезной областью по центрам ячеек 2×2 (`PerCellCentre`, передний проход 05c).
pub fn cpu_plane_cell_centre(raw: &RawFrame, valid_area: PixelRect, params: &IspParams) -> Vec<f32> {
    plane_semantics_mosaic_sampled(raw, valid_area, valid_area, params, LensShadingSampling::PerCellCentre)
        .samples()
        .to_vec()
}

/// Размер полезной области как `vk::Extent2D`.
pub fn extent_of(rect: PixelRect) -> vk::Extent2D {
    vk::Extent2D {
        width: rect.size.width,
        height: rect.size.height,
    }
}

/// Буфер GPU с плоскостью `samples` (ровно её размер).
pub fn upload_plane(context: &GpuContext, samples: &[f32]) -> DeviceBuffer {
    let bytes: Vec<u8> = samples.iter().flat_map(|value| value.to_ne_bytes()).collect();
    let buffer = DeviceBuffer::new(context, bytes.len() as u64).unwrap();
    buffer.upload_blocking(&bytes).unwrap();
    buffer
}

/// Читает плоскость с GPU как `f32`.
pub fn read_plane(buffer: &DeviceBuffer) -> Vec<f32> {
    buffer
        .read_back_blocking()
        .unwrap()
        .chunks_exact(4)
        .map(|word| f32::from_ne_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

/// Эталон семантики плоскости (см. модуль) в прямой ориентации, для любой основы тона.
pub fn reference_from_plane_semantics(
    raw: &RawFrame,
    valid_area: PixelRect,
    crop: PixelRect,
    orientation: SensorOrientation,
    params: &IspParams,
) -> UprightPixels {
    let balanced = plane_semantics_mosaic(raw, valid_area, crop, params);
    let camera_rgb = demosaic(&balanced, DemosaicMethod::Preview);
    let xyz_d50 = camera_rgb_to_xyz_d50(&camera_rgb, params.color.camera_to_xyz_d50());
    let encoded = match params.tone_base.working_stage() {
        None => {
            // Прежняя основа: тот же хвост, что у `reference_upright_in_valid_area` (обрезку 0…1 делает кодирование).
            let scene = xyz_d50_to_scene_linear(&xyz_d50, params.color.xyz_d50_to_scene(), params.color.gamut());
            let toned = apply_tone_curve(
                &compress_to_display_gamut(&scene, &params.gamut_compression),
                &params.tone,
            );
            encode_display(&apply_look(&toned, &params.look), params.output_profile.transfer())
        }
        Some(base) => {
            // Белый точки для ТОНА — в центре ячейки (как считает видоискатель), не в точке отсчёта.
            let place =
                CropInValidArea::at(crop.left - valid_area.left, crop.top - valid_area.top, valid_area.size).unwrap();
            let tone_field = WhiteLevelField::new(
                &params.lens_shading,
                &params.white_balance,
                place,
                LensShadingSampling::PerCellCentre,
            );
            let white_levels = WhiteLevelPlane::for_demosaic(&tone_field, DemosaicMethod::Preview, balanced.size());
            let working_display =
                apply_working_base(&xyz_d50_to_working_scene(&xyz_d50, base), &white_levels, base).unwrap();
            let looked = apply_look(&working_display, &params.look);
            encode_display(
                &working_display_to_output(&looked, base),
                params.output_profile.transfer(),
            )
        }
    };
    upright_pixels(&encoded, orientation)
}

/// Один кадр плоскости к записи.
#[derive(Debug, Clone, Copy)]
pub struct PlaneRequest<'a> {
    pub plane: NormalizedMosaicPlane<'a>,
    pub params: &'a IspParams,
    pub geometry: ViewfinderGeometry,
    pub display: DisplayColorSpace,
    pub stages: IspStageSet,
}

impl PlaneRequest<'_> {
    fn frame(&self, slot: usize) -> ViewfinderPlaneFrame<'_> {
        ViewfinderPlaneFrame {
            plane: self.plane,
            params: self.params,
            geometry: self.geometry,
            display_color_space: self.display,
            stages: self.stages,
            frame: BackdropFrameNumber(1),
            frame_slot: slot,
            reader: ConsumerStage::Fragment,
        }
    }
}

/// Записывает и отправляет кадр плоскости в слот `slot` (блокирующе) и читает выход и итоги слота.
pub fn run_plane_frame(
    context: &GpuContext,
    isp: &mut ViewfinderIsp,
    request: &PlaneRequest<'_>,
    slot: usize,
) -> ViewfinderRun {
    run_one_shot_blocking(context, |command_buffer| {
        isp.record_from_plane(command_buffer, &request.frame(slot))
            .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                what: format!("record_from_plane: {error}"),
            })?;
        Ok(())
    })
    .unwrap();
    readback(isp, slot)
}

/// Пытается записать кадр плоскости и отдаёт итог как есть (отказ — до команд, отправка пустая).
pub fn try_record_plane(
    context: &GpuContext,
    isp: &mut ViewfinderIsp,
    request: &PlaneRequest<'_>,
    slot: usize,
) -> Result<(), ViewfinderError> {
    let mut outcome = None;
    run_one_shot_blocking(context, |command_buffer| {
        outcome = Some(isp.record_from_plane(command_buffer, &request.frame(slot)));
        Ok(())
    })
    .unwrap();
    outcome.expect("замыкание отправки вызвано").map(|_| ())
}
