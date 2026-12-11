//! Сетка превью видоискателя (сессия `08c`, решение `218`):
//! расчёт разрешения превью под логический размер экрана, выбор режима (`AreaBox` vs `Native1x1` при зуме)
//! и честный коэффициент усреднения отсчётов `K_eff` для модели шума `σ²`.
//!
//! Модуль чисто расчётный (без GPU): владеет переводом `(valid_area, ViewfinderCrop, SensorOrientation,
//! PreviewResolutionPolicy)` в [`PreviewGridPlan`].

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{ViewfinderCrop, ZoomFactor};

use super::error::ViewfinderError;
use super::geometry::{OutputAllocation, ViewfinderGeometry};
use crate::plane_mapping::{PlaneMapping, ReducedPlane};

#[path = "preview_grid_video.rs"]
mod video_crop;
#[path = "preview_grid_field.rs"]
pub(crate) mod video_field;

/// Политика выбора разрешения превью видоискателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewResolutionPolicy {
    /// Прежний путь: полное разрешение полезной области сенсора (`valid_area / 2`).
    #[default]
    FullSensor,
    /// Подгонка под логический размер экрана: уменьшение area-box фильтром по фазам CFA, а при
    /// приближении кадрирования до `crop_upright_cells ≤ display_logical` — плавный переход на `1:1` сенсора.
    ScreenSize {
        /// Логический размер цели показа в пикселях (уже с учётом поворота дисплея).
        display_logical: vk::Extent2D,
    },
    /// Видео-кадрирование под целевой размер кадра кодера с запасом ячеек под стабилизацию (`16b`).
    VideoCrop {
        /// Целевой размер кадра видеокодера в пикселях (чётный, не меньше 4×4).
        target_extent: vk::Extent2D,
        /// Запас ячеек 2×2 с каждой стороны для стабилизации.
        stab_margin_cells: vk::Extent2D,
    },
    /// Полное поле сенсора (`4:3`) для видеостабилизации с сеточным варпом (`WarpGrid`, сессия `07`):
    /// в `4K` даёт `Native1x1` с полным запасом `stab_margin_cells` (вкл. `4096×3072`), в `1080p`/`720p` —
    /// изотропный `AreaBox` с равными шагами по X и Y, чтобы `360° Horizon Lock` не искажал пропорции.
    VideoWarp {
        /// Целевой размер кадра видеокодера в пикселях (чётный, не меньше 4×4).
        target_extent: vk::Extent2D,
        /// Запас ячеек 2×2 с каждой стороны вокруг кадра кодера.
        stab_margin_cells: vk::Extent2D,
    },
    /// Поле обработки видео ровно под режим (сессия `11a`): центрированное поле `field_size` в пикселях сенсора.
    /// Размер поля и ширину окна файла `window_width_px` считает владелец стабилизации; в `4K` окно читается 1:1
    /// (`Native1x1`), в `1080p`/`720p` поле уменьшается до шумодава так, чтобы окно легло на файл 1:1 (`AreaBox`).
    /// Не зависит от цифрового зума: шаги зума не пересоздают шумодав. Продуктовая политика видео;
    /// `VideoWarp`/`VideoCrop` остались эталонами прежнего поля для стенда сравнения и паритетных тестов.
    VideoField {
        /// Размер кадра цепочки (чётный, не меньше 4×4): файл или кадр фото у `QuickTake`.
        target_extent: vk::Extent2D,
        /// Размер поля обработки в пикселях сенсора (чётный, не больше полезной области).
        field_size: PixelSize,
        /// Ширина окна файла (масштаб 1.0×) в пикселях сенсора: по ней считается уменьшение до шумодава.
        window_width_px: u32,
    },
    /// «Чёткий» план зума поверх [`Self::VideoField`] (сессия `11a`, пакет `P1b`): на покое зума обрабатывается поле
    /// `field` вокруг приближенного окна (НЕ обязательно по центру области) с явным шагом чтения, а ёмкость картинок
    /// остаётся ёмкостью широкого плана — буферы шумодава при смене плана не пересоздаются.
    VideoFieldZoomed {
        /// Размер кадра цепочки (чётный, не меньше 4×4).
        target_extent: vk::Extent2D,
        /// Прямоугольник поля в буфере: внутри полезной области, края по ячейке `2×2`.
        field: PixelRect,
        /// Пикселей сенсора на пиксель файла (`>= 1.0`): `1.0` — чтение 1:1, больше — `AreaBox` ровно с этим шагом.
        step: video_field::ReadStep,
        /// Ёмкость картинок в ячейках `2×2` (ёмкость широкого плана).
        capacity_cells: vk::Extent2D,
    },
}

/// Способ получения ячейки превью из сырого кадра сенсора.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PreviewSamplingMode {
    /// Прямое чтение ячеек 2×2 сенсора `1:1` без усреднения.
    Native1x1,
    /// Снижение разрешения сепарабельным 2D area-box фильтром по фазам CFA с шагами `scale_x × scale_y` ячеек.
    AreaBox {
        /// Отношение `source_crop_cells.width / output_cells.width` (> 1.0).
        scale_x: f32,
        /// Отношение `source_crop_cells.height / output_cells.height` (> 1.0).
        scale_y: f32,
    },
}

/// Готовый план сетки превью на один кадр.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreviewGridPlan {
    /// Режим чтения сырого кадра (`Native1x1` или `AreaBox`).
    pub sampling: PreviewSamplingMode,
    /// Активный размер сетки в ячейках 2×2 (в осях сенсора).
    pub output_cells: vk::Extent2D,
    /// Ёмкость выделения буферов под это соотношение сторон (для зума `1.0×` — 0 реаллокаций при зуме).
    pub capacity_cells: vk::Extent2D,
    /// Кадрирование на исходном сенсоре в пикселях буфера (чётное, внутри `valid_area`).
    pub source_crop: PixelRect,
    /// Виртуальная геометрия для `ViewfinderIsp` / `PlaneMeaning` / `LensShadingMapBuffer`.
    pub isp_geometry: ViewfinderGeometry,
    /// Смещение `CleanedCellImage` относительно `isp_geometry.valid_area` (в пикселях мозаики, чётное).
    pub cell_image_origin_in_valid: vk::Offset2D,
    /// Эффективный коэффициент усреднения независимых отсчётов `K_eff ≥ 1.0` для пересчёта `σ² / K_eff`.
    pub noise_averaging_factor: f64,
    /// Сколько пикселей исходного буфера сенсора приходится на 1 ячейку превью по осям `(X, Y)`.
    pub sensor_px_per_preview_cell: (f64, f64),
}

impl PreviewGridPlan {
    /// Сколько пикселей буфера сенсора приходится на ОДИН пиксель плоскости сетки (ячейка `2×2` — два пикселя плоскости)
    /// по осям `(X, Y)`; не мельче `1.0`.
    ///
    /// Единственная формула перевода «плоскость сетки ↔ сенсор»: `xb = scale.0 · xp + source_crop.left`,
    /// `yb = scale.1 · yp + source_crop.top`. По ней движение (`render-loop`) и перенос памяти шумодава между сетками
    /// (`denoise-vulkan`) переводят координаты, второй копии нет.
    #[must_use]
    pub fn sensor_px_per_plane_px(&self) -> (f64, f64) {
        (
            (self.sensor_px_per_preview_cell.0 * 0.5).max(1.0),
            (self.sensor_px_per_preview_cell.1 * 0.5).max(1.0),
        )
    }

    /// Как плоскость этого плана лежит на сенсоре с полезной областью `sensor_valid_area` (НЕ виртуальной области
    /// `isp_geometry`): для `1:1` — [`PlaneMapping::Native`], для `AreaBox` — точное начало поля и шаг, по которым
    /// передний проход читает сенсор. Хвост ISP считает положение пикселей файла по этому соответствию, поэтому
    /// округление «виртуальной» области (`isp_geometry`) на картинку не влияет.
    #[must_use]
    pub fn plane_mapping(&self, sensor_valid_area: PixelRect) -> PlaneMapping {
        match self.sampling {
            PreviewSamplingMode::Native1x1 => PlaneMapping::Native,
            PreviewSamplingMode::AreaBox { .. } => {
                let (step_x, step_y) = self.sensor_px_per_plane_px();
                PlaneMapping::Reduced(ReducedPlane {
                    sensor_valid_size: sensor_valid_area.size,
                    origin_px: (
                        (self.source_crop.left - sensor_valid_area.left) as f32,
                        (self.source_crop.top - sensor_valid_area.top) as f32,
                    ),
                    sensor_px_per_plane_px: (step_x as f32, step_y as f32),
                })
            }
        }
    }

    /// Проверяет, совместим ли план сетки превью с кадрированием `crop` кадра: область, которую читает план
    /// (`source_crop`), обязана целиком лежать внутри `crop`.
    ///
    /// Для превью (`ScreenSize`, `AreaBox` на всё кадрирование) `source_crop` совпадает с `crop`; для видео-вырезки
    /// `1:1` (`VideoCrop`) и поля обработки видео (`VideoField`, и `1:1`, и `AreaBox`) это строго вложенное
    /// центральное окно (напр. поле `4096×2502` внутри полного `4096×3072`).
    pub fn fits_within_crop(&self, crop: PixelRect) -> bool {
        let src_right = self.source_crop.left.saturating_add(self.source_crop.size.width);
        let src_bottom = self.source_crop.top.saturating_add(self.source_crop.size.height);
        let crop_right = crop.left.saturating_add(crop.size.width);
        let crop_bottom = crop.top.saturating_add(crop.size.height);
        self.source_crop.left >= crop.left
            && self.source_crop.top >= crop.top
            && src_right <= crop_right
            && src_bottom <= crop_bottom
    }

    /// Рассчитывает план сетки превью для кадрирования `crop` и политики `policy`.
    pub fn resolve(
        valid_area: PixelRect,
        crop: &ViewfinderCrop,
        sensor_orientation: SensorOrientation,
        policy: PreviewResolutionPolicy,
    ) -> Result<Self, ViewfinderError> {
        let source_crop = crop.resolve(valid_area)?;
        let capacity_crop = ViewfinderCrop {
            zoom: ZoomFactor::NONE,
            ..*crop
        }
        .resolve(valid_area)?;

        match policy {
            PreviewResolutionPolicy::FullSensor => {
                let output_cells = vk::Extent2D {
                    width: valid_area.size.width / 2,
                    height: valid_area.size.height / 2,
                };
                let isp_geometry = ViewfinderGeometry::from_crop(valid_area, crop, sensor_orientation)?;
                Ok(Self {
                    sampling: PreviewSamplingMode::Native1x1,
                    output_cells,
                    capacity_cells: output_cells,
                    source_crop,
                    isp_geometry,
                    cell_image_origin_in_valid: vk::Offset2D { x: 0, y: 0 },
                    noise_averaging_factor: 1.0,
                    sensor_px_per_preview_cell: (2.0, 2.0),
                })
            }
            PreviewResolutionPolicy::ScreenSize { display_logical } => resolve_screen_size(
                valid_area,
                source_crop,
                capacity_crop,
                sensor_orientation,
                display_logical,
            ),
            PreviewResolutionPolicy::VideoCrop {
                target_extent,
                stab_margin_cells,
            } => video_crop::resolve_video_crop(
                valid_area,
                source_crop,
                sensor_orientation,
                target_extent,
                stab_margin_cells,
            ),
            PreviewResolutionPolicy::VideoWarp {
                target_extent,
                stab_margin_cells,
            } => video_crop::resolve_video_warp(
                valid_area,
                source_crop,
                sensor_orientation,
                target_extent,
                stab_margin_cells,
            ),
            PreviewResolutionPolicy::VideoField {
                target_extent,
                field_size,
                window_width_px,
            } => video_field::resolve_video_field(
                valid_area,
                sensor_orientation,
                target_extent,
                field_size,
                window_width_px,
            ),
            PreviewResolutionPolicy::VideoFieldZoomed {
                target_extent,
                field,
                step,
                capacity_cells,
            } => video_field::resolve_video_field_zoomed(
                valid_area,
                sensor_orientation,
                target_extent,
                field,
                step,
                capacity_cells,
            ),
        }
    }
}

fn resolve_screen_size(
    valid_area: PixelRect,
    source_crop: PixelRect,
    capacity_crop: PixelRect,
    sensor_orientation: SensorOrientation,
    display_logical: vk::Extent2D,
) -> Result<PreviewGridPlan, ViewfinderError> {
    if display_logical.width == 0 || display_logical.height == 0 {
        return Err(ViewfinderError::InvalidGeometry {
            what: format!(
                "размер экрана для превью должен быть ненулевым, получено {}x{}",
                display_logical.width, display_logical.height
            ),
        });
    }
    let target_short = display_logical.width.min(display_logical.height).max(2);
    let target_long = display_logical.width.max(display_logical.height).max(2);
    let swapped = sensor_orientation.quarter_turns_clockwise() % 2 == 1;

    let cap_cw = capacity_crop.size.width / 2;
    let cap_ch = capacity_crop.size.height / 2;
    let capacity_cells = fit_cells_to_target(cap_cw, cap_ch, swapped, target_short, target_long);

    let crop_cw = source_crop.size.width / 2;
    let crop_ch = source_crop.size.height / 2;
    let (crop_up_w, crop_up_h) = if swapped {
        (crop_ch, crop_cw)
    } else {
        (crop_cw, crop_ch)
    };

    // Переход на 1:1 сенсора происходит ровно тогда, когда исходная вырезка ячеек целиком
    // помещается в целевой логический экран (`crop_upright ≤ target`).
    if crop_up_w <= target_short && crop_up_h <= target_long {
        let output_cells = vk::Extent2D {
            width: crop_cw.min(capacity_cells.width),
            height: crop_ch.min(capacity_cells.height),
        };
        let active_crop = PixelRect {
            left: source_crop.left,
            top: source_crop.top,
            size: PixelSize::new(output_cells.width * 2, output_cells.height * 2),
        };
        let capacity_mosaic = PixelSize::new(capacity_cells.width * 2, capacity_cells.height * 2);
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
            capacity_cells,
            source_crop: active_crop,
            isp_geometry,
            cell_image_origin_in_valid,
            noise_averaging_factor: 1.0,
            sensor_px_per_preview_cell: (2.0, 2.0),
        });
    }

    let fitted = fit_cells_to_target(crop_cw, crop_ch, swapped, target_short, target_long);
    let output_cells = vk::Extent2D {
        width: fitted.width.min(capacity_cells.width),
        height: fitted.height.min(capacity_cells.height),
    };
    let scale_x = f64::from(crop_cw) / f64::from(output_cells.width);
    let scale_y = f64::from(crop_ch) / f64::from(output_cells.height);

    // Строим пропорциональную виртуальную полезную область и виртуальное кадрирование, чтобы
    // `LensShadingStep` и `ViewfinderIsp` вычисляли ту же долю координат (0..1) на карте виньетирования.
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
    let capacity_mosaic = PixelSize::new(capacity_cells.width * 2, capacity_cells.height * 2);
    let isp_geometry = ViewfinderGeometry {
        valid_area: virt_valid,
        crop: virt_crop,
        sensor_orientation,
        allocation: OutputAllocation::ReserveForCrop(capacity_mosaic),
    };
    let noise_averaging_factor = effective_averaging_factor_1d(crop_cw, output_cells.width)
        * effective_averaging_factor_1d(crop_ch, output_cells.height);

    Ok(PreviewGridPlan {
        sampling: PreviewSamplingMode::AreaBox {
            scale_x: scale_x as f32,
            scale_y: scale_y as f32,
        },
        output_cells,
        capacity_cells,
        source_crop,
        isp_geometry,
        cell_image_origin_in_valid: vk::Offset2D {
            x: virt_crop_left as i32,
            y: virt_crop_top as i32,
        },
        noise_averaging_factor,
        sensor_px_per_preview_cell: (2.0 * scale_x, 2.0 * scale_y),
    })
}

fn fit_cells_to_target(cw: u32, ch: u32, swapped: bool, target_short: u32, target_long: u32) -> vk::Extent2D {
    let (up_w, up_h) = if swapped { (ch, cw) } else { (cw, ch) };
    let scale = (f64::from(up_w) / f64::from(target_short)).max(f64::from(up_h) / f64::from(target_long));
    let (out_up_w, out_up_h) = if scale <= 1.0 {
        (up_w, up_h)
    } else {
        (
            (f64::from(up_w) / scale)
                .round()
                .clamp(1.0, f64::from(up_w.min(target_short))) as u32,
            (f64::from(up_h) / scale)
                .round()
                .clamp(1.0, f64::from(up_h.min(target_long))) as u32,
        )
    };
    if swapped {
        vk::Extent2D {
            width: out_up_h,
            height: out_up_w,
        }
    } else {
        vk::Extent2D {
            width: out_up_w,
            height: out_up_h,
        }
    }
}

fn round_down_even(value: u32) -> u32 {
    value & !1
}

/// Эффективное число усреднённых независимых отсчётов вдоль одной оси (зеркало `denoise_model::preview_resample`).
fn effective_averaging_factor_1d(src_cells: u32, dst_cells: u32) -> f64 {
    if src_cells <= dst_cells || src_cells == 0 || dst_cells == 0 {
        return 1.0;
    }
    let scale = f64::from(src_cells) / f64::from(dst_cells);
    let mut sum_inv_k = 0.0_f64;
    for u in 0..dst_cells {
        let x0 = f64::from(u) * scale;
        let x1 = f64::from(u + 1) * scale;
        let ix_start = (x0.floor() as u32).min(src_cells - 1);
        let ix_end = ((x1.ceil() as u32).max(ix_start + 1)).min(src_cells);
        let mut sum_w = 0.0_f64;
        let mut sum_w_sq = 0.0_f64;
        for ix in ix_start..ix_end {
            let w = f64::from(ix + 1).min(x1) - f64::from(ix).max(x0);
            if w > 0.0 {
                sum_w += w;
                sum_w_sq += w * w;
            }
        }
        if sum_w > 0.0 {
            sum_inv_k += sum_w_sq / (sum_w * sum_w);
        }
    }
    (f64::from(dst_cells) / sum_inv_k).max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use camera_contract::viewfinder_crop::{CropAspect, CropCenter};

    fn area(width: u32, height: u32) -> PixelRect {
        PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        }
    }

    const DISPLAY_1080: vk::Extent2D = vk::Extent2D {
        width: 1080,
        height: 2412,
    };

    #[test]
    fn oneplus11_main_4_3_fits_exact_1080x1440_and_switches_to_1x1_at_zoom_threshold() {
        let valid = area(4096, 3072);
        let policy = PreviewResolutionPolicy::ScreenSize {
            display_logical: DISPLAY_1080,
        };

        let at_1x = PreviewGridPlan::resolve(
            valid,
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(
            at_1x.output_cells,
            vk::Extent2D {
                width: 1440,
                height: 1080
            }
        );
        assert_eq!(
            at_1x.capacity_cells,
            vk::Extent2D {
                width: 1440,
                height: 1080
            }
        );
        assert_eq!(
            at_1x.isp_geometry.output_extent(),
            vk::Extent2D {
                width: 1080,
                height: 1440
            }
        );
        assert!(matches!(at_1x.sampling, PreviewSamplingMode::AreaBox { .. }));
        assert!((at_1x.noise_averaging_factor - 3.45).abs() < 0.08);

        // Промежуточный зум 1.2× — всё ещё AreaBox с той же ёмкостью 1440×1080.
        let at_1_2x = PreviewGridPlan::resolve(
            valid,
            &ViewfinderCrop::centered(CropAspect::SensorNative, ZoomFactor::new(1.2).unwrap()),
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(
            at_1_2x.output_cells,
            vk::Extent2D {
                width: 1440,
                height: 1080
            }
        );
        assert_eq!(at_1_2x.capacity_cells, at_1x.capacity_cells);
        assert!(matches!(at_1_2x.sampling, PreviewSamplingMode::AreaBox { .. }));

        // Зум >= 1.423× (вырезка сенсора ≤ 1080×1440 ячеек) -> честный 1:1 сенсора, ёмкость прежняя!
        for zoom in [1.43_f32, 2.0, 5.0] {
            let zoomed = PreviewGridPlan::resolve(
                valid,
                &ViewfinderCrop {
                    aspect: CropAspect::SensorNative,
                    zoom: ZoomFactor::new(zoom).unwrap(),
                    center: CropCenter::ValidAreaCenter,
                },
                SensorOrientation::Degrees90,
                policy,
            )
            .unwrap();
            assert_eq!(zoomed.sampling, PreviewSamplingMode::Native1x1, "zoom={zoom}");
            assert_eq!(zoomed.noise_averaging_factor, 1.0);
            assert_eq!(zoomed.capacity_cells, at_1x.capacity_cells);
            assert_eq!(
                zoomed.output_cells.width,
                zoomed.source_crop.size.width / 2,
                "zoom={zoom}"
            );
            assert_eq!(
                zoomed.output_cells.height,
                zoomed.source_crop.size.height / 2,
                "zoom={zoom}"
            );
            assert!(zoomed.output_cells.width <= zoomed.capacity_cells.width);
            assert!(zoomed.output_cells.height <= zoomed.capacity_cells.height);
        }
    }

    #[test]
    fn ultrawide_and_front_cameras_and_other_aspects_stay_within_capacity() {
        let policy = PreviewResolutionPolicy::ScreenSize {
            display_logical: DISPLAY_1080,
        };
        // Ширик 4000×3000: 1.0× -> 1440×1080, 1.40× -> Native1x1.
        let uw = area(4000, 3000);
        let uw_1x =
            PreviewGridPlan::resolve(uw, &ViewfinderCrop::FULL_SENSOR, SensorOrientation::Degrees90, policy).unwrap();
        assert_eq!(
            uw_1x.output_cells,
            vk::Extent2D {
                width: 1440,
                height: 1080
            }
        );
        let uw_zoom = PreviewGridPlan::resolve(
            uw,
            &ViewfinderCrop::centered(CropAspect::SensorNative, ZoomFactor::new(1.40).unwrap()),
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(uw_zoom.sampling, PreviewSamplingMode::Native1x1);

        // Фронталка 2304×1728 (ячеек 1152×864 -> upright 864×1152) уже помещается в 1080×2412: всегда 1:1!
        let front = area(2304, 1728);
        let front_1x = PreviewGridPlan::resolve(
            front,
            &ViewfinderCrop::FULL_SENSOR,
            SensorOrientation::Degrees270,
            policy,
        )
        .unwrap();
        assert_eq!(front_1x.sampling, PreviewSamplingMode::Native1x1);
        assert_eq!(
            front_1x.output_cells,
            vk::Extent2D {
                width: 1152,
                height: 864
            }
        );
        assert_eq!(front_1x.noise_averaging_factor, 1.0);

        // 16:9 и 1:1 на основной камере: точные экранные разрешения, переход на 1:1 и неизменная capacity.
        let main_cam = area(4096, 3072);
        let p_16_9 = PreviewGridPlan::resolve(
            main_cam,
            &ViewfinderCrop::centered(CropAspect::SIXTEEN_BY_NINE, ZoomFactor::NONE),
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(
            p_16_9.isp_geometry.output_extent(),
            vk::Extent2D {
                width: 1080,
                height: 1920
            }
        );
        assert!(matches!(p_16_9.sampling, PreviewSamplingMode::AreaBox { .. }));
        let p_16_9_zoom = PreviewGridPlan::resolve(
            main_cam,
            &ViewfinderCrop::centered(CropAspect::SIXTEEN_BY_NINE, ZoomFactor::new(1.1).unwrap()),
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(p_16_9_zoom.sampling, PreviewSamplingMode::Native1x1);

        let p_1_1 = PreviewGridPlan::resolve(
            main_cam,
            &ViewfinderCrop::centered(CropAspect::SQUARE, ZoomFactor::NONE),
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(
            p_1_1.isp_geometry.output_extent(),
            vk::Extent2D {
                width: 1080,
                height: 1080
            }
        );
        assert!(matches!(p_1_1.sampling, PreviewSamplingMode::AreaBox { .. }));
        let p_1_1_zoom = PreviewGridPlan::resolve(
            main_cam,
            &ViewfinderCrop::centered(CropAspect::SQUARE, ZoomFactor::new(1.45).unwrap()),
            SensorOrientation::Degrees90,
            policy,
        )
        .unwrap();
        assert_eq!(p_1_1_zoom.sampling, PreviewSamplingMode::Native1x1);

        // Фронтальная камера 2304×1728 в 16:9 и 1:1 также всегда 1:1.
        let front_16_9 = PreviewGridPlan::resolve(
            front,
            &ViewfinderCrop::centered(CropAspect::SIXTEEN_BY_NINE, ZoomFactor::NONE),
            SensorOrientation::Degrees270,
            policy,
        )
        .unwrap();
        assert_eq!(front_16_9.sampling, PreviewSamplingMode::Native1x1);
        assert_eq!(
            front_16_9.isp_geometry.output_extent(),
            vk::Extent2D {
                width: 648,
                height: 1152
            }
        );
        let front_1_1 = PreviewGridPlan::resolve(
            front,
            &ViewfinderCrop::centered(CropAspect::SQUARE, ZoomFactor::NONE),
            SensorOrientation::Degrees270,
            policy,
        )
        .unwrap();
        assert_eq!(front_1_1.sampling, PreviewSamplingMode::Native1x1);
        assert_eq!(
            front_1_1.isp_geometry.output_extent(),
            vk::Extent2D {
                width: 864,
                height: 864
            }
        );

        for aspect in [CropAspect::SIXTEEN_BY_NINE, CropAspect::SQUARE] {
            let cap = PreviewGridPlan::resolve(
                main_cam,
                &ViewfinderCrop::centered(aspect, ZoomFactor::NONE),
                SensorOrientation::Degrees90,
                policy,
            )
            .unwrap()
            .capacity_cells;
            for zoom in [1.0_f32, 1.05, 1.25, 1.5, 2.5] {
                let p = PreviewGridPlan::resolve(
                    main_cam,
                    &ViewfinderCrop::centered(aspect, ZoomFactor::new(zoom).unwrap()),
                    SensorOrientation::Degrees90,
                    policy,
                )
                .unwrap();
                assert_eq!(p.capacity_cells, cap, "{aspect:?} zoom={zoom}");
                assert!(p.output_cells.width <= cap.width && p.output_cells.height <= cap.height);
            }
        }
    }
}
