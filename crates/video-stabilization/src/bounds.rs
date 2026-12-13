//! Геометрия границ сенсора для инварианта «0 чёрных пикселей».
//!
//! Отвечает за:
//! * расчёт максимального геометрического угла `4K Horizon Leveling` для вписанного `16:9`
//!   внутри `4:3@60` (`4096×3072`) или `16:9`;
//! * безопасный прямоугольник внутри `valid_area` сенсора (с учётом `safety_margin_px` под ядро 5×5 HA),
//!   в который обязаны попасть все узлы и периметр `WarpGrid`;
//! * состояние страховочного авто-зума `A2`: редкий мягкий подзум до ~`1.08×` у самой границы с плавным
//!   возвратом к `1.0×`.
//!
//! Само отступление поправки кадра от желаемой (авто-зум → поджим `VA4` → сдвиг → крен) ведёт
//! [`crate::bounds_limiter::BoundsLimiter`].

use crate::config::AutoZoomPolicy;
use camera_contract::geometry::{PixelRect, PixelSize};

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

/// Долгая память авто-зума (см. [`crate::StabilizerLongMemory`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoZoomMemory {
    /// Текущий множитель авто-зума (`≥ 1.0`).
    pub current_zoom: f64,
    /// Момент прошлого кадра, нс: от него считается шаг плавного спада.
    pub last_time_ns: Option<i64>,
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

    /// Снимок долгой памяти авто-зума.
    #[must_use]
    pub const fn memory(&self) -> AutoZoomMemory {
        AutoZoomMemory {
            current_zoom: self.current_zoom,
            last_time_ns: self.last_time_ns,
        }
    }

    /// Возвращает авто-зум к снимку долгой памяти (только для повтора на ПК).
    #[cfg(feature = "replay")]
    pub fn restore_memory(&mut self, memory: AutoZoomMemory) {
        self.current_zoom = memory.current_zoom;
        self.last_time_ns = memory.last_time_ns;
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
