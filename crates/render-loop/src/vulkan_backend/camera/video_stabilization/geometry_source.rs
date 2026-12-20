//! Откуда стабилизатор взял геометрию камеры кадра (sim-04d, пункт 8): профиль устройства или запасная выдумка.
//!
//! Раньше `resolve_camera_geometry` молча подставлял фокус «0,85 ширины кадра» и нулевой сдвиг часов, когда профиля
//! нет или он не знает камеру (и проглатывал ошибку профиля). Стабилизация при этом шла, но поправка могла быть заметно
//! неверной, и по записи этого не было видно. Подстановка осталась ТОЙ ЖЕ (её смысл меняет владелец, не эта правка), но
//! теперь она названа: источник уходит в `stab_input.geometry.source`, кадры с придуманной геометрией считаются в
//! здоровье стабилизатора, а в лог на каждую камеру один раз пишется причина.

use std::collections::HashSet;

use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, DeviceMotionProfile, GyroAxes,
    MotionProfileLookupError, OpticalStabilization, StreamGeometryFacts,
};
use frame_journal::record::StabGeometrySource;
use video_stabilization::OisCompensationMode;

use super::{StabilizerCore, StabilizerFrameMeta};
use crate::vulkan_backend::camera::look_ahead::ReleasableLease;

/// Доля ширины кадра, которую берёт запасной фокус (когда профиль устройства не дал настоящего).
const ASSUMED_FOCAL_WIDTH_FRACTION: f64 = 0.85;
/// Наименьший запасной фокус, пиксели (защита от вырожденного кадра).
const ASSUMED_FOCAL_MIN_PX: f64 = 100.0;

/// Почему геометрия придумана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AssumedGeometryReason {
    /// Профиля устройства у стабилизатора нет вовсе.
    NoProfile,
    /// Профиль есть, но этой камеры в нём нет.
    CameraNotInProfile,
    /// Профиль знает камеру, но не смог дать геометрию (например, пустая полезная область); текст ошибки профиля.
    ProfileRejected(String),
}

impl AssumedGeometryReason {
    /// Короткое описание причины для лога.
    fn describe(&self) -> String {
        match self {
            Self::NoProfile => "профиля устройства нет".to_owned(),
            Self::CameraNotInProfile => "камеры нет в профиле устройства".to_owned(),
            Self::ProfileRejected(error) => format!("профиль не дал геометрию: {error}"),
        }
    }
}

/// Источник геометрии камеры кадра.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GeometrySource {
    /// Из профиля устройства: фокус, оптическая ось, оси гироскопа и сдвиг часов измерены.
    Profile,
    /// Придумана по размеру кадра.
    Assumed(AssumedGeometryReason),
}

impl GeometrySource {
    /// Метка источника для записи журнала `stab_input.geometry.source`.
    pub(super) fn journal_label(&self) -> StabGeometrySource {
        match self {
            Self::Profile => StabGeometrySource::Profile,
            Self::Assumed(_) => StabGeometrySource::Assumed,
        }
    }
}

/// Геометрия камеры кадра вместе с источником.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ResolvedGeometry {
    pub geometry: CameraGeometry,
    pub source: GeometrySource,
}

/// Геометрия камеры кадра: из профиля, а если профиль не годится, то запасная (подстановка прежняя, но названа).
/// `None` — нет ни профиля, ни пригодной запасной.
pub(super) fn resolve_camera_geometry(
    profile: Option<&DeviceMotionProfile>,
    meta: &StabilizerFrameMeta,
    ois_mode: OisCompensationMode,
) -> Option<ResolvedGeometry> {
    let reason = match profile {
        None => AssumedGeometryReason::NoProfile,
        Some(profile) => {
            let facts = StreamGeometryFacts {
                sensor_orientation: meta.sensor_orientation,
                valid_area: meta.valid_area,
                sensor_area: meta.sensor_area,
            };
            match profile.geometry_for(meta.camera.as_str(), &facts) {
                Ok(geometry) => {
                    return Some(ResolvedGeometry {
                        geometry,
                        source: GeometrySource::Profile,
                    });
                }
                Err(MotionProfileLookupError::CameraNotInProfile { .. }) => AssumedGeometryReason::CameraNotInProfile,
                Err(error) => AssumedGeometryReason::ProfileRejected(error.to_string()),
            }
        }
    };
    let width = f64::from(meta.valid_area.size.width.max(2));
    let height = f64::from(meta.valid_area.size.height.max(2));
    let stabilization = match ois_mode {
        OisCompensationMode::PureGyro => OpticalStabilization::Absent,
        OisCompensationMode::HybridWithOis => OpticalStabilization::ActiveUnreported,
    };
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: (width * ASSUMED_FOCAL_WIDTH_FRACTION).max(ASSUMED_FOCAL_MIN_PX),
        principal_point: BufferPoint::new(
            f64::from(meta.valid_area.left) + width * 0.5,
            f64::from(meta.valid_area.top) + height * 0.5,
        ),
        gyro_axes: GyroAxes::derived(meta.sensor_orientation, meta.lens_facing),
        stabilization,
        clock_offset: ClockOffset::ZERO,
    })
    .ok()
    .map(|geometry| ResolvedGeometry {
        geometry,
        source: GeometrySource::Assumed(reason),
    })
}

/// Какие камеры уже получили предупреждение «геометрия придумана»: на камеру пишется один раз, а не на кадр.
#[derive(Debug, Default)]
pub(super) struct AssumedGeometryWatch {
    warned_cameras: HashSet<String>,
}

impl AssumedGeometryWatch {
    /// Первое ли это предупреждение для камеры `camera` (запоминает её).
    fn is_first_warning_for(&mut self, camera: &str) -> bool {
        self.warned_cameras.insert(camera.to_owned())
    }
}

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Учитывает источник геометрии кадра: придуманная геометрия считается в здоровье стабилизатора, а в лог на каждую
    /// камеру один раз пишется причина.
    pub(super) fn note_geometry_source(&mut self, meta: &StabilizerFrameMeta, resolved: &ResolvedGeometry) {
        let GeometrySource::Assumed(reason) = &resolved.source else {
            return;
        };
        self.health.note_frame_with_assumed_geometry();
        if self.assumed_geometry_watch.is_first_warning_for(meta.camera.as_str()) {
            tracing::warn!(
                target: "fasticamera::render::vulkan",
                camera = meta.camera.as_str(),
                reason = %reason.describe(),
                "геометрия камеры придумана (фокус {ASSUMED_FOCAL_WIDTH_FRACTION} ширины кадра, часы без сдвига): поправка стабилизатора может быть неточной"
            );
        }
    }
}

#[cfg(test)]
#[path = "geometry_source_tests.rs"]
mod tests;
