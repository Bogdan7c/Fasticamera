//! Контракт живой ориентации на уровне типов приложения: помощники спецификации взвода, вид команды, отказ без показа и
//! журнал команд, который считает отложенную команду ОТДЕЛЬНО от применённой.

use video_contract::{HorizonBehavior, StabilizationMode, VideoFps, VideoSourceFrame};
use video_stabilization::VideoOrientationHint;

use super::{
    DualCamArm, StabilizationMarginCells, StabilizationRequest, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommand, VideoProbeCommandKind, VideoProbeCommandLog, VideoProbeCommandOutcome, VideoProbeTargetExtent,
    VideoStabilizationAttachConfig,
};

fn spec_with(stabilization: StabilizationRequest) -> VideoArmSpec {
    VideoArmSpec {
        target_extent: VideoProbeTargetExtent {
            width: 1920,
            height: 1080,
        },
        source_frame: VideoSourceFrame::MatchesFile,
        fps: VideoFps::Fps60,
        color_mode: VideoProbeColorMode::Sdr8,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        stab_margin_cells: StabilizationMarginCells::NONE,
        stabilization,
        dual_cam: DualCamArm::Off,
        framing: video_stabilization::FramingPolicy::FullFieldOfView,
    }
}

fn stabilized(orientation: VideoOrientationHint) -> VideoArmSpec {
    spec_with(StabilizationRequest::Active(VideoStabilizationAttachConfig {
        mode: StabilizationMode::Horizon,
        look_ahead_frames: 4,
        horizon_behavior: HorizonBehavior::Leveling,
        orientation_hint: orientation,
        ..Default::default()
    }))
}

#[test]
fn orientation_helpers_see_the_hint_only_with_live_stabilization() {
    let plain = spec_with(StabilizationRequest::Off);
    assert_eq!(plain.orientation_hint(), None);
    assert_eq!(
        plain.with_orientation_hint(VideoOrientationHint::Portrait90),
        plain,
        "без стабилизации ориентации в спецификации нет: копия не меняется"
    );
    let landscape = stabilized(VideoOrientationHint::Landscape0);
    assert_eq!(landscape.orientation_hint(), Some(VideoOrientationHint::Landscape0));
    let portrait = landscape.with_orientation_hint(VideoOrientationHint::Portrait90);
    assert_eq!(portrait.orientation_hint(), Some(VideoOrientationHint::Portrait90));
    assert_eq!(portrait, stabilized(VideoOrientationHint::Portrait90));
}

#[test]
fn only_the_orientation_difference_counts_as_the_same_chain() {
    let landscape = stabilized(VideoOrientationHint::Landscape0);
    let portrait = stabilized(VideoOrientationHint::Portrait90);
    assert!(landscape.differs_only_in_orientation_hint_from(&portrait));
    assert!(portrait.differs_only_in_orientation_hint_from(&landscape));
    assert!(
        !landscape.differs_only_in_orientation_hint_from(&landscape),
        "равные спецификации не различаются ничем"
    );
    // Любое другое отличие — это другая цепочка.
    let other_fps = VideoArmSpec {
        fps: VideoFps::Fps30,
        ..portrait
    };
    assert!(!landscape.differs_only_in_orientation_hint_from(&other_fps));
    let other_mode = spec_with(StabilizationRequest::Active(VideoStabilizationAttachConfig {
        mode: StabilizationMode::Standard,
        look_ahead_frames: 4,
        horizon_behavior: HorizonBehavior::Leveling,
        orientation_hint: VideoOrientationHint::Portrait90,
        ..Default::default()
    }));
    assert!(!landscape.differs_only_in_orientation_hint_from(&other_mode));
    // Без стабилизации ориентации нет ни у одной из сторон.
    let plain = spec_with(StabilizationRequest::Off);
    assert!(!plain.differs_only_in_orientation_hint_from(&landscape));
    assert!(!landscape.differs_only_in_orientation_hint_from(&plain));
}

#[test]
fn live_orientation_command_has_its_own_kind_and_is_rejected_without_display() {
    let command = VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Portrait90);
    assert_eq!(command.kind(), VideoProbeCommandKind::SetLiveOrientation);
    assert_eq!(
        VideoProbeCommand::SetLiveOrientation(VideoOrientationHint::Landscape0).reject_without_display("нет показа"),
        VideoProbeCommandOutcome::Rejected {
            reason: "нет показа".to_owned()
        }
    );
    assert_eq!(command.unsupported(), VideoProbeCommandOutcome::Unsupported);
}

#[test]
fn the_command_log_counts_a_deferred_command_apart_from_an_applied_one() {
    let mut log = VideoProbeCommandLog::default();
    log.note(
        VideoProbeCommandKind::SetLiveOrientation,
        VideoProbeCommandOutcome::Applied,
    );
    log.note(
        VideoProbeCommandKind::SetLiveOrientation,
        VideoProbeCommandOutcome::DeferredWhileRecording,
    );
    log.note(
        VideoProbeCommandKind::SetLiveOrientation,
        VideoProbeCommandOutcome::DeferredWhileRecording,
    );
    assert_eq!((log.applied, log.deferred_while_recording), (1, 2));
    assert_eq!((log.rejected, log.unsupported, log.encoder_lost), (0, 0, 0));
    let last = log.last.expect("последняя запись");
    assert_eq!(last.kind, VideoProbeCommandKind::SetLiveOrientation);
    assert_eq!(last.outcome, VideoProbeCommandOutcome::DeferredWhileRecording);
}
