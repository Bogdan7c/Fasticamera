//! Зеркало фронтальной камеры в движке снимков (решения 115, 352) на поддельном GPU: политика плана, камера кадра и
//! поворот снимка вместе дают факты (`mirror`) и ось переворота пикселей, которую получает GPU. Сам переворот
//! пикселей и его равенство CPU-эталону проверяют тесты `isp-vulkan` (`photo_mirror`).

use camera_contract::capture_result::SensorTimestamp;
use shell_contract::orientation::DeviceOrientation;
use still_contract::develop::{DevelopEvent, PrimaryTarget, PrimaryTargetOffer};
use still_contract::mirror::{MirrorState, PixelFlip, StillMirror};
use still_contract::plan::{StillId, StillOutputs, StillPlan};
use still_contract::shot::{StillFrameFacts, StillRotation};

use super::test_support::{EngineRig, FRONT, MAIN, StreamRig, engine_rig, ms, plan};
use crate::backend::PastPresentation;
use crate::config::StillDevelopConfig;
use crate::still::{StillCommand, StillCommandOutcome};

/// Движок на потоке камеры `camera` с 8 показанными и доказанными кадрами.
fn proven_rig(camera: &str) -> EngineRig {
    let mut stream = StreamRig::with_ring(camera);
    let frames: Vec<SensorTimestamp> = stream.offer_many(8);
    let mut rig = engine_rig(StillDevelopConfig::default(), stream);
    let feed = rig.stream.feed_for(&frames, 0);
    rig.engine.ingest_feed(feed);
    let timings: Vec<PastPresentation> = (0..8)
        .map(|index| PastPresentation {
            present_id: index,
            frame_index: u64::from(index),
            actual_present: ms(10 * i64::from(index)),
        })
        .collect();
    rig.engine.ingest_presentations(&timings);
    rig
}

/// Снимает один кадр с заданной политикой и ориентацией; возвращает факты и переворот, с которым GPU начал проявление.
fn shoot(camera: &str, mirror: StillMirror, orientation: DeviceOrientation) -> (StillFrameFacts, PixelFlip) {
    let mut rig = proven_rig(camera);
    let sink = rig.begin(StillPlan {
        orientation,
        outputs: StillOutputs {
            mirror,
            ..plan(1, 25).outputs
        },
        ..plan(1, 25)
    });
    rig.run(6);
    let outcome = rig
        .engine
        .apply_command(StillCommand::Target(PrimaryTargetOffer::Ready {
            id: StillId(1),
            target: PrimaryTarget::Readback,
        }));
    assert!(matches!(outcome, StillCommandOutcome::Accepted));
    rig.run(10);
    let facts = match sink.take().first() {
        Some(DevelopEvent::Secured { facts, .. }) => (**facts).clone(),
        other => panic!("ждали Secured: {other:?}"),
    };
    let flips = rig.gpu.lock().unwrap().develop_flips.clone();
    assert_eq!(flips.len(), 1, "проявление начато один раз: {flips:?}");
    (facts, flips[0])
}

#[test]
fn front_camera_with_the_preview_policy_is_mirrored_along_the_axis_of_the_rotation_for_all_four_rotations() {
    // (ориентация телефона, ожидаемый поворот снимка фронтальной камеры, ось по выводу из `still_contract::mirror`).
    let cases = [
        (
            DeviceOrientation::Portrait,
            StillRotation::Clockwise90,
            PixelFlip::AlongY,
        ),
        (
            DeviceOrientation::LandscapeRight,
            StillRotation::None,
            PixelFlip::AlongX,
        ),
        (
            DeviceOrientation::PortraitUpsideDown,
            StillRotation::Clockwise270,
            PixelFlip::AlongY,
        ),
        (
            DeviceOrientation::LandscapeLeft,
            StillRotation::Clockwise180,
            PixelFlip::AlongX,
        ),
    ];
    for (orientation, rotation, flip) in cases {
        let (facts, started_with) = shoot(FRONT, StillMirror::FrontLikePreview, orientation);
        assert_eq!(facts.rotation, rotation, "{orientation:?}");
        assert_eq!(facts.mirror, MirrorState::MirroredLikePreview, "{orientation:?}");
        assert_eq!(started_with, flip, "GPU получил ось переворота для {orientation:?}");
    }
}

#[test]
fn back_camera_is_not_mirrored_even_with_the_preview_policy() {
    let (facts, flip) = shoot(MAIN, StillMirror::FrontLikePreview, DeviceOrientation::Portrait);
    assert_eq!(facts.mirror, MirrorState::NotMirrored);
    assert_eq!(flip, PixelFlip::None, "задняя камера: пиксели не переворачиваются");
}

#[test]
fn as_sensor_policy_never_mirrors_not_even_the_front_camera() {
    let (facts, flip) = shoot(FRONT, StillMirror::AsSensor, DeviceOrientation::Portrait);
    assert_eq!(facts.mirror, MirrorState::NotMirrored);
    assert_eq!(flip, PixelFlip::None);
}

#[test]
fn media_folder_and_quality_of_the_plan_reach_the_facts_unchanged() {
    use still_contract::media_path::MediaRelativePath;
    use still_contract::quality::{EncoderQuality, StillQuality};
    let mut rig = proven_rig(MAIN);
    let sink = rig.begin(StillPlan {
        media_folder: MediaRelativePath::new("Pictures/Fasticamera").unwrap(),
        outputs: StillOutputs {
            quality: StillQuality {
                heif: EncoderQuality::try_from(70).unwrap(),
                jpeg: EncoderQuality::try_from(60).unwrap(),
            },
            ..plan(1, 25).outputs
        },
        ..plan(1, 25)
    });
    rig.run(6);
    let events = sink.take();
    let Some(DevelopEvent::Secured { facts, .. }) = events.first() else {
        panic!("ждали Secured: {events:?}");
    };
    assert_eq!(facts.media_folder.as_str(), "Pictures/Fasticamera");
    assert_eq!(
        (facts.outputs.quality.heif.get(), facts.outputs.quality.jpeg.get()),
        (70, 60)
    );
}
