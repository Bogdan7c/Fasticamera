//! Построение 2D-сетки варпа [`WarpGrid`] с построчной коррекцией rolling shutter,
//! дисторсией объектива, заделом `VA4` (Center Stage) и обратной проекцией тап-фокуса.
//!
//! # Построчная модель rolling shutter
//! В любой момент `t` реальная ориентация сенсора отличается от виртуального центра кадра на
//! малый поворот `ΔR_rs(y_s) = R_cam(t_center)⁻¹ · R_cam(t_row(y_s))`.
//! Чтобы найти, какой физический пиксель сенсора `(x_s, y_s)` соответствует выходному узлу
//! `(u_out, v_out)` (задающему луч `d_virt` в стабилизированном кадре):
//! 1. Известна ориентировочная строка `y_s` (сначала из предыдущей поправки `R_corr · d_virt`).
//! 2. Поворот сенсора в момент экспозиции этой строки `y_s` переводит луч в оси строки:
//!    `d_sensor = ΔR_rs(y_s)ᵀ · (R_corr · d_virt)`.
//! 3. Проекция `K_sensor` + [`RadialDistortion`] даёт уточнённую координату `(x_s, y_s)`.
//!
//! 3 итерации фиксированной точки сходятся до `< 0.001 px` даже при полном повороте на
//! `90° / 180° / 360°` в режиме `Horizon Lock`, когда строки сенсора лежат поперёк выхода.

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_motion::{BufferPoint, CameraGeometry, FrameTiming};
use video_contract::{DynamicFramingCenter, FramingTrackToggle};

use crate::bounds::SafeUvBounds;
use crate::config::{GridDimensions, RadialDistortion};
use crate::gyro_integrator::GyroStreamIntegrator;
use crate::ois::OisLensState;
use crate::rotation::{UnitQuat, Vec3};
use crate::still_reference::{StillReference, max_shift_px};

/// Число итераций фиксированной точки для точного расчёта строки `y_s` под rolling shutter.
const RS_FIXED_POINT_ITERS: usize = 3;

/// Число полос/промежуточных выборок rolling shutter вдоль высоты сенсора для быстрого LUT по строке.
const RS_TABLE_SAMPLES: usize = 33;

/// Параметры виртуальной выходной камеры и геометрии буфера для генерации [`WarpGrid`].
#[derive(Debug, Clone, Copy)]
pub struct WarpBuildParams<'a> {
    /// Размеры сетки узлов (`cols × rows`).
    pub grid: GridDimensions,
    /// Полезная область сырого буфера камеры.
    pub valid_area: PixelRect,
    /// Целевой размер выходного видеокадра (например, `3840×2160` или `1920×1080`).
    pub output_extent: PixelSize,
    /// Геометрия камеры в пикселях того же буфера.
    pub geometry: &'a CameraGeometry,
    /// Модель радиальной дисторсии объектива.
    pub distortion: RadialDistortion,
    /// Временные параметры считывания строк кадра.
    pub timing: &'a FrameTiming,
    /// Поворот «виртуальная стабилизированная поза → реальная поза центра кадра» в осях камеры.
    pub camera_correction: UnitQuat,
    /// Итоговый кроп (базовый кроп × авто-зум).
    pub total_crop_scale: f64,
    /// Виртуальный центр `VA4` (Center Stage).
    pub framing: DynamicFramingCenter,
    /// Фактически применённый крен горизонта, градусы.
    pub applied_roll_deg: f32,
    /// Фактически применённый страховочный авто-зум (`≥ 1.0`).
    pub applied_auto_zoom: f32,
    /// Был ли угол зажат границей сенсора.
    pub boundary_clamped: bool,
    /// Центр пользовательского цифрового зума в нормированных координатах `valid_area` (`[0.5, 0.5]` без смещения).
    pub user_zoom_center_uv: [f64; 2],
}

/// Готовая 2D-сетка выборки для GPU (`VideoFastIsp`, сессия `07`) и CPU-эталона.
///
/// Координаты [`WarpGrid::sensor_uv`] заданы в нормированной области `[0..1]²` внутри
/// `valid_area` (левый верхний угол `valid_area` = `(0, 0)`, правый нижний = `(1, 1)`).
#[derive(Debug, Clone, PartialEq)]
pub struct WarpGrid {
    cols: usize,
    rows: usize,
    /// Плоский массив `rows * cols` координат `[u_sensor, v_sensor]` в `valid_area`.
    sensor_uv: Vec<[f32; 2]>,
    valid_area: PixelRect,
    output_extent: PixelSize,
    effective_crop_scale: f32,
    applied_roll_deg: f32,
    applied_auto_zoom: f32,
    boundary_clamped: bool,
    /// Отображение «неподвижной камеры» с теми же кропом, автозумом и центром кадрирования.
    still: StillReference,
}

impl WarpGrid {
    /// Тождественная сетка вписанного окна `output_extent` в центр `valid_area` без поворота
    /// и с коэффициентом кропа `1.0` (для `Off` и fallback).
    pub fn identity(
        grid: GridDimensions,
        valid_area: PixelRect,
        output_extent: PixelSize,
        distortion: RadialDistortion,
    ) -> Self {
        let cols = grid.cols.max(2);
        let rows = grid.rows.max(2);
        let base_fit = inscribed_window_half_extents(valid_area.size, output_extent, 1.0, distortion);
        let mut sensor_uv = Vec::with_capacity(cols * rows);
        for iy in 0..rows {
            let v_out = (iy as f64) / ((rows - 1) as f64);
            for ix in 0..cols {
                let u_out = (ix as f64) / ((cols - 1) as f64);
                let u = (0.5 + (u_out - 0.5) * 2.0 * base_fit.0).clamp(0.0, 1.0);
                let v = (0.5 + (v_out - 0.5) * 2.0 * base_fit.1).clamp(0.0, 1.0);
                sensor_uv.push([u as f32, v as f32]);
            }
        }
        Self {
            cols,
            rows,
            sensor_uv,
            valid_area,
            output_extent,
            effective_crop_scale: 1.0,
            applied_roll_deg: 0.0,
            applied_auto_zoom: 1.0,
            boundary_clamped: false,
            // Тождественная сетка сама и есть «неподвижная камера».
            still: StillReference::from_window([0.5, 0.5], [2.0 * base_fit.0, 2.0 * base_fit.1]),
        }
    }

    /// Чистая сетка кадрирования под произвольный прямоугольник `crop_rect` внутри `valid_area`
    /// (для цифрового зума при выключенном стабе и масштабирования фронталки `2304×1728 → 4K`).
    pub fn from_crop_rect(
        grid: GridDimensions,
        valid_area: PixelRect,
        crop_rect: PixelRect,
        output_extent: PixelSize,
        _distortion: RadialDistortion,
    ) -> Self {
        crate::zoom_crop::build_crop_rect_grid(grid, valid_area, crop_rect, output_extent)
    }

    pub(crate) fn from_raw_parts(
        cols: usize,
        rows: usize,
        sensor_uv: Vec<[f32; 2]>,
        valid_area: PixelRect,
        output_extent: PixelSize,
        effective_crop_scale: f32,
        still: StillReference,
    ) -> Self {
        Self {
            cols,
            rows,
            sensor_uv,
            valid_area,
            output_extent,
            effective_crop_scale,
            applied_roll_deg: 0.0,
            applied_auto_zoom: 1.0,
            boundary_clamped: false,
            still,
        }
    }

    /// Число узлов по горизонтали.
    pub const fn cols(&self) -> usize {
        self.cols
    }

    /// Число узлов по вертикали.
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// Узлы сетки `rows × cols` в нормированных координатах `valid_area` `[0..1]`.
    pub fn sensor_uv(&self) -> &[[f32; 2]] {
        &self.sensor_uv
    }

    /// Полезная область сенсора, к которой привязаны UV-координаты.
    pub const fn valid_area(&self) -> PixelRect {
        self.valid_area
    }

    /// Целевой размер выходного видеокадра.
    pub const fn output_extent(&self) -> PixelSize {
        self.output_extent
    }

    /// Суммарный масштаб кропа (режим × авто-зум × VA4).
    pub const fn effective_crop_scale(&self) -> f32 {
        self.effective_crop_scale
    }

    /// Применённая компенсация крена горизонта, градусы.
    pub const fn applied_roll_deg(&self) -> f32 {
        self.applied_roll_deg
    }

    /// Применённый страховочный авто-зум (`≥ 1.0`).
    pub const fn applied_auto_zoom(&self) -> f32 {
        self.applied_auto_zoom
    }

    /// Был ли угол стабилизатора поджат ради удержания границ.
    pub const fn is_boundary_clamped(&self) -> bool {
        self.boundary_clamped
    }

    /// «Неподвижная камера»: осевое аффинное отображение выхода в `uv` источника для этого кадра без
    /// поворотов, rolling shutter и смещения ограничителя (см. [`StillReference`]).
    pub const fn still_reference(&self) -> StillReference {
        self.still
    }

    /// Наибольший сдвиг узла сетки относительно «неподвижной камеры» ([`Self::still_reference`]), пиксели
    /// источника. Для сетки без поворота равен нулю с точностью до округления `f32`.
    pub fn max_shift_from_still_px(&self) -> f64 {
        max_shift_px(&self.sensor_uv, self.cols, self.rows, self.valid_area.size, self.still)
    }

    /// Билинейная выборка UV-координат на сенсоре для произвольной точки выхода `(u_out, v_out) ∈ [0..1]²`
    /// (CPU-эталон для паритета с GPU в сессии `07`).
    pub fn sample_sensor_uv(&self, u_out: f64, v_out: f64) -> [f64; 2] {
        let u = u_out.clamp(0.0, 1.0) * ((self.cols - 1) as f64);
        let v = v_out.clamp(0.0, 1.0) * ((self.rows - 1) as f64);
        let x0 = (u.floor() as usize).min(self.cols - 2);
        let y0 = (v.floor() as usize).min(self.rows - 2);
        let fx = u - (x0 as f64);
        let fy = v - (y0 as f64);

        let p00 = self.sensor_uv[y0 * self.cols + x0];
        let p10 = self.sensor_uv[y0 * self.cols + (x0 + 1)];
        let p01 = self.sensor_uv[(y0 + 1) * self.cols + x0];
        let p11 = self.sensor_uv[(y0 + 1) * self.cols + (x0 + 1)];

        let lerp = |a: f32, b: f32, t: f64| f64::from(a) + t * (f64::from(b) - f64::from(a));
        let top_u = lerp(p00[0], p10[0], fx);
        let bot_u = lerp(p01[0], p11[0], fx);
        let top_v = lerp(p00[1], p10[1], fx);
        let bot_v = lerp(p01[1], p11[1], fx);

        [
            lerp(top_u as f32, bot_u as f32, fy),
            lerp(top_v as f32, bot_v as f32, fy),
        ]
    }

    /// Переводит точку на стабилизированном выходе `(u_out, v_out) ∈ [0..1]²`
    /// в координаты сырого буфера камеры для точного тап-фокуса (`render-loop` / `3A`).
    pub fn map_output_uv_to_buffer_px(&self, u_out: f64, v_out: f64) -> BufferPoint {
        let [su, sv] = self.sample_sensor_uv(u_out, v_out);
        BufferPoint::new(
            f64::from(self.valid_area.left) + su * f64::from(self.valid_area.size.width),
            f64::from(self.valid_area.top) + sv * f64::from(self.valid_area.size.height),
        )
    }

    /// Проверяет, что все вершины сетки строго внутри `[0.0..=1.0]²` и конечны.
    pub fn all_vertices_within_unit_bounds(&self) -> bool {
        self.sensor_uv
            .iter()
            .all(|&[u, v]| u.is_finite() && v.is_finite() && (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v))
    }

    /// Проверяет попадание всех вершин и промежуточных точек периметра в `safe_bounds`.
    pub(crate) fn fits_within(&self, safe: SafeUvBounds) -> bool {
        if !self
            .sensor_uv
            .iter()
            .all(|&[u, v]| safe.contains(f64::from(u), f64::from(v)))
        {
            return false;
        }
        // Дополнительно проверяем середины крайних рёбер от выпуклой/вогнутой дисторсии.
        let steps = (self.cols.max(self.rows) * 2).max(16);
        for i in 0..=steps {
            let t = (i as f64) / (steps as f64);
            for (u, v) in [(t, 0.0), (t, 1.0), (0.0, t), (1.0, t)] {
                let [su, sv] = self.sample_sensor_uv(u, v);
                if !safe.contains(su, sv) {
                    return false;
                }
            }
        }
        true
    }
}

/// Как объектив ведёт себя за время чтения одного кадра (`~14 мс`) — от этого зависит, какая доля
/// поворота корпуса превращается в перекос rolling shutter на картинке.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RollingShutterLensModel {
    /// Линза неподвижна относительно сенсора (оптостаба нет или он выключен): картинка повторяет корпус.
    RigidLens,
    /// Оптостаб активен: по `pitch/yaw` линза гасит часть поворота корпуса, пока у неё есть ход.
    /// Доля берётся из смоделированного положения линзы в центре кадра, а не из константы: линза на
    /// упоре в сторону движения не гасит ничего. Крен (`z`) линза не гасит никогда.
    Stabilized(OisLensState),
}

/// Предвычисленная таблица поворотов rolling shutter вдоль высоты сенсора для одного кадра.
#[derive(Debug, Clone)]
pub struct FrameRollingShutterLut {
    /// Относительный поворот сенсора в момент строки `k` относительно середины кадра (`ΔR_rs(row)`).
    samples: Vec<UnitQuat>,
}

impl FrameRollingShutterLut {
    /// Строит таблицу по показаниям гироскопа на интервале `[строка 0 .. строка rows-1]`.
    pub fn build(integrator: &GyroStreamIntegrator, geometry: &CameraGeometry, timing: &FrameTiming) -> Self {
        Self::build_for_lens(integrator, geometry, timing, RollingShutterLensModel::RigidLens)
    }

    /// Строит таблицу rolling shutter с учётом поведения объектива [`RollingShutterLensModel`].
    ///
    /// Для строки, снятой на `Δt` позже (или раньше) центра кадра, гироскоп даёт поворот корпуса
    /// `Δθ = (Δθx, Δθy, Δθz)` в осях камеры. При активном оптостабе до картинки по `x, y` доходит
    /// [`OisLensState::image_rotation_xy`] — остаток после того, что забрала линза, — а крен `Δθz`
    /// сохраняется целиком.
    pub fn build_for_lens(
        integrator: &GyroStreamIntegrator,
        geometry: &CameraGeometry,
        timing: &FrameTiming,
        lens: RollingShutterLensModel,
    ) -> Self {
        let clock = geometry.clock_offset();
        let center_time = timing.center_mid_exposure_nanos(clock);
        let rows_total = f64::from(timing.rows().max(1));
        let axes = geometry.gyro_axes();
        let mut samples = Vec::with_capacity(RS_TABLE_SAMPLES);
        for i in 0..RS_TABLE_SAMPLES {
            let v_frac = (i as f64) / ((RS_TABLE_SAMPLES - 1) as f64);
            let row = v_frac * rows_total;
            let row_time = timing.row_mid_exposure_nanos(row, clock);
            let body_rotation = integrator.camera_rotation_between(axes, center_time, row_time);
            let image_rotation = match lens {
                RollingShutterLensModel::RigidLens => body_rotation,
                RollingShutterLensModel::Stabilized(lens_state) => {
                    let body = body_rotation.to_rotation_vector();
                    let elapsed_s = (row_time - center_time) / 1e9;
                    let [image_x, image_y] = lens_state.image_rotation_xy([body[0], body[1]], elapsed_s);
                    UnitQuat::from_rotation_vector([image_x, image_y, body[2]])
                }
            };
            samples.push(image_rotation);
        }
        Self { samples }
    }

    /// Возвращает поворот `ΔR_rs` для нормированной координаты `v_sensor ∈ [0..1]` внутри `valid_area`.
    pub fn rotation_at_sensor_v(&self, v_sensor: f64) -> UnitQuat {
        let scaled = v_sensor.clamp(0.0, 1.0) * ((self.samples.len() - 1) as f64);
        let idx = (scaled.floor() as usize).min(self.samples.len() - 2);
        let frac = scaled - (idx as f64);
        self.samples[idx].slerp(self.samples[idx + 1], frac)
    }

    /// Нулевой rolling shutter (для мгновенного затвора или fallback без гироскопа).
    pub fn identity(_rows: u32) -> Self {
        Self {
            samples: vec![UnitQuat::IDENTITY; RS_TABLE_SAMPLES],
        }
    }
}

/// Строит [`WarpGrid`] из заданных параметров кадра и таблицы rolling shutter.
pub fn build_warp_grid(params: &WarpBuildParams<'_>, rs_lut: &FrameRollingShutterLut) -> WarpGrid {
    let cols = params.grid.cols.max(2);
    let rows = params.grid.rows.max(2);
    let va_w = f64::from(params.valid_area.size.width.max(1));
    let va_h = f64::from(params.valid_area.size.height.max(1));
    let va_left = f64::from(params.valid_area.left);
    let va_top = f64::from(params.valid_area.top);

    let f = params.geometry.focal_px();
    let pp = params.geometry.principal_point();

    // Центр проекции в нормированных координатах `valid_area` (оптическая ось по Y для старта rolling shutter).
    let optical_v = (pp.y - va_top) / va_h;

    // Виртуальный кроп: базовый кроп * авто-зум * опциональный zoom Center Stage VA4.
    let va4_zoom = if params.framing.active == FramingTrackToggle::On {
        f64::from(params.framing.zoom.value())
    } else {
        1.0
    };
    let effective_crop = (params.total_crop_scale * va4_zoom).max(1.0);

    // Виртуальное фокусное расстояние увеличивается пропорционально effective_crop.
    let f_virt = f * effective_crop;

    // Полуразмер выходного кадра в плоскости `valid_area` при zoom = 1.0 (вписанный в valid_area),
    // переведённый в пиксели/фокус.
    let out_w = f64::from(params.output_extent.width.max(2));
    let out_h = f64::from(params.output_extent.height.max(2));
    let out_aspect = out_w / out_h;
    let sensor_aspect = va_w / va_h;

    // Размер вписанного 1:1 окна в пикселях сенсора.
    let (inscribed_w_px, inscribed_h_px) = if sensor_aspect >= out_aspect {
        (va_h * out_aspect, va_h)
    } else {
        (va_w, va_w / out_aspect)
    };

    // Смещение оптического центра виртуального кадра под VA4 (Center Stage) или пользовательский зум.
    // Если VA4 выключен и центр зума совпадает с [0.5, 0.5] — q_aim строго UnitQuat::IDENTITY (побитовый паритет).
    let (virt_center_px_x, virt_center_px_y, aim_active) = if params.framing.active == FramingTrackToggle::On {
        let cx = f64::from(params.framing.center_x.value()) * va_w + va_left;
        let cy = f64::from(params.framing.center_y.value()) * va_h + va_top;
        (cx, cy, true)
    } else if (params.user_zoom_center_uv[0] - 0.5).abs() > 1e-6 || (params.user_zoom_center_uv[1] - 0.5).abs() > 1e-6 {
        let cx = params.user_zoom_center_uv[0].clamp(0.0, 1.0) * va_w + va_left;
        let cy = params.user_zoom_center_uv[1].clamp(0.0, 1.0) * va_h + va_top;
        (cx, cy, true)
    } else {
        // Центрируем окно на середине `valid_area`, чтобы вписанный 16:9 был симметричен в 4:3.
        (va_left + 0.5 * va_w, va_top + 0.5 * va_h, false)
    };

    // Сдвиг между выбранным центром окна и оптической осью камеры задаёт направление главного луча.
    let center_offset_x = (virt_center_px_x - pp.x) / f;
    let center_offset_y = (virt_center_px_y - pp.y) / f;
    let (center_ray_x, center_ray_y) = params.distortion.undistort_normalized(center_offset_x, center_offset_y);

    // Поворот направления взгляда для задела VA4 (`DynamicFramingCenter`) или смещённого центра зума:
    // смещает центр окна к цели в координатах сенсора, НЕ вращаясь по кругу при 360° крене.
    let q_aim = if aim_active {
        let len = (center_ray_x * center_ray_x + center_ray_y * center_ray_y + 1.0).sqrt();
        let target = [center_ray_x / len, center_ray_y / len, 1.0 / len];
        let dot = target[2].clamp(-1.0, 1.0);
        if dot < 1.0 - 1e-12 {
            UnitQuat::from_axis_angle([-target[1], target[0], 0.0], dot.acos())
        } else {
            UnitQuat::IDENTITY
        }
    } else {
        UnitQuat::IDENTITY
    };

    // Базовые полуразмеры неискажённого луча на выходе при 1:1.
    let half_w_norm = (0.5 * inscribed_w_px) / f_virt;
    let half_h_norm = (0.5 * inscribed_h_px) / f_virt;

    let mut sensor_uv = Vec::with_capacity(cols * rows);
    for iy in 0..rows {
        let v_out = (iy as f64) / ((rows - 1) as f64);
        let y_local = (v_out - 0.5) * 2.0 * half_h_norm;
        for ix in 0..cols {
            let u_out = (ix as f64) / ((cols - 1) as f64);
            let x_local = (u_out - 0.5) * 2.0 * half_w_norm;

            // Луч в выровненном окне, затем поворот стабилизатора/горизонта и смещение к цели VA4.
            let d_local: Vec3 = [x_local, y_local, 1.0];
            let d_rot = params.camera_correction.rotate_vec(d_local);
            let d_center = q_aim.rotate_vec(d_rot);

            // Итеративное уточнение строки сенсора `v_sensor` для rolling shutter.
            let mut v_est = (optical_v + (d_center[1] / d_center[2].max(1e-4)) * (f / va_h)).clamp(0.0, 1.0);
            let mut u_final = 0.5;
            let mut v_final = v_est;

            for _ in 0..RS_FIXED_POINT_ITERS {
                let delta_rs = rs_lut.rotation_at_sensor_v(v_est);
                // Точка в момент строки t(v_est): камера за (t_row - t_center) повернулась на delta_rs,
                // поэтому луч в осях кадра в момент t_row равен delta_rs⁻¹ · d_center.
                let d_row = delta_rs.inverse().rotate_vec(d_center);
                let z = d_row[2].max(1e-4);
                let xn = d_row[0] / z;
                let yn = d_row[1] / z;
                let (xd, yd) = params.distortion.distort_normalized(xn, yn);
                let px = pp.x + f * xd;
                let py = pp.y + f * yd;
                u_final = (px - va_left) / va_w;
                v_final = (py - va_top) / va_h;
                v_est = v_final.clamp(0.0, 1.0);
            }

            sensor_uv.push([u_final as f32, v_final as f32]);
        }
    }

    // «Неподвижная камера»: те же формулы, что выше, при нулевом повороте. Центр окна — оптическая ось
    // (`pp`) либо центр `VA4`/зума пользователя; размер окна — вписанное окно, делённое на итоговый кроп.
    let still_center_uv = if aim_active {
        [(virt_center_px_x - va_left) / va_w, (virt_center_px_y - va_top) / va_h]
    } else {
        [(pp.x - va_left) / va_w, (pp.y - va_top) / va_h]
    };
    let still_window_uv = [
        inscribed_w_px / (effective_crop * va_w),
        inscribed_h_px / (effective_crop * va_h),
    ];

    WarpGrid {
        cols,
        rows,
        sensor_uv,
        valid_area: params.valid_area,
        output_extent: params.output_extent,
        effective_crop_scale: effective_crop as f32,
        applied_roll_deg: params.applied_roll_deg,
        applied_auto_zoom: params.applied_auto_zoom,
        boundary_clamped: params.boundary_clamped,
        still: StillReference::from_window(still_center_uv, still_window_uv),
    }
}

/// Полуразмеры вписанного окна в нормированных UV-координатах `valid_area`.
fn inscribed_window_half_extents(
    valid_size: PixelSize,
    output_extent: PixelSize,
    crop_scale: f64,
    _distortion: RadialDistortion,
) -> (f64, f64) {
    let va_w = f64::from(valid_size.width.max(1));
    let va_h = f64::from(valid_size.height.max(1));
    let out_aspect = f64::from(output_extent.width.max(2)) / f64::from(output_extent.height.max(2));
    let sensor_aspect = va_w / va_h;
    let (w, h) = if sensor_aspect >= out_aspect {
        ((va_h * out_aspect) / va_w, 1.0)
    } else {
        (1.0, (va_w / out_aspect) / va_h)
    };
    let inv = 0.5 / crop_scale.max(1.0);
    (w * inv, h * inv)
}

#[cfg(test)]
mod tests {
    use camera_contract::capture_result::SensorTimestamp;
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::ids::LensFacing;
    use camera_motion::{
        BufferPoint, CameraGeometrySpec, ClockOffset, FrameTimingParts, GyroAxes, OpticalStabilization,
    };
    use std::time::Duration;

    use super::*;

    #[test]
    fn identity_grid_inscribes_16_9_inside_4_3_and_stays_in_unit_bounds() {
        let valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        };
        let out_4k = PixelSize::new(3840, 2160);
        let grid = WarpGrid::identity(GridDimensions::default(), valid, out_4k, RadialDistortion::None);
        assert!(grid.all_vertices_within_unit_bounds());
        let top_left = grid.sample_sensor_uv(0.0, 0.0);
        let bot_right = grid.sample_sensor_uv(1.0, 1.0);
        assert!(top_left[0].abs() < 1e-6);
        assert!((bot_right[0] - 1.0).abs() < 1e-6);
        // 4096 * 9 / 16 = 2304; 2304 / 3072 = 0.75 -> отступы 0.125 сверху и снизу.
        assert!((top_left[1] - 0.125).abs() < 1e-5);
        assert!((bot_right[1] - 0.875).abs() < 1e-5);
    }

    #[test]
    fn tap_focus_inverse_maps_center_and_framing_offset_accurately() {
        let valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        };
        let out_1080 = PixelSize::new(1920, 1080);
        let geom = CameraGeometry::new(CameraGeometrySpec {
            focal_px: 2865.85,
            principal_point: BufferPoint::new(2048.0, 1536.0),
            gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
            stabilization: OpticalStabilization::Absent,
            clock_offset: ClockOffset::from_nanos(3_000_000),
        })
        .expect("geom");
        let timing = FrameTiming::new(FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(100_000_000),
            exposure: Duration::from_millis(8),
            readout_skew: Duration::from_millis(16),
            rows: 3072,
        })
        .expect("timing");

        let lut = FrameRollingShutterLut::identity(3072);
        let grid = build_warp_grid(
            &WarpBuildParams {
                grid: GridDimensions::default(),
                valid_area: valid,
                output_extent: out_1080,
                geometry: &geom,
                distortion: RadialDistortion::None,
                timing: &timing,
                camera_correction: UnitQuat::IDENTITY,
                total_crop_scale: 1.0,
                framing: DynamicFramingCenter::default(),
                applied_roll_deg: 0.0,
                applied_auto_zoom: 1.0,
                boundary_clamped: false,
                user_zoom_center_uv: [0.5, 0.5],
            },
            &lut,
        );
        let center_px = grid.map_output_uv_to_buffer_px(0.5, 0.5);
        assert!((center_px.x - 2048.0).abs() < 0.5);
        assert!((center_px.y - 1536.0).abs() < 0.5);
    }

    #[test]
    fn rolling_shutter_share_follows_modeled_lens_state_and_preserves_roll() {
        use shell_contract::clock::BoottimeNanos;
        use shell_contract::motion::{AngularVelocity, GyroSample};

        let geom = CameraGeometry::new(CameraGeometrySpec {
            focal_px: 2865.85,
            principal_point: BufferPoint::new(2048.0, 1536.0),
            gyro_axes: GyroAxes::derived(SensorOrientation::Degrees0, LensFacing::Back),
            stabilization: OpticalStabilization::ActiveUnreported,
            clock_offset: ClockOffset::ZERO,
        })
        .expect("geom");
        let timing = FrameTiming::new(FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(10_000_000),
            exposure: Duration::from_millis(8),
            readout_skew: Duration::from_millis(14),
            rows: 3072,
        })
        .expect("timing");

        // Корпус равномерно вращается на 1 рад/с по всем трём осям устройства.
        let mut integrator = GyroStreamIntegrator::default();
        let samples: Vec<GyroSample> = (0..20)
            .map(|i| GyroSample {
                time: BoottimeNanos::from_nanos(i * 2_500_000),
                velocity: AngularVelocity {
                    x_rad_per_s: 1.0,
                    y_rad_per_s: 1.0,
                    z_rad_per_s: -1.0,
                },
            })
            .collect();
        integrator.ingest_samples(&samples);

        let last_row = |lens| {
            FrameRollingShutterLut::build_for_lens(&integrator, &geom, &timing, lens)
                .rotation_at_sensor_v(1.0)
                .to_rotation_vector()
        };
        let rigid = last_row(RollingShutterLensModel::RigidLens);
        assert!(
            rigid[0].abs() > 0.005 && rigid[1].abs() > 0.005,
            "за 7 мс корпус повернулся: {rigid:?}"
        );

        // Линза в центре: по pitch/yaw до картинки доходит ~7 %, крен — целиком.
        let centered = last_row(RollingShutterLensModel::Stabilized(OisLensState::CENTERED));
        for axis in 0..2 {
            let share = centered[axis] / rigid[axis];
            assert!(
                (share - 0.07).abs() < 0.02,
                "ось {axis}: линза в центре пропускает {share:.3}"
            );
        }
        assert!((centered[2] - rigid[2]).abs() < 1e-6);

        // Линза на упоре в сторону движения по каждой оси: гасить нечем, доходит почти всё. Со старой
        // константой 0.07 таблица утверждала бы, что 93 % по-прежнему погашено.
        let stroke = 0.0115;
        let against_stop = OisLensState::from_offset_rad([stroke * rigid[0].signum(), stroke * rigid[1].signum()]);
        let saturated = last_row(RollingShutterLensModel::Stabilized(against_stop));
        for axis in 0..2 {
            let share = saturated[axis] / rigid[axis];
            assert!(share > 0.95, "ось {axis}: линза на упоре пропускает {share:.3}");
        }
        assert!((saturated[2] - rigid[2]).abs() < 1e-6);

        // Линза на упоре с противоположной стороны: ход в сторону движения есть, дрожь снова гасится.
        let free_side = OisLensState::from_offset_rad([-stroke * rigid[0].signum(), -stroke * rigid[1].signum()]);
        let relieved = last_row(RollingShutterLensModel::Stabilized(free_side));
        for axis in 0..2 {
            let share = relieved[axis] / rigid[axis];
            assert!(
                share < 0.2,
                "ось {axis}: при свободном ходе линза гасит дрожь, доходит {share:.3}"
            );
        }
    }
}
