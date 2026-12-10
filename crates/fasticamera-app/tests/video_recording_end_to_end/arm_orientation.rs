//! Поворот телефона не пересобирает превью (пакет C, C5): взвод, отличающийся только ориентацией «верха» ролика,
//! — `Unchanged`, и ни камере, ни рендеру ничего не уходит. Живой поворот шлёт отдельный путь (пакет D).

use camera_core::CameraState;
use fasticamera::video_recording::{ArmOutcome, CameraSetup};
use render_loop::viewfinder::VideoProbeCommandKind;
use video_contract::StabilizationMode;
use video_stabilization::VideoOrientationHint;

use super::arm_rig::{ArmRig, video_arm_request};

#[test]
fn a_phone_rotation_alone_rearms_nothing_and_sends_the_render_no_arm_or_disarm() {
    let mut rig = ArmRig::start();
    let first = rig
        .recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            VideoOrientationHint::Portrait90,
        ))
        .expect("первый взвод");
    assert_eq!(first, ArmOutcome::Armed);
    let arms_before = rig.render.video_command_count(VideoProbeCommandKind::Arm);
    let disarms_before = rig.render.video_command_count(VideoProbeCommandKind::Disarm);
    let configures_before = rig.configures();
    let armed_spec_before = rig.recorder.armed_spec().expect("взведено");

    for hint in [
        VideoOrientationHint::Landscape0,
        VideoOrientationHint::ReverseLandscape180,
        VideoOrientationHint::ReversePortrait270,
    ] {
        let outcome = rig
            .recorder
            .arm_preview(&video_arm_request(
                StabilizationMode::Standard,
                CameraSetup::VideoMode,
                hint,
            ))
            .expect("взвод с другой ориентацией");
        assert_eq!(outcome, ArmOutcome::Unchanged, "{hint:?}");
    }

    assert_eq!(
        rig.render.video_command_count(VideoProbeCommandKind::Arm),
        arms_before,
        "рендеру ни одного Arm"
    );
    assert_eq!(
        rig.render.video_command_count(VideoProbeCommandKind::Disarm),
        disarms_before,
        "и ни одного Disarm"
    );
    assert_eq!(rig.configures(), configures_before, "камера не перенастраивается");
    assert_eq!(
        rig.recorder.armed_spec().expect("взведено"),
        armed_spec_before,
        "armed_spec хранит то, с чем рендер реально взведён"
    );
    assert!(matches!(rig.handle.status().state, CameraState::Streaming { .. }));
}

#[test]
fn a_real_spec_change_together_with_a_rotation_still_rearms_the_render() {
    let mut rig = ArmRig::start();
    rig.recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Standard,
            CameraSetup::VideoMode,
            VideoOrientationHint::Portrait90,
        ))
        .expect("первый взвод");
    let arms_before = rig.render.video_command_count(VideoProbeCommandKind::Arm);

    let outcome = rig
        .recorder
        .arm_preview(&video_arm_request(
            StabilizationMode::Action,
            CameraSetup::VideoMode,
            VideoOrientationHint::Landscape0,
        ))
        .expect("перевзвод");

    assert_eq!(outcome, ArmOutcome::Rearmed);
    assert_eq!(
        rig.render.video_command_count(VideoProbeCommandKind::Arm),
        arms_before + 1,
        "режим стабилизации поменялся по-настоящему: цепочка пересобирается"
    );
}
