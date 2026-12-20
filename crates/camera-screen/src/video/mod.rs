//! Состояние, раскладка, форматирование и пресеты режима `VIDEO` и `QuickTake` (сессия 10).

pub mod arming;
pub mod contract;
pub mod display;
pub mod facts;
pub mod layout;
pub mod ledger;
pub mod presets;
pub mod raw_scene;
pub mod raw_scene_bar;
pub mod shutter_wish;
pub mod state;

pub use arming::{PreviewArmCause, PreviewArmKey, PreviewArmUrgency, PreviewArmWish, PreviewArmingLedger};
pub use contract::{
    RecordingEndCause, RecordingEndResult, VideoAlert, VideoCommandId, VideoCommandKind, VideoCommandOutcome,
    VideoCommandProblem, VideoCommandSubmission, VideoCommandWatermark, VideoFactsSnapshot, VideoRecorderEvent,
    VideoRecorderUpdate, VideoSnapshotSequence, VideoSubmitRejection,
};
pub use display::{
    color_badge_label, format_recording_timer, format_remaining_time, fps_label, resolution_short_label,
    stabilization_unavailable_caption,
};
pub use facts::{CheckedStorage, StorageBadge, VideoFacts, VideoStartReadiness, VideoTopSummary, summarize_video_bar};
pub use layout::{RIGHT_STATUS_BADGE_SLOTS, VideoUiLayout, VideoUiLayoutError};
pub use presets::{ShutterFpsAdjustment, ShutterPreset, adjust_manual_shutter_on_fps_change, shutter_presets_for_fps};
pub use raw_scene::{RawSceneEndReason, RawSceneFacts, RawScenePhase, RawSceneReadiness};
pub use raw_scene_bar::{RawSceneBarText, RawSceneBarTextError, RawSceneCapsule, RawSceneCapsuleTone};
pub use shutter_wish::ClippedShutterWish;
pub use state::{QuickTakePhase, VideoScreenState};

#[cfg(test)]
#[path = "raw_scene_clock_tests.rs"]
mod raw_scene_clock_tests;
