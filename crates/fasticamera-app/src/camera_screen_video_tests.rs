//! Граничные модульные тесты [`VideoScreenPort`], [`AbsentVideoPort`] и счётчиков
//! [`VideoIntentCounters`] (AGENTS.md, правило 7).

use camera_screen::{VideoFacts, VideoScreenIntent};
use video_contract::{RecordingState, VideoStopReason};

use crate::camera_screen_effects::EffectCounters;
use crate::camera_screen_video::{
    AbsentVideoPort, VideoIntentCounters, VideoIntentOutcome, VideoPortContext, VideoPortReply, VideoScreenPort,
    record_video_counter,
};

struct StubVideoPort {
    fail_start: bool,
    seen: Vec<VideoScreenIntent>,
}

impl VideoScreenPort for StubVideoPort {
    fn execute(&mut self, intent: VideoScreenIntent, _ctx: &VideoPortContext) -> VideoPortReply {
        self.seen.push(intent.clone());
        match intent {
            VideoScreenIntent::StartRecording(_) if self.fail_start => VideoPortReply::failed(Some(VideoFacts {
                recording_state: RecordingState::Idle,
                ..VideoFacts::default()
            })),
            VideoScreenIntent::StartRecording(_) => VideoPortReply::executed(Some(VideoFacts {
                recording_state: RecordingState::Recording,
                ..VideoFacts::default()
            })),
            VideoScreenIntent::StopRecording(VideoStopReason::UserStopped) => {
                VideoPortReply::executed(Some(VideoFacts {
                    recording_state: RecordingState::Idle,
                    ..VideoFacts::default()
                }))
            }
            _ => VideoPortReply::executed(None),
        }
    }

    fn poll_facts(&mut self, _ctx: &VideoPortContext) -> Option<VideoFacts> {
        None
    }
}

#[test]
fn absent_port_reports_unavailable_and_only_increments_unavailable_counter() {
    let mut port = AbsentVideoPort;
    let ctx = VideoPortContext::default();
    let reply = port.execute(
        VideoScreenIntent::StartRecording(camera_screen::VideoRecordingKind::Standard),
        &ctx,
    );
    assert_eq!(reply, VideoPortReply::unavailable());
    assert!(port.poll_facts(&ctx).is_none());

    let mut counters = EffectCounters::default();
    record_video_counter(&mut counters, reply.outcome);
    assert_eq!(
        counters.video,
        VideoIntentCounters {
            executed: 0,
            unavailable: 1,
            failed: 0,
        }
    );
    assert_eq!(counters.camera.sent, 0);
}

#[test]
fn active_stub_distinguishes_executed_and_failed_without_collapsing_states() {
    let ctx = VideoPortContext::default();
    let mut port = StubVideoPort {
        fail_start: true,
        seen: Vec::new(),
    };
    let mut counters = EffectCounters::default();

    let fail_reply = port.execute(
        VideoScreenIntent::StartRecording(camera_screen::VideoRecordingKind::QuickTake),
        &ctx,
    );
    assert_eq!(fail_reply.outcome, VideoIntentOutcome::Failed);
    assert_eq!(
        fail_reply.facts.expect("facts on failure").recording_state,
        RecordingState::Idle
    );
    record_video_counter(&mut counters, fail_reply.outcome);

    port.fail_start = false;
    let ok_reply = port.execute(
        VideoScreenIntent::StartRecording(camera_screen::VideoRecordingKind::Standard),
        &ctx,
    );
    assert_eq!(ok_reply.outcome, VideoIntentOutcome::Executed);
    assert_eq!(
        ok_reply.facts.expect("facts on start").recording_state,
        RecordingState::Recording
    );
    record_video_counter(&mut counters, ok_reply.outcome);

    assert_eq!(
        counters.video,
        VideoIntentCounters {
            executed: 1,
            unavailable: 0,
            failed: 1,
        }
    );
    assert_eq!(port.seen.len(), 2);
}
