//! Покадровые правила стабилизатора: какой горизонт и какой кроп действуют для кадра, какая область
//! сенсора доступна для выборки, как учитывать оптостаб и какой запас страховочного авто-зума разрешён.

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_motion::{CameraGeometry, OpticalStabilization};
use video_contract::{HorizonBehavior, StabilizationMode};

use super::VideoStabilizer;
use crate::bounds::{full_360_lock_base_crop, max_inscribed_roll_angle_rad, max_no_upscale_crop_scale};
use crate::config::{AutoZoomPolicy, HorizonLevelingCropPolicy, OisCompensationMode};

/// Минимальный полезный угол выравнивания горизонта (`5°`), ниже которого режим `Leveling`
/// при политике `NoUpscale` не включается (например, на полном сенсоре `16:9` для `4K`).
const MIN_USEFUL_LEVELING_ROLL_DEG: f64 = 5.0;

impl VideoStabilizer {
    pub(super) fn resolve_horizon_crop_for_frame(
        &self,
        raw_horizon: HorizonBehavior,
        valid_size: PixelSize,
        output_extent: PixelSize,
    ) -> (HorizonBehavior, f64, Option<f64>) {
        match raw_horizon {
            HorizonBehavior::Full360Lock => (
                HorizonBehavior::Full360Lock,
                full_360_lock_base_crop(
                    valid_size,
                    output_extent,
                    self.config.base_crop_scale(),
                    self.config.safety_margin_px(),
                ),
                None,
            ),
            HorizonBehavior::Disabled => (HorizonBehavior::Disabled, self.config.base_crop_scale(), None),
            HorizonBehavior::Leveling => match self.config.horizon_leveling_crop_policy() {
                HorizonLevelingCropPolicy::FixedScale => {
                    (HorizonBehavior::Leveling, self.config.base_crop_scale(), None)
                }
                HorizonLevelingCropPolicy::NoUpscale => {
                    let max_no_upscale = max_no_upscale_crop_scale(valid_size, output_extent);
                    if max_no_upscale <= 1.0 + 1e-4 {
                        // Сенсор не даёт 1:1 запаса (полный сенсор 16:9 или меньше выхода): Horizon отключается.
                        return (HorizonBehavior::Disabled, 1.0, Some(1.0));
                    }
                    let capped_base = self.config.base_crop_scale().min(max_no_upscale).max(1.0);
                    let max_roll_deg = max_inscribed_roll_angle_rad(
                        valid_size,
                        output_extent,
                        capped_base,
                        self.config.safety_margin_px(),
                    )
                    .to_degrees();
                    if max_roll_deg < MIN_USEFUL_LEVELING_ROLL_DEG {
                        // Напр., 4096×2304 (16:9) для 4K (3840×2160): крен ~2°, режим горизонта отключается.
                        return (HorizonBehavior::Disabled, capped_base, Some(max_no_upscale));
                    }
                    (HorizonBehavior::Leveling, capped_base, Some(max_no_upscale))
                }
            },
        }
    }

    pub(super) fn effective_horizon_behavior(&self) -> HorizonBehavior {
        match self.config.settings().mode {
            StabilizationMode::Horizon => self.config.horizon_behavior(),
            StabilizationMode::Off | StabilizationMode::Standard | StabilizationMode::Action => {
                HorizonBehavior::Disabled
            }
        }
    }

    pub(super) fn effective_bounds_rect(&self, valid_area: PixelRect) -> PixelRect {
        let Some(active) = self.active_source_rect else {
            return valid_area;
        };
        let v_right = valid_area.left.saturating_add(valid_area.size.width);
        let v_bottom = valid_area.top.saturating_add(valid_area.size.height);
        let a_right = active.left.saturating_add(active.size.width);
        let a_bottom = active.top.saturating_add(active.size.height);
        let left = active.left.max(valid_area.left);
        let top = active.top.max(valid_area.top);
        let right = a_right.min(v_right);
        let bottom = a_bottom.min(v_bottom);
        if right <= left || bottom <= top {
            return valid_area;
        }
        PixelRect {
            left,
            top,
            size: PixelSize::new(right - left, bottom - top),
        }
    }

    /// Политика страховочного авто-зума для кадра: общий предел из конфигурации, дополнительно
    /// ограниченный потолком суммарного кропа кадра `total_crop_cap` (правило «без апскейла»).
    pub(super) fn auto_zoom_policy_for_frame(
        &self,
        base_crop_scale: f64,
        total_crop_cap: Option<f64>,
    ) -> AutoZoomPolicy {
        match (self.config.auto_zoom(), total_crop_cap) {
            (AutoZoomPolicy::Disabled, _) => AutoZoomPolicy::Disabled,
            (
                AutoZoomPolicy::Enabled {
                    max_zoom,
                    release_tau_s,
                },
                Some(cap_total),
            ) => {
                let allowed_zoom = (cap_total / base_crop_scale.max(1.0)).min(max_zoom);
                if allowed_zoom <= 1.0 + 1e-4 {
                    AutoZoomPolicy::Disabled
                } else {
                    AutoZoomPolicy::Enabled {
                        max_zoom: allowed_zoom,
                        release_tau_s,
                    }
                }
            }
            (policy, None) => policy,
        }
    }
}

/// Выбирает режим компенсации OIS строго по паспорту текущей камеры:
/// на ширике (`cam3`) и фронте (`cam1`), где OIS отсутствует, всегда используется `PureGyro`.
pub(super) fn effective_ois_mode(configured: OisCompensationMode, geometry: &CameraGeometry) -> OisCompensationMode {
    match geometry.stabilization() {
        OpticalStabilization::Absent => OisCompensationMode::PureGyro,
        OpticalStabilization::ActiveUnreported => configured,
    }
}
