//! Ворота подачи кадра в стабилизатор: геометрия камеры и время кадра. Кадр, не прошедший ворота, стабилизатору не
//! подаётся (`no_geometry`, `bad_timing`).
//!
//! В продукте оба отказа недостижимы (геометрию всегда выручает запасная, строк у кадра не меньше одной), но журнал
//! обязан их видеть, а тест — уметь вызвать. Поэтому ворота вынесены в методы, у которых в тестовой сборке есть шов
//! принудительного отказа (`injected_rejection`); в продуктовой сборке шва нет вовсе.

use camera_motion::{FrameTiming, FrameTimingParts};

use super::geometry_source::{ResolvedGeometry, resolve_camera_geometry};
use super::timing_memory::ResolvedFrameTiming;
use super::{StabilizerCore, StabilizerFrameMeta};
use crate::vulkan_backend::camera::look_ahead::ReleasableLease;

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Геометрия камеры кадра (`None` — нет ни профиля, ни пригодной запасной).
    pub(super) fn geometry_for(&self, meta: &StabilizerFrameMeta) -> Option<ResolvedGeometry> {
        #[cfg(test)]
        if self.injected_rejection == Some(super::journal_tape_tests::InjectedRejection::NoGeometry) {
            return None;
        }
        resolve_camera_geometry(
            self.motion_profile.as_deref(),
            meta,
            self.stabilizer.config().ois_mode(),
        )
    }

    /// Время кадра для стабилизатора (`None` — негодное).
    pub(super) fn timing_for(&self, meta: &StabilizerFrameMeta, resolved: ResolvedFrameTiming) -> Option<FrameTiming> {
        #[cfg(test)]
        if self.injected_rejection == Some(super::journal_tape_tests::InjectedRejection::BadTiming) {
            return None;
        }
        FrameTiming::new(FrameTimingParts {
            exposure_start: meta.sensor_timestamp,
            exposure: resolved.exposure,
            readout_skew: resolved.readout_skew,
            rows: meta.valid_area.size.height.max(1),
        })
        .ok()
    }
}
