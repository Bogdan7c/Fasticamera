//! Источник геометрии камеры кадра: профиль, придумана по причине, счётчик здоровья и одно предупреждение на камеру.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]

use std::sync::atomic::AtomicU64;

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::ids::CameraId;
use std::sync::Arc;

use video_contract::StabilizationMode;

use super::*;
use crate::viewfinder::VideoStabilizationAttachConfig;
use crate::vulkan_backend::camera::video_stabilization::StabilizeIngest;
use crate::vulkan_backend::camera::video_stabilization::tests::{TrackedLease, chain_spec_for, meta_at};

/// Файл профиля телефона из репозитория: знает камеры «1», «2», «3» и больше никаких.
const DEVICE_PROFILE: &str = include_str!("../../../../../../device-profiles/oneplus-cph2447/camera-motion.json");

fn profile() -> DeviceMotionProfile {
    DeviceMotionProfile::parse(DEVICE_PROFILE).expect("профиль телефона")
}

fn meta_of_camera(camera: &str) -> StabilizerFrameMeta {
    StabilizerFrameMeta {
        camera: CameraId::new(camera).expect("камера"),
        ..meta_at(1_000_000_000)
    }
}

#[test]
fn a_camera_known_to_the_profile_gets_the_measured_focal_and_the_profile_source() {
    let resolved = resolve_camera_geometry(Some(&profile()), &meta_of_camera("2"), OisCompensationMode::PureGyro)
        .expect("геометрия есть");
    assert_eq!(resolved.source, GeometrySource::Profile);
    // Измеренный фокус главной камеры 2865,85 px при полном сенсоре; не «0,85 ширины» (3481,6).
    assert!(
        (resolved.geometry.focal_px() - 2865.85).abs() < 1.0,
        "{}",
        resolved.geometry.focal_px()
    );
}

#[test]
fn without_a_profile_the_geometry_is_assumed_with_the_old_fraction_of_the_width_and_says_so() {
    let resolved = resolve_camera_geometry(None, &meta_of_camera("2"), OisCompensationMode::PureGyro)
        .expect("запасная геометрия есть");
    assert_eq!(
        resolved.source,
        GeometrySource::Assumed(AssumedGeometryReason::NoProfile)
    );
    assert!(
        (resolved.geometry.focal_px() - 4096.0 * 0.85).abs() < 1e-6,
        "подстановка прежняя: 0,85 ширины кадра"
    );
    assert_eq!(resolved.geometry.clock_offset(), ClockOffset::ZERO);
}

#[test]
fn a_camera_the_profile_does_not_know_is_assumed_for_that_reason() {
    let resolved = resolve_camera_geometry(Some(&profile()), &meta_of_camera("9"), OisCompensationMode::PureGyro)
        .expect("запасная геометрия есть");
    assert_eq!(
        resolved.source,
        GeometrySource::Assumed(AssumedGeometryReason::CameraNotInProfile)
    );
}

#[test]
fn a_profile_error_is_not_swallowed_it_becomes_the_reason() {
    // Камера в профиле есть, но полезная область пуста: профиль не может перевести фокус в пиксели буфера.
    let mut meta = meta_of_camera("2");
    meta.valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(0, 0),
    };
    let resolved = resolve_camera_geometry(Some(&profile()), &meta, OisCompensationMode::PureGyro)
        .expect("запасная геометрия есть");
    match resolved.source {
        GeometrySource::Assumed(AssumedGeometryReason::ProfileRejected(text)) => {
            assert!(text.contains("пуста"), "текст ошибки профиля сохранён: {text}");
        }
        other => panic!("ожидали отказ профиля, вышло {other:?}"),
    }
}

#[test]
fn the_journal_label_names_the_source() {
    assert_eq!(GeometrySource::Profile.journal_label(), StabGeometrySource::Profile);
    assert_eq!(
        GeometrySource::Assumed(AssumedGeometryReason::NoProfile).journal_label(),
        StabGeometrySource::Assumed
    );
}

#[test]
fn the_first_warning_for_a_camera_is_given_once() {
    let mut watch = AssumedGeometryWatch::default();
    assert!(watch.is_first_warning_for("2"));
    assert!(!watch.is_first_warning_for("2"));
    assert!(watch.is_first_warning_for("1"), "у другой камеры своё предупреждение");
}

/// Ядро с настоящей лентой: профиль задан или нет.
fn core_with(profile: Option<Arc<DeviceMotionProfile>>) -> StabilizerCore<TrackedLease> {
    let config = VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 3,
        ..VideoStabilizationAttachConfig::default()
    };
    StabilizerCore::new(
        config,
        chain_spec_for(&config),
        None,
        None,
        profile,
        crate::viewfinder::ActiveWarpGridSlot::default(),
    )
    .expect("ядро")
}

fn lease(seq: u64) -> TrackedLease {
    TrackedLease {
        frame_seq: seq,
        rendered: Arc::new(AtomicU64::new(0)),
        released_unused: Arc::new(AtomicU64::new(0)),
        finished: false,
    }
}

#[test]
fn frames_with_assumed_geometry_are_counted_and_frames_from_the_profile_are_not() {
    let mut without_profile = core_with(None);
    let mut with_profile = core_with(Some(Arc::new(profile())));
    for seq in 0..4_u64 {
        let meta = meta_of_camera("2");
        for core in [&mut without_profile, &mut with_profile] {
            if let StabilizeIngest::Ready { lease, .. } = core.ingest_frame(lease(seq), &meta, None) {
                lease.finish_render();
            }
        }
    }
    assert_eq!(without_profile.diagnostics().health.frames_with_assumed_geometry(), 4);
    assert_eq!(with_profile.diagnostics().health.frames_with_assumed_geometry(), 0);
}
