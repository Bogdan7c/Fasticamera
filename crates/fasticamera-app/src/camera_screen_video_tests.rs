//! Граничные модульные тесты [`VideoScreenPort`], [`AbsentVideoPort`] и счётчиков [`VideoIntentCounters`]
//! (AGENTS.md, правило 7): счётчики считают настоящие исходы, а не постановку в очередь.

use camera_screen::{
    RecordingEndCause, RecordingEndResult, ScreenAction, VideoCommandId, VideoCommandKind, VideoCommandOutcome,
    VideoCommandProblem, VideoCommandSubmission, VideoRecorderEvent, VideoRecorderUpdate, VideoRecordingKind,
    VideoScreenIntent, VideoSubmitRejection,
};

use crate::camera_screen_effects::EffectCounters;
use crate::camera_screen_video::{
    AbsentVideoPort, VideoIntentCounters, VideoPortContext, VideoScreenPort, poll_video_updates, submit_video_intent,
};

/// Порт с заранее заготовленными обновлениями: выдаёт номера по порядку и запоминает контекст.
#[derive(Default)]
struct ScriptedPort {
    next_id: u64,
    queued_updates: Vec<VideoRecorderUpdate>,
    contexts_seen: usize,
}

impl VideoScreenPort for ScriptedPort {
    fn submit(&mut self, _intent: VideoScreenIntent, _ctx: &VideoPortContext) -> VideoCommandSubmission {
        self.next_id += 1;
        VideoCommandSubmission::Submitted {
            id: VideoCommandId::from_raw(self.next_id),
        }
    }

    fn update_context(&mut self, _ctx: &VideoPortContext) {
        self.contexts_seen += 1;
    }

    fn poll_updates(&mut self) -> VideoRecorderUpdate {
        self.queued_updates.pop().unwrap_or_default()
    }
}

#[test]
fn absent_port_rejects_submission_and_counts_only_rejection() {
    let mut port = AbsentVideoPort;
    let mut counters = EffectCounters::default();
    let feedback = submit_video_intent(
        &mut port,
        VideoScreenIntent::StartRecording(VideoRecordingKind::Standard),
        &VideoPortContext::default(),
        &mut counters,
    );
    assert_eq!(
        feedback,
        ScreenAction::VideoCommandSubmitted {
            kind: VideoCommandKind::StartRecording,
            submission: VideoCommandSubmission::Rejected {
                reason: VideoSubmitRejection::NoRecorder
            },
        }
    );
    assert_eq!(
        counters.video,
        VideoIntentCounters {
            submit_rejected: 1,
            ..VideoIntentCounters::default()
        }
    );
    assert!(poll_video_updates(&mut port, &VideoPortContext::default(), &mut counters).is_none());
    assert_eq!(counters.camera.sent, 0, "чужие счётчики не тронуты");
}

#[test]
fn submission_is_not_counted_as_executed_and_outcomes_are_counted_from_events() {
    let mut port = ScriptedPort::default();
    let mut counters = EffectCounters::default();
    let ctx = VideoPortContext::default();
    let feedback = submit_video_intent(
        &mut port,
        VideoScreenIntent::StartRecording(VideoRecordingKind::QuickTake),
        &ctx,
        &mut counters,
    );
    assert!(matches!(
        feedback,
        ScreenAction::VideoCommandSubmitted {
            submission: VideoCommandSubmission::Submitted { .. },
            ..
        }
    ));
    assert_eq!(counters.video.submitted, 1);
    assert_eq!(counters.video.accepted, 0, "постановка в очередь — не исполнение");

    port.queued_updates.push(VideoRecorderUpdate {
        events: vec![
            VideoRecorderEvent::CommandFinished {
                id: VideoCommandId::from_raw(1),
                kind: VideoCommandKind::StartRecording,
                outcome: VideoCommandOutcome::Refused(VideoCommandProblem::UsbStorageMissing),
            },
            VideoRecorderEvent::CommandFinished {
                id: VideoCommandId::from_raw(2),
                kind: VideoCommandKind::StartRecording,
                outcome: VideoCommandOutcome::Failed(VideoCommandProblem::EncoderFailed { detail: "x".into() }),
            },
            VideoRecorderEvent::CommandFinished {
                id: VideoCommandId::from_raw(3),
                kind: VideoCommandKind::StartRecording,
                outcome: VideoCommandOutcome::Accepted,
            },
            VideoRecorderEvent::RecordingEnded {
                cause: RecordingEndCause::StorageFull,
                result: RecordingEndResult::Lost { detail: "moov".into() },
            },
            VideoRecorderEvent::ControlLost,
        ],
        snapshot: None,
    });
    let update = poll_video_updates(&mut port, &ctx, &mut counters).expect("обновления");
    assert_eq!(update.events.len(), 5, "события отданы экрану целиком");
    assert_eq!(
        counters.video,
        VideoIntentCounters {
            submitted: 1,
            submit_rejected: 0,
            accepted: 1,
            refused: 1,
            failed: 1,
            automatic_stops: 1,
            recordings_lost: 1,
            control_lost: 1,
        }
    );
    assert_eq!(port.contexts_seen, 1, "контекст передаётся службе при каждом опросе");
}

#[test]
fn video_orientation_hint_matches_android_camera2_for_back_front_and_external() {
    use super::video_orientation_hint_degrees;
    use camera_contract::geometry::SensorOrientation;
    use camera_contract::ids::LensFacing;
    use shell_contract::orientation::DeviceOrientation;

    let back_table = [
        (DeviceOrientation::Portrait, 90),
        (DeviceOrientation::LandscapeRight, 180),
        (DeviceOrientation::PortraitUpsideDown, 270),
        (DeviceOrientation::LandscapeLeft, 0),
    ];
    for (device, expected) in back_table {
        assert_eq!(
            video_orientation_hint_degrees(SensorOrientation::Degrees90, LensFacing::Back, device),
            expected,
            "задняя камера 90°, {device:?}"
        );
        assert_eq!(
            video_orientation_hint_degrees(SensorOrientation::Degrees90, LensFacing::External, device),
            expected,
            "внешняя камера 90°, {device:?}"
        );
    }

    let front_table = [
        (DeviceOrientation::Portrait, 270),
        (DeviceOrientation::LandscapeRight, 180),
        (DeviceOrientation::PortraitUpsideDown, 90),
        (DeviceOrientation::LandscapeLeft, 0),
    ];
    for (device, expected) in front_table {
        assert_eq!(
            video_orientation_hint_degrees(SensorOrientation::Degrees270, LensFacing::Front, device),
            expected,
            "фронтальная камера 270°, {device:?}"
        );
    }
}
