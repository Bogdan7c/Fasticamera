//! Состояние, раскладка, форматирование и пресеты режима `VIDEO` и `QuickTake` (сессия 10).

pub mod display;
pub mod facts;
pub mod layout;
pub mod presets;
pub mod state;

pub use display::{
    color_badge_label, format_recording_timer, format_remaining_time, fps_label, resolution_short_label,
};
pub use facts::{StorageBadge, VideoFacts, VideoTopSummary, summarize_video_bar};
pub use layout::{VideoUiLayout, VideoUiLayoutError};
pub use presets::{ShutterPreset, adjust_manual_shutter_on_fps_change, shutter_presets_for_fps};
pub use state::{QuickTakePhase, VideoScreenState};
