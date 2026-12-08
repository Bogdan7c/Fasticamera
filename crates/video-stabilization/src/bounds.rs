//! Геометрия границ сенсора и жёсткий инвариант «0 чёрных пикселей» (`ContainInSensorBounds`).
//!
//! Отвечает за:
//! * расчёт максимального геометрического угла `4K Horizon Leveling` для вписанного `16:9`
//!   внутри `4:3@60` (`4096×3072`) или `16:9`;
//! * проверку всех узлов и периметра `WarpGrid` на попадание в безопасный прямоугольник
//!   внутри `valid_area` сенсора (с учётом `safety_margin_px` под ядро 5×5 HA);
//! * политику решения `A2`: фиксированный базовый кроп + редкий мягкий авто-зум до ~`1.08×`
//!   у самой границы (с плавным возвратом к `1.0×`), и при дальнейшем выходе — поджим `VA4`
//!   и мягкое ослабление угла коррекции `slerp` до строгого попадания всех вершин внутрь сенсора.

use camera_contract::geometry::{PixelRect, PixelSize};
use video_contract::{DynamicFramingCenter, FramingTrackToggle};

use crate::config::AutoZoomPolicy;
use crate::rotation::UnitQuat;

/// Внутренняя безопасная рамка в нормализованных координатах `valid_area` `[0..1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeUvBounds {
    /// Левая граница допустимого UV.
    pub u_min: f64,
    /// Правая граница допустимого UV.
    pub u_max: f64,
    /// Верхняя граница допустимого UV.
    pub v_min: f64,
    /// Нижняя граница допустимого UV.
    pub v_max: f64,
}

impl SafeUvBounds {
    /// Строит безопасный прямоугольник с отступом `margin_px` от краёв полезной области.
    pub fn from_valid_area(valid_area: PixelRect, margin_px: f64) -> Self {
        Self::from_valid_and_active_rect(valid_area, valid_area, margin_px)
    }

    /// Строит безопасную рамку внутри пересечения `valid_area` и фактически очищенной мозаики
    /// `active_rect` (например, `4096×2736` внутри `4096×3072` при 4K с полями `stab_margin_cells`).
    pub fn from_valid_and_active_rect(valid_area: PixelRect, active_rect: PixelRect, margin_px: f64) -> Self {
        let w = f64::from(valid_area.size.width.max(1));
        let h = f64::from(valid_area.size.height.max(1));
        let v_right = valid_area.left.saturating_add(valid_area.size.width);
        let v_bottom = valid_area.top.saturating_add(valid_area.size.height);
        let a_right = active_rect.left.saturating_add(active_rect.size.width);
        let a_bottom = active_rect.top.saturating_add(active_rect.size.height);

        let left = active_rect.left.max(valid_area.left);
        let top = active_rect.top.max(valid_area.top);
        let right = a_right.min(v_right);
        let bottom = a_bottom.min(v_bottom);

        let (u0, u1) = if right > left {
            (
                f64::from(left - valid_area.left) / w,
                f64::from(right - valid_area.left) / w,
            )
        } else {
            (0.0, 1.0)
        };
        let (v0, v1) = if bottom > top {
            (
                f64::from(top - valid_area.top) / h,
                f64::from(bottom - valid_area.top) / h,
            )
        } else {
            (0.0, 1.0)
        };

        let half_u = 0.5 * (u1 - u0);
        let half_v = 0.5 * (v1 - v0);
        let u_pad = (margin_px / w).clamp(0.0, half_u * 0.45);
        let v_pad = (margin_px / h).clamp(0.0, half_v * 0.45);
        Self {
            u_min: u0 + u_pad,
            u_max: u1 - u_pad,
            v_min: v0 + v_pad,
            v_max: v1 - v_pad,
        }
    }

    /// Проверяет попадание одной точки `(u, v)` в безопасную рамку.
    pub fn contains(&self, u: f64, v: f64) -> bool {
        u.is_finite() && v.is_finite() && u >= self.u_min && u <= self.u_max && v >= self.v_min && v <= self.v_max
    }
}

/// Вычисляет максимальный коэффициент кропа без апскейла выходного окна `output_size`
/// внутри области сенсора `valid_size`.
///
/// Если `valid_size` меньше `output_size` хотя бы по одной стороне, возвращает значение `< 1.0`.
pub fn max_no_upscale_crop_scale(valid_size: PixelSize, output_size: PixelSize) -> f64 {
    let sw = f64::from(valid_size.width);
    let sh = f64::from(valid_size.height);
    let ow = f64::from(output_size.width.max(1));
    let oh = f64::from(output_size.height.max(1));
    let aspect = ow / oh;
    let inscribed_w = sw.min(sh * aspect);
    inscribed_w / ow
}

/// Вычисляет максимальный угол крена `max_roll_rad ∈ [0, π/4]`, при котором прямоугольник
/// с целевым соотношением сторон `output_size` (масштабированный в `1 / crop_scale` от вписанного)
/// целиком помещается внутри области сенсора `valid_size` с запасом `margin_px`.
pub fn max_inscribed_roll_angle_rad(
    valid_size: PixelSize,
    output_size: PixelSize,
    crop_scale: f64,
    margin_px: f64,
) -> f64 {
    let sw = (f64::from(valid_size.width) - 2.0 * margin_px).max(2.0);
    let sh = (f64::from(valid_size.height) - 2.0 * margin_px).max(2.0);
    let out_w = f64::from(output_size.width.max(2));
    let out_h = f64::from(output_size.height.max(2));
    let aspect = out_w / out_h;

    // Ширина и высота выходного прямоугольника при `crop_scale` в пространстве сенсора.
    let fit_w = sw.min(sh * aspect);
    let rw = fit_w / crop_scale.max(1.0);
    let rh = rw / aspect;

    // Для вписанного прямоугольника rw×rh при угле θ должны выполняться:
    //   rw·cosθ + rh·sinθ <= sw
    //   rw·sinθ + rh·cosθ <= sh
    let fits = |theta: f64| -> bool {
        let c = theta.cos();
        let s = theta.sin();
        (rw * c + rh * s) <= sw + 1e-6 && (rw * s + rh * c) <= sh + 1e-6
    };

    if !fits(0.0) {
        return 0.0;
    }
    let mut lo = 0.0_f64;
    let mut hi = std::f64::consts::FRAC_PI_2;
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Минимальный базовый кроп для полного `360° Horizon Lock` в `1080p`/`720p`:
/// диагональ выходного окна должна помещаться в круг, вписанный в `valid_size` с запасом `margin_px`,
/// умноженный на `extra_margin` под гашение поступательной тряски.
pub fn full_360_lock_base_crop(
    valid_size: PixelSize,
    output_size: PixelSize,
    extra_margin: f64,
    margin_px: f64,
) -> f64 {
    let safe_w = (f64::from(valid_size.width) - 2.0 * margin_px).max(2.0);
    let safe_h = (f64::from(valid_size.height) - 2.0 * margin_px).max(2.0);
    let out_w = f64::from(output_size.width.max(2));
    let out_h = f64::from(output_size.height.max(2));
    let out_aspect = out_w / out_h;

    let inscribed_w = safe_w.min(safe_h * out_aspect);
    let inscribed_h = inscribed_w / out_aspect;
    let circle_crop = inscribed_w.hypot(inscribed_h) / safe_w.min(safe_h);
    circle_crop.max(1.0) * extra_margin.max(1.0)
}

/// Состояние плавного страховочного авто-зума (`A2`) между кадрами.
#[derive(Debug, Clone)]
pub struct AutoZoomState {
    current_zoom: f64,
    last_time_ns: Option<i64>,
}

impl Default for AutoZoomState {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoZoomState {
    /// Создаёт состояние с единичным доп. зумом `1.0`.
    pub fn new() -> Self {
        Self {
            current_zoom: 1.0,
            last_time_ns: None,
        }
    }

    /// Сбрасывает накопленный авто-зум в `1.0`.
    pub fn reset(&mut self) {
        self.current_zoom = 1.0;
        self.last_time_ns = None;
    }

    /// Текущее значение множителя авто-зума (`≥ 1.0`).
    pub const fn current_zoom(&self) -> f64 {
        self.current_zoom
    }

    /// Плавный спад зума к `1.0` за время шага (без резких «дыханий»), возвращая минимальный
    /// пол для текущего кадра.
    pub fn advance_floor(&mut self, frame_time_ns: i64, policy: AutoZoomPolicy) -> f64 {
        let dt_s = self
            .last_time_ns
            .map(|prev| ((frame_time_ns - prev) as f64 / 1e9).clamp(0.0, 0.25))
            .unwrap_or(1.0 / 60.0);
        self.last_time_ns = Some(frame_time_ns);

        match policy {
            AutoZoomPolicy::Disabled => {
                self.current_zoom = 1.0;
                1.0
            }
            AutoZoomPolicy::Enabled {
                max_zoom,
                release_tau_s,
            } => {
                let decay = (-dt_s / release_tau_s.max(0.05)).exp();
                self.current_zoom = (1.0 + (self.current_zoom - 1.0) * decay).clamp(1.0, max_zoom);
                self.current_zoom
            }
        }
    }

    /// Фиксирует фактически потребовавшийся на этом кадре авто-зум (мгновенная атака от удара).
    pub fn record_applied_zoom(&mut self, applied: f64, policy: AutoZoomPolicy) {
        match policy {
            AutoZoomPolicy::Disabled => self.current_zoom = 1.0,
            AutoZoomPolicy::Enabled { max_zoom, .. } => {
                self.current_zoom = applied.clamp(1.0, max_zoom);
            }
        }
    }
}

/// Итог подгонки параметров кадра в границы сенсора [`ContainInSensorBounds`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundedWarpParams {
    /// Окончательная поправка камеры `R_corr` после возможного зажима по границе.
    pub camera_correction: UnitQuat,
    /// Эффективный виртуальный центр `VA4` (может быть поджат к центру при нехватке запаса).
    pub framing: DynamicFramingCenter,
    /// Фактический множитель авто-зума (`1.0`, если не требовался).
    pub applied_auto_zoom: f64,
    /// Пришлось ли ограничить угол коррекции или центр ради 0 чёрных пикселей.
    pub boundary_clamped: bool,
}

/// Универсальный ограничитель `ContainInSensorBounds`: проверяет произвольную функцию
/// построения вершин сетки `try_eval(correction, framing, auto_zoom) -> bool` (true = все
/// вершины и периметр строго внутри безопасной рамки) и гарантирует `0` чёрных пикселей.
pub fn contain_in_sensor_bounds<F>(
    desired_correction: UnitQuat,
    desired_framing: DynamicFramingCenter,
    frame_time_ns: i64,
    policy: AutoZoomPolicy,
    auto_zoom_state: &mut AutoZoomState,
    mut fits_in_bounds: F,
) -> BoundedWarpParams
where
    F: FnMut(UnitQuat, DynamicFramingCenter, f64) -> bool,
{
    let zoom_floor = auto_zoom_state.advance_floor(frame_time_ns, policy);

    // 1. Быстрая проверка при текущем поле (в 99 % обычных кадров срабатывает с первого шага).
    if fits_in_bounds(desired_correction, desired_framing, zoom_floor) {
        auto_zoom_state.record_applied_zoom(zoom_floor, policy);
        return BoundedWarpParams {
            camera_correction: desired_correction,
            framing: desired_framing,
            applied_auto_zoom: zoom_floor,
            boundary_clamped: false,
        };
    }

    // 2. Если включён страховочный авто-зум (`A2`): ищем минимальный доп. зум в [zoom_floor..=max_zoom].
    let mut best_zoom = zoom_floor;
    if let AutoZoomPolicy::Enabled { max_zoom, .. } = policy {
        if max_zoom > zoom_floor + 1e-5 && fits_in_bounds(desired_correction, desired_framing, max_zoom) {
            let mut lo = zoom_floor;
            let mut hi = max_zoom;
            for _ in 0..14 {
                let mid = 0.5 * (lo + hi);
                if fits_in_bounds(desired_correction, desired_framing, mid) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            auto_zoom_state.record_applied_zoom(hi, policy);
            return BoundedWarpParams {
                camera_correction: desired_correction,
                framing: desired_framing,
                applied_auto_zoom: hi,
                boundary_clamped: false,
            };
        }
        best_zoom = max_zoom;
    }

    // 3. Если даже на пределе авто-зума угол вылезает — сперва мягко подтягиваем VA4-смещение
    //    к центру (0.5, 0.5), сохраняя поворот, чтобы отдать максимум хода стабилизации.
    let mut active_framing = desired_framing;
    if desired_framing.active == FramingTrackToggle::On {
        let centered = DynamicFramingCenter {
            active: FramingTrackToggle::On,
            center_x: video_contract::NormalizedCoord::CENTER,
            center_y: video_contract::NormalizedCoord::CENTER,
            zoom: desired_framing.zoom,
        };
        if fits_in_bounds(desired_correction, centered, best_zoom) {
            let mut lo = 0.0_f64;
            let mut hi = 1.0_f64;
            for _ in 0..14 {
                let mid = 0.5 * (lo + hi);
                let probe = lerp_framing(desired_framing, centered, mid);
                if fits_in_bounds(desired_correction, probe, best_zoom) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            active_framing = lerp_framing(desired_framing, centered, hi);
            auto_zoom_state.record_applied_zoom(best_zoom, policy);
            return BoundedWarpParams {
                camera_correction: desired_correction,
                framing: active_framing,
                applied_auto_zoom: best_zoom,
                boundary_clamped: true,
            };
        }
        active_framing = centered;
    }

    // 4. Последний рубеж — бинарный поиск максимально допустимой доли коррекции α ∈ [0, 1]
    //    (`slerp(IDENTITY, desired_correction, α)`), гарантирующий 0 чёрных пикселей.
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    for _ in 0..18 {
        let mid = 0.5 * (lo + hi);
        let candidate = UnitQuat::IDENTITY.slerp(desired_correction, mid);
        if fits_in_bounds(candidate, active_framing, best_zoom) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let safe_corr = UnitQuat::IDENTITY.slerp(desired_correction, lo);
    auto_zoom_state.record_applied_zoom(best_zoom, policy);
    BoundedWarpParams {
        camera_correction: safe_corr,
        framing: active_framing,
        applied_auto_zoom: best_zoom,
        boundary_clamped: true,
    }
}

fn lerp_framing(a: DynamicFramingCenter, b: DynamicFramingCenter, t: f64) -> DynamicFramingCenter {
    let clamp_coord = |v: f64| {
        video_contract::NormalizedCoord::try_new(v.clamp(0.0, 1.0) as f32)
            .unwrap_or(video_contract::NormalizedCoord::CENTER)
    };
    let cx = f64::from(a.center_x.value()) + t * (f64::from(b.center_x.value()) - f64::from(a.center_x.value()));
    let cy = f64::from(a.center_y.value()) + t * (f64::from(b.center_y.value()) - f64::from(a.center_y.value()));
    DynamicFramingCenter {
        active: a.active,
        center_x: clamp_coord(cx),
        center_y: clamp_coord(cy),
        zoom: a.zoom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inscribed_4k_inside_4_3_allows_30_plus_degrees_roll() {
        let sensor = PixelSize::new(4096, 3072);
        let out_4k = PixelSize::new(3840, 2160);
        // При базовом кропе 1.32 вписанный 16:9 в 4:3 (4096×3072) допускает крен > 30°
        // (`3352·cosθ + 1885·sinθ ≤ 4092` и `3352·sinθ + 1885·cosθ ≤ 3068`).
        let max_deg = max_inscribed_roll_angle_rad(sensor, out_4k, 1.32, 2.0).to_degrees();
        assert!(
            (30.0..=55.0).contains(&max_deg),
            "ожидали допустимый крен ±30..55°, получили {max_deg:.2}°"
        );
    }

    #[test]
    fn auto_zoom_activates_near_limit_and_relaxes_smoothly() {
        let policy = AutoZoomPolicy::Enabled {
            max_zoom: 1.08,
            release_tau_s: 0.5,
        };
        let mut state = AutoZoomState::new();
        let desired = UnitQuat::from_axis_angle([0.0, 1.0, 0.0], 0.12);

        // Модель границы: без зума вылезает, с зумом >= 1.05 влезает.
        let res = contain_in_sensor_bounds(
            desired,
            DynamicFramingCenter::default(),
            0,
            policy,
            &mut state,
            |corr, _, zoom| {
                let ang = corr.angular_distance(UnitQuat::IDENTITY);
                ang <= 0.10 || zoom >= 1.05
            },
        );
        assert!(!res.boundary_clamped);
        assert!(res.applied_auto_zoom >= 1.05 && res.applied_auto_zoom <= 1.051);

        // Через 1 с спокойной съёмки зум плавно опускается к 1.0.
        let relaxed = contain_in_sensor_bounds(
            UnitQuat::IDENTITY,
            DynamicFramingCenter::default(),
            1_000_000_000,
            policy,
            &mut state,
            |_, _, _| true,
        );
        // advance_floor ограничивает шаг dt_s <= 0.25 c на вызов — прокрутим несколько кадров.
        let _ = relaxed;
        for step in 1..=60 {
            contain_in_sensor_bounds(
                UnitQuat::IDENTITY,
                DynamicFramingCenter::default(),
                1_000_000_000 + step * 16_666_667,
                policy,
                &mut state,
                |_, _, _| true,
            );
        }
        assert!(
            state.current_zoom() < 1.015,
            "зум должен отпустить: {}",
            state.current_zoom()
        );
    }

    #[test]
    fn active_rect_bounds_restricts_vertical_uv_to_cleaned_strip() {
        let valid = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(4096, 3072),
        };
        let active_strip = PixelRect {
            left: 0,
            top: 168,
            size: PixelSize::new(4096, 2736),
        };
        let bounds = SafeUvBounds::from_valid_and_active_rect(valid, active_strip, 2.0);
        assert!((bounds.u_min - 2.0 / 4096.0).abs() < 1e-6);
        assert!((bounds.u_max - 4094.0 / 4096.0).abs() < 1e-6);
        assert!((bounds.v_min - 170.0 / 3072.0).abs() < 1e-6);
        assert!((bounds.v_max - 2902.0 / 3072.0).abs() < 1e-6);
    }
}
