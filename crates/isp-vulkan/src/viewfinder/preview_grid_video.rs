//! Видео-кадрирование [`PreviewResolutionPolicy::VideoCrop`] (сессия `16b`, решения `DN83`–`DN85`):
//! вырезка под кадр кодера с запасом ячеек под стабилизацию (`4K` → `Native1x1`) или уменьшение
//! полного поля зрения до целевой сетки (`1080p` → `AreaBox`) без второго прохода на GPU.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};

use super::super::error::ViewfinderError;
use super::super::geometry::{OutputAllocation, ViewfinderGeometry};
use super::{PreviewGridPlan, PreviewSamplingMode, effective_averaging_factor_1d, round_down_even};

/// Вычисляет план сетки ячеек `2×2` для видеопотока с целевым размером `target_extent` и запасом `stab_margin_cells`.
pub(super) fn resolve_video_crop(
    valid_area: PixelRect,
    source_crop: PixelRect,
    sensor_orientation: SensorOrientation,
    target_extent: vk::Extent2D,
    stab_margin_cells: vk::Extent2D,
) -> Result<PreviewGridPlan, ViewfinderError> {
    if target_extent.width < 4
        || target_extent.height < 4
        || !target_extent.width.is_multiple_of(2)
        || !target_extent.height.is_multiple_of(2)
    {
        return Err(ViewfinderError::InvalidGeometry {
            what: format!(
                "целевой размер видео должен быть чётным и не меньше 4×4, получено {}×{}",
                target_extent.width, target_extent.height
            ),
        });
    }

    let src_cw = source_crop.size.width / 2;
    let src_ch = source_crop.size.height / 2;
    if src_cw == 0 || src_ch == 0 {
        return Err(ViewfinderError::InvalidGeometry {
            what: "пустое кадрирование видео".to_owned(),
        });
    }

    let tgt_long_c = target_extent.width.max(target_extent.height) / 2;
    let tgt_short_c = target_extent.width.min(target_extent.height) / 2;
    let (tgt_cw, tgt_ch) = if src_cw >= src_ch {
        (tgt_long_c, tgt_short_c)
    } else {
        (tgt_short_c, tgt_long_c)
    };

    // Если исходное кадрирование близко к целевому (`1.0×..1.25×`, напр. 4096×2304 → 3840×2160),
    // берём честный центральный кроп 1:1 сенсора с запасом под стабилизацию.
    let close_to_1x1 = src_cw >= tgt_cw && src_ch >= tgt_ch && src_cw * 4 <= tgt_cw * 5 && src_ch * 4 <= tgt_ch * 5;
    if close_to_1x1 {
        let max_mx = (src_cw - tgt_cw) / 2;
        let max_my = (src_ch - tgt_ch) / 2;
        let mx = stab_margin_cells.width.min(max_mx);
        let my = stab_margin_cells.height.min(max_my);
        let output_cells = vk::Extent2D {
            width: tgt_cw + 2 * mx,
            height: tgt_ch + 2 * my,
        };
        let off_cx = (src_cw - output_cells.width) / 2;
        let off_cy = (src_ch - output_cells.height) / 2;
        let active_crop = PixelRect {
            left: source_crop.left + off_cx * 2,
            top: source_crop.top + off_cy * 2,
            size: PixelSize::new(output_cells.width * 2, output_cells.height * 2),
        };
        let capacity_mosaic = active_crop.size;
        let isp_geometry = ViewfinderGeometry {
            valid_area,
            crop: active_crop,
            sensor_orientation,
            allocation: OutputAllocation::ReserveForCrop(capacity_mosaic),
        };
        let cell_image_origin_in_valid = vk::Offset2D {
            x: (active_crop.left - valid_area.left) as i32,
            y: (active_crop.top - valid_area.top) as i32,
        };
        return Ok(PreviewGridPlan {
            sampling: PreviewSamplingMode::Native1x1,
            output_cells,
            capacity_cells: output_cells,
            source_crop: active_crop,
            isp_geometry,
            cell_image_origin_in_valid,
            noise_averaging_factor: 1.0,
            sensor_px_per_preview_cell: (2.0, 2.0),
        });
    }

    // Если исходное кадрирование сильно крупнее цели (напр. 4096×2304 → 1920×1080),
    // уменьшаем полное поле зрения через AreaBox с сохранением калибровки виньетирования.
    if src_cw > tgt_cw && src_ch > tgt_ch {
        let output_cells = vk::Extent2D {
            width: (tgt_cw + 2 * stab_margin_cells.width).min(src_cw),
            height: (tgt_ch + 2 * stab_margin_cells.height).min(src_ch),
        };
        let scale_x = f64::from(src_cw) / f64::from(output_cells.width);
        let scale_y = f64::from(src_ch) / f64::from(output_cells.height);

        let virt_crop_w = output_cells.width * 2;
        let virt_crop_h = output_cells.height * 2;
        let virt_crop_left = round_down_even((f64::from(source_crop.left - valid_area.left) / scale_x).round() as u32);
        let virt_crop_top = round_down_even((f64::from(source_crop.top - valid_area.top) / scale_y).round() as u32);
        let virt_valid_w = round_down_even((f64::from(valid_area.size.width) / scale_x).round() as u32)
            .max(virt_crop_left + virt_crop_w)
            .max(2);
        let virt_valid_h = round_down_even((f64::from(valid_area.size.height) / scale_y).round() as u32)
            .max(virt_crop_top + virt_crop_h)
            .max(2);

        let virt_valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(virt_valid_w, virt_valid_h),
        };
        let virt_crop = PixelRect {
            left: virt_crop_left,
            top: virt_crop_top,
            size: PixelSize::new(virt_crop_w, virt_crop_h),
        };
        let capacity_mosaic = PixelSize::new(virt_crop_w, virt_crop_h);
        let isp_geometry = ViewfinderGeometry {
            valid_area: virt_valid,
            crop: virt_crop,
            sensor_orientation,
            allocation: OutputAllocation::ReserveForCrop(capacity_mosaic),
        };
        let noise_averaging_factor = effective_averaging_factor_1d(src_cw, output_cells.width)
            * effective_averaging_factor_1d(src_ch, output_cells.height);
        return Ok(PreviewGridPlan {
            sampling: PreviewSamplingMode::AreaBox {
                scale_x: scale_x as f32,
                scale_y: scale_y as f32,
            },
            output_cells,
            capacity_cells: output_cells,
            source_crop,
            isp_geometry,
            cell_image_origin_in_valid: vk::Offset2D {
                x: virt_crop_left as i32,
                y: virt_crop_top as i32,
            },
            noise_averaging_factor,
            sensor_px_per_preview_cell: (2.0 * scale_x, 2.0 * scale_y),
        });
    }

    // Запасной случай (например, маленький тестовый кадр или сильный цифровой зум): 1:1 поверх source_crop.
    let output_cells = vk::Extent2D {
        width: src_cw,
        height: src_ch,
    };
    let isp_geometry = ViewfinderGeometry {
        valid_area,
        crop: source_crop,
        sensor_orientation,
        allocation: OutputAllocation::ReserveForCrop(source_crop.size),
    };
    Ok(PreviewGridPlan {
        sampling: PreviewSamplingMode::Native1x1,
        output_cells,
        capacity_cells: output_cells,
        source_crop,
        isp_geometry,
        cell_image_origin_in_valid: vk::Offset2D {
            x: (source_crop.left - valid_area.left) as i32,
            y: (source_crop.top - valid_area.top) as i32,
        },
        noise_averaging_factor: 1.0,
        sensor_px_per_preview_cell: (2.0, 2.0),
    })
}

/// Вычисляет план сетки `2×2` для видеостабилизации с полным полем (`PreviewResolutionPolicy::VideoWarp`).
///
/// * В `4K` (когда ширина `source_crop` близка к `target_extent`, `≤ 1.25×` — например `4096×3072 → 3840×2160`)
///   остаётся `Native1x1` с вертикальным и горизонтальным запасом до `stab_margin_cells` (вплоть до всего `4:3`).
/// * В `1080p`/`720p` (когда `source_crop` существенно крупнее цели по обеим осям) используется **изотропный**
///   `AreaBox` с одинаковым шагом по X и Y, сохраняющий запас ячеек под `360° Horizon Lock` и без искажения осей.
pub(super) fn resolve_video_warp(
    valid_area: PixelRect,
    source_crop: PixelRect,
    sensor_orientation: SensorOrientation,
    target_extent: vk::Extent2D,
    stab_margin_cells: vk::Extent2D,
) -> Result<PreviewGridPlan, ViewfinderError> {
    if target_extent.width < 4
        || target_extent.height < 4
        || !target_extent.width.is_multiple_of(2)
        || !target_extent.height.is_multiple_of(2)
    {
        return Err(ViewfinderError::InvalidGeometry {
            what: format!(
                "целевой размер видео должен быть чётным и не меньше 4×4, получено {}×{}",
                target_extent.width, target_extent.height
            ),
        });
    }

    let src_cw = source_crop.size.width / 2;
    let src_ch = source_crop.size.height / 2;
    if src_cw == 0 || src_ch == 0 {
        return Err(ViewfinderError::InvalidGeometry {
            what: "пустое кадрирование видео для стабилизации".to_owned(),
        });
    }

    let tgt_long_c = target_extent.width.max(target_extent.height) / 2;
    let tgt_short_c = target_extent.width.min(target_extent.height) / 2;
    let (tgt_cw, tgt_ch) = if src_cw >= src_ch {
        (tgt_long_c, tgt_short_c)
    } else {
        (tgt_short_c, tgt_long_c)
    };

    // 4K (напр., 4096×3072 -> 3840×2160): ширина в пределах 1.25×, высота может быть полным 4:3 (+33 %).
    let near_1x1_for_4k = src_cw >= tgt_cw && src_ch >= tgt_ch && src_cw * 4 <= tgt_cw * 5;
    if near_1x1_for_4k {
        let max_mx = (src_cw - tgt_cw) / 2;
        let max_my = (src_ch - tgt_ch) / 2;
        let mx = stab_margin_cells.width.min(max_mx);
        let my = stab_margin_cells.height.min(max_my);
        let output_cells = vk::Extent2D {
            width: tgt_cw + 2 * mx,
            height: tgt_ch + 2 * my,
        };
        let off_cx = (src_cw - output_cells.width) / 2;
        let off_cy = (src_ch - output_cells.height) / 2;
        let active_crop = PixelRect {
            left: source_crop.left + off_cx * 2,
            top: source_crop.top + off_cy * 2,
            size: PixelSize::new(output_cells.width * 2, output_cells.height * 2),
        };
        let isp_geometry = ViewfinderGeometry {
            valid_area,
            crop: active_crop,
            sensor_orientation,
            allocation: OutputAllocation::ReserveForCrop(active_crop.size),
        };
        return Ok(PreviewGridPlan {
            sampling: PreviewSamplingMode::Native1x1,
            output_cells,
            capacity_cells: output_cells,
            source_crop: active_crop,
            isp_geometry,
            cell_image_origin_in_valid: vk::Offset2D {
                x: (active_crop.left - valid_area.left) as i32,
                y: (active_crop.top - valid_area.top) as i32,
            },
            noise_averaging_factor: 1.0,
            sensor_px_per_preview_cell: (2.0, 2.0),
        });
    }

    // 1080p / 720p на 4:3 сенсоре: изотропный AreaBox (равный масштаб по X и Y) на всё поле `source_crop`.
    // При 1080p (960×540 ячеек) в 4:3 (2048×1536) целевая короткая сторона под 360° Horizon Lock:
    // min_cells = ceil(960 * hypot(16, 9) / 16) + 2*4 ≈ 1112 ячеек по высоте (1482×1112 ячеек).
    if src_cw > tgt_cw && src_ch > tgt_ch {
        let diag_cells = ((f64::from(tgt_cw).hypot(f64::from(tgt_ch))).ceil() as u32)
            .saturating_add(2 * stab_margin_cells.height.min(64));
        let min_src_axis = src_cw.min(src_ch);
        let desired_short_c = diag_cells.max(tgt_ch + 2 * stab_margin_cells.height).min(min_src_axis);
        let iso_scale = (f64::from(min_src_axis) / f64::from(desired_short_c)).max(1.0);
        if iso_scale <= 1.02 {
            // Запас мал — остаёмся в Native1x1 без AreaBox.
            let output_cells = vk::Extent2D {
                width: src_cw,
                height: src_ch,
            };
            let isp_geometry = ViewfinderGeometry {
                valid_area,
                crop: source_crop,
                sensor_orientation,
                allocation: OutputAllocation::ReserveForCrop(source_crop.size),
            };
            return Ok(PreviewGridPlan {
                sampling: PreviewSamplingMode::Native1x1,
                output_cells,
                capacity_cells: output_cells,
                source_crop,
                isp_geometry,
                cell_image_origin_in_valid: vk::Offset2D {
                    x: (source_crop.left - valid_area.left) as i32,
                    y: (source_crop.top - valid_area.top) as i32,
                },
                noise_averaging_factor: 1.0,
                sensor_px_per_preview_cell: (2.0, 2.0),
            });
        }
        let out_cw = ((f64::from(src_cw) / iso_scale).round() as u32).clamp(tgt_cw, src_cw);
        let out_ch = ((f64::from(src_ch) / iso_scale).round() as u32).clamp(tgt_ch, src_ch);
        let output_cells = vk::Extent2D {
            width: out_cw,
            height: out_ch,
        };
        let scale_x = f64::from(src_cw) / f64::from(out_cw);
        let scale_y = f64::from(src_ch) / f64::from(out_ch);

        let virt_crop_w = out_cw * 2;
        let virt_crop_h = out_ch * 2;
        let virt_crop_left = round_down_even((f64::from(source_crop.left - valid_area.left) / scale_x).round() as u32);
        let virt_crop_top = round_down_even((f64::from(source_crop.top - valid_area.top) / scale_y).round() as u32);
        let virt_valid_w = round_down_even((f64::from(valid_area.size.width) / scale_x).round() as u32)
            .max(virt_crop_left + virt_crop_w)
            .max(2);
        let virt_valid_h = round_down_even((f64::from(valid_area.size.height) / scale_y).round() as u32)
            .max(virt_crop_top + virt_crop_h)
            .max(2);

        let virt_valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(virt_valid_w, virt_valid_h),
        };
        let virt_crop = PixelRect {
            left: virt_crop_left,
            top: virt_crop_top,
            size: PixelSize::new(virt_crop_w, virt_crop_h),
        };
        let isp_geometry = ViewfinderGeometry {
            valid_area: virt_valid,
            crop: virt_crop,
            sensor_orientation,
            allocation: OutputAllocation::ReserveForCrop(virt_crop.size),
        };
        let noise_averaging_factor =
            effective_averaging_factor_1d(src_cw, out_cw) * effective_averaging_factor_1d(src_ch, out_ch);
        return Ok(PreviewGridPlan {
            sampling: PreviewSamplingMode::AreaBox {
                scale_x: scale_x as f32,
                scale_y: scale_y as f32,
            },
            output_cells,
            capacity_cells: output_cells,
            source_crop,
            isp_geometry,
            cell_image_origin_in_valid: vk::Offset2D {
                x: virt_crop_left as i32,
                y: virt_crop_top as i32,
            },
            noise_averaging_factor,
            sensor_px_per_preview_cell: (2.0 * scale_x, 2.0 * scale_y),
        });
    }

    // Запасной случай (сенсор меньше выхода): 1:1 поверх source_crop.
    let output_cells = vk::Extent2D {
        width: src_cw,
        height: src_ch,
    };
    let isp_geometry = ViewfinderGeometry {
        valid_area,
        crop: source_crop,
        sensor_orientation,
        allocation: OutputAllocation::ReserveForCrop(source_crop.size),
    };
    Ok(PreviewGridPlan {
        sampling: PreviewSamplingMode::Native1x1,
        output_cells,
        capacity_cells: output_cells,
        source_crop,
        isp_geometry,
        cell_image_origin_in_valid: vk::Offset2D {
            x: (source_crop.left - valid_area.left) as i32,
            y: (source_crop.top - valid_area.top) as i32,
        },
        noise_averaging_factor: 1.0,
        sensor_px_per_preview_cell: (2.0, 2.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewfinder::preview_grid::{PreviewGridPlan, PreviewResolutionPolicy, PreviewSamplingMode};
    use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};

    fn area(width: u32, height: u32) -> PixelRect {
        PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        }
    }

    #[test]
    fn video_4k_crop_uses_native_1x1_and_respects_stab_margin() {
        let valid = area(4096, 2304);
        let crop_16_9 = ViewfinderCrop {
            aspect: CropAspect::SIXTEEN_BY_NINE,
            ..ViewfinderCrop::FULL_SENSOR
        };

        let no_margin = PreviewGridPlan::resolve(
            valid,
            &crop_16_9,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: vk::Extent2D {
                    width: 3840,
                    height: 2160,
                },
                stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
            },
        )
        .unwrap();
        assert_eq!(no_margin.sampling, PreviewSamplingMode::Native1x1);
        assert_eq!(
            no_margin.output_cells,
            vk::Extent2D {
                width: 1920,
                height: 1080
            }
        );
        assert_eq!(no_margin.source_crop.left, 128);
        assert_eq!(no_margin.source_crop.top, 72);
        assert_eq!(no_margin.cell_image_origin_in_valid, vk::Offset2D { x: 128, y: 72 });
        assert!(no_margin.fits_within_crop(valid));
        assert!(!no_margin.fits_within_crop(PixelRect {
            left: 200,
            top: 72,
            size: PixelSize::new(3840, 2160),
        }));
        assert!((no_margin.noise_averaging_factor - 1.0).abs() < 1e-6);

        let with_margin = PreviewGridPlan::resolve(
            valid,
            &crop_16_9,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: vk::Extent2D {
                    width: 3840,
                    height: 2160,
                },
                stab_margin_cells: vk::Extent2D { width: 16, height: 16 },
            },
        )
        .unwrap();
        assert_eq!(with_margin.sampling, PreviewSamplingMode::Native1x1);
        assert_eq!(
            with_margin.output_cells,
            vk::Extent2D {
                width: 1952,
                height: 1112
            }
        );
        assert_eq!(with_margin.source_crop.left, 96);
        assert_eq!(with_margin.source_crop.top, 40);
        assert!(with_margin.fits_within_crop(valid));

        // Слишком большой запас зажимается под границы 4096×2304 без переполнения.
        let clamped_margin = PreviewGridPlan::resolve(
            valid,
            &crop_16_9,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: vk::Extent2D {
                    width: 3840,
                    height: 2160,
                },
                stab_margin_cells: vk::Extent2D {
                    width: 200,
                    height: 200,
                },
            },
        )
        .unwrap();
        assert_eq!(
            clamped_margin.output_cells,
            vk::Extent2D {
                width: 2048,
                height: 1152
            }
        );
        assert_eq!(clamped_margin.source_crop.left, 0);
        assert_eq!(clamped_margin.source_crop.top, 0);
    }

    #[test]
    fn video_1080p_uses_area_box_and_rejects_invalid_target_extent() {
        let valid = area(4096, 2304);
        let crop_16_9 = ViewfinderCrop {
            aspect: CropAspect::SIXTEEN_BY_NINE,
            ..ViewfinderCrop::FULL_SENSOR
        };

        let plan_1080 = PreviewGridPlan::resolve(
            valid,
            &crop_16_9,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: vk::Extent2D {
                    width: 1920,
                    height: 1080,
                },
                stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
            },
        )
        .unwrap();
        assert!(matches!(plan_1080.sampling, PreviewSamplingMode::AreaBox { .. }));
        assert!(plan_1080.fits_within_crop(valid));
        assert!(!plan_1080.fits_within_crop(PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(3840, 2160),
        }));
        assert_eq!(
            plan_1080.output_cells,
            vk::Extent2D {
                width: 960,
                height: 540
            }
        );
        assert!(plan_1080.noise_averaging_factor > 3.5);

        let err = PreviewGridPlan::resolve(
            valid,
            &crop_16_9,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: vk::Extent2D { width: 0, height: 1080 },
                stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
            },
        );
        assert!(matches!(err, Err(ViewfinderError::InvalidGeometry { .. })));
    }

    #[test]
    fn video_warp_4k_on_4_3_keeps_native_1x1_with_full_vertical_margin_and_1080p_is_isotropic() {
        let valid_4_3 = area(4096, 3072);
        let crop_sensor = ViewfinderCrop::FULL_SENSOR;

        let plan_4k = PreviewGridPlan::resolve(
            valid_4_3,
            &crop_sensor,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoWarp {
                target_extent: vk::Extent2D {
                    width: 3840,
                    height: 2160,
                },
                stab_margin_cells: vk::Extent2D { width: 64, height: 456 },
            },
        )
        .unwrap();
        assert_eq!(plan_4k.sampling, PreviewSamplingMode::Native1x1);
        assert_eq!(
            plan_4k.output_cells,
            vk::Extent2D {
                width: 2048,
                height: 1536
            }
        );
        assert!(plan_4k.fits_within_crop(valid_4_3));

        let plan_1080 = PreviewGridPlan::resolve(
            valid_4_3,
            &crop_sensor,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoWarp {
                target_extent: vk::Extent2D {
                    width: 1920,
                    height: 1080,
                },
                stab_margin_cells: vk::Extent2D { width: 16, height: 16 },
            },
        )
        .unwrap();
        match plan_1080.sampling {
            PreviewSamplingMode::AreaBox { scale_x, scale_y } => {
                assert!(
                    (scale_x - scale_y).abs() < 0.01,
                    "масштаб должен быть изотропным: {scale_x} vs {scale_y}"
                );
            }
            PreviewSamplingMode::Native1x1 => panic!("ожидался изотропный AreaBox для 1080p"),
        }
        assert!(plan_1080.output_cells.height >= 1100);
        assert!(plan_1080.fits_within_crop(valid_4_3));
    }
}
