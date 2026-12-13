//! Перевод типов стабилизатора и камеры в закрытые словари журнала (`frame_journal::record`).
//!
//! Журнал стабилизатора не знает; поток рендера переводит его слова в метки журнала ЗДЕСЬ, одним местом, явными
//! `match` без `_`: новое значение у владельца словаря ломает сборку, а не теряется молча.

use camera_contract::ids::LensFacing;
use camera_contract::lens_echo::{LensResultEcho, OpticalStabilizationEcho};
use camera_motion::{GyroUnavailable, OpticalStabilization};
use frame_journal::record::{
    CameraOisMode, GravityGate as JournalGravityGate, GyroCoverage as JournalGyroCoverage, OisGeometry,
    StabCameraState, StabDegradedReason, StabGridSource, StabHorizonBehavior, StabHorizonReference, StabLensFacing,
    StabMode, StabOrientation, StabilizationCause, TimingFallback,
};
use video_contract::{HorizonBehavior, StabilizationMode};
use video_stabilization::{
    GravityGate, GridSource, GyroCoverage, HorizonReference, StabilizationDegradedReason, VideoOrientationHint,
};

/// Режим стабилизации в словаре журнала.
pub(in crate::vulkan_backend::camera::video_stabilization) fn mode_label(mode: StabilizationMode) -> StabMode {
    match mode {
        StabilizationMode::Off => StabMode::Off,
        StabilizationMode::Standard => StabMode::Standard,
        StabilizationMode::Action => StabMode::Action,
        StabilizationMode::Horizon => StabMode::Horizon,
    }
}

/// Поведение горизонта в словаре журнала.
pub(super) fn horizon_behavior_label(behavior: HorizonBehavior) -> StabHorizonBehavior {
    match behavior {
        HorizonBehavior::Disabled => StabHorizonBehavior::Disabled,
        HorizonBehavior::Leveling => StabHorizonBehavior::Leveling,
        HorizonBehavior::Full360Lock => StabHorizonBehavior::Full360Lock,
    }
}

/// Опора горизонта в словаре журнала.
pub(super) fn horizon_reference_label(reference: HorizonReference) -> StabHorizonReference {
    match reference {
        HorizonReference::Gravity => StabHorizonReference::Gravity,
        HorizonReference::Unavailable => StabHorizonReference::Unavailable,
    }
}

/// «Верх» ролика в словаре журнала.
pub(super) fn orientation_label(orientation: VideoOrientationHint) -> StabOrientation {
    match orientation {
        VideoOrientationHint::Landscape0 => StabOrientation::Landscape0,
        VideoOrientationHint::Portrait90 => StabOrientation::Portrait90,
        VideoOrientationHint::ReverseLandscape180 => StabOrientation::ReverseLandscape180,
        VideoOrientationHint::ReversePortrait270 => StabOrientation::ReversePortrait270,
    }
}

/// Сторона объектива в словаре журнала.
pub(super) fn lens_facing_label(facing: LensFacing) -> StabLensFacing {
    match facing {
        LensFacing::Back => StabLensFacing::Back,
        LensFacing::Front => StabLensFacing::Front,
        LensFacing::External => StabLensFacing::External,
    }
}

/// Оптическая стабилизация объектива с точки зрения геометрии камеры.
pub(super) fn ois_geometry_label(ois: OpticalStabilization) -> OisGeometry {
    match ois {
        OpticalStabilization::Absent => OisGeometry::Absent,
        OpticalStabilization::ActiveUnreported => OisGeometry::ActiveUnreported,
    }
}

/// Откуда взята сетка кадра.
pub(super) fn grid_source_label(source: GridSource) -> StabGridSource {
    match source {
        GridSource::Solved => StabGridSource::Solved,
        GridSource::FallbackIdentity => StabGridSource::FallbackIdentity,
        GridSource::Unsolved => StabGridSource::Unsolved,
    }
}

/// Покрытие окна кадра гироскопом: метка и границы дыры (только у `gap`).
pub(super) fn coverage_label(coverage: GyroCoverage) -> (JournalGyroCoverage, Option<(i64, i64)>) {
    match coverage {
        GyroCoverage::Ok => (JournalGyroCoverage::Ok, None),
        GyroCoverage::NoSamples => (JournalGyroCoverage::NoSamples, None),
        GyroCoverage::Gap { from_ns, to_ns } => (JournalGyroCoverage::Gap, Some((from_ns, to_ns))),
        GyroCoverage::NonFinite => (JournalGyroCoverage::NonFinite, None),
    }
}

/// Судьба показания гравитации.
pub(super) fn gravity_gate_label(gate: GravityGate) -> JournalGravityGate {
    match gate {
        GravityGate::Used => JournalGravityGate::Used,
        GravityGate::Stale => JournalGravityGate::Stale,
        GravityGate::BadMagnitude => JournalGravityGate::BadMagnitude,
        GravityGate::Absent => JournalGravityGate::Absent,
        GravityGate::NotNeeded => JournalGravityGate::NotNeeded,
    }
}

/// Причина деградации выходного кадра: метка кадра и границы дыры гироскопа (только у дыры).
pub(super) fn degraded_reason_label(reason: &StabilizationDegradedReason) -> (StabDegradedReason, Option<(i64, i64)>) {
    let StabilizationDegradedReason::GyroUnavailable(unavailable) = reason;
    match unavailable {
        GyroUnavailable::NoSamples => (StabDegradedReason::NoSamples, None),
        GyroUnavailable::Gap {
            missing_from,
            missing_to,
        } => (
            StabDegradedReason::Gap,
            Some((missing_from.as_nanos(), missing_to.as_nanos())),
        ),
        GyroUnavailable::NonFiniteInterval => (StabDegradedReason::NonFinite, None),
    }
}

/// Причина деградации в событии основы (E31).
pub(in crate::vulkan_backend::camera::video_stabilization) fn degraded_cause_of(
    reason: &StabilizationDegradedReason,
) -> StabilizationCause {
    let StabilizationDegradedReason::GyroUnavailable(unavailable) = reason;
    match unavailable {
        GyroUnavailable::NoSamples => StabilizationCause::GyroNoSamples,
        GyroUnavailable::Gap { .. } => StabilizationCause::GyroGap,
        GyroUnavailable::NonFiniteInterval => StabilizationCause::GyroNonFinite,
    }
}

/// Что из времени кадра взято не из паспорта кадра: по тому, чего в паспорте не было.
pub(super) fn timing_fallback_label(exposure_missing: bool, readout_skew_missing: bool) -> TimingFallback {
    match (exposure_missing, readout_skew_missing) {
        (false, false) => TimingFallback::None,
        (true, false) => TimingFallback::Exposure,
        (false, true) => TimingFallback::ReadoutSkew,
        (true, true) => TimingFallback::ExposureAndReadoutSkew,
    }
}

/// Эхо объектива из ответа камеры. Вендорский режим OIS (`Other`) пишется со своим кодом.
pub(super) fn camera_state_label(echo: LensResultEcho) -> StabCameraState {
    StabCameraState {
        ois_mode: echo.optical_stabilization.map(|mode| match mode {
            OpticalStabilizationEcho::Off => CameraOisMode::Off,
            OpticalStabilizationEcho::On => CameraOisMode::On,
            OpticalStabilizationEcho::Other(code) => CameraOisMode::Other(code),
        }),
        focal_length_mm: echo
            .focal_length
            .map(camera_contract::lens_echo::FocalLengthMm::millimeters),
    }
}
