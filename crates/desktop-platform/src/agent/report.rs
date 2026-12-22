//! Ответы агенту словами: где воспроизведение материала.

use camera_source::{EndOfMaterial, PlaybackPace, PlaybackState, PlaybackStatus, WarmUpState};
use serde_json::{Value, json};

/// Состояние воспроизведения для ответа на `playback`.
pub(super) fn playback_report(status: &PlaybackStatus) -> Value {
    let state = match status.state {
        PlaybackState::NotStarted => "not_started",
        PlaybackState::Playing => "playing",
        PlaybackState::StillFrame => "still_frame",
        PlaybackState::StoppedByApplication => "stopped_by_application",
        PlaybackState::HoldingLastFrame => "holding_last_frame",
    };
    let warm_up = match status.warm_up {
        WarmUpState::Unknown => "unknown",
        WarmUpState::WarmingUp => "warming_up",
        WarmUpState::Passed => "passed",
        WarmUpState::StartedMidway => "started_midway",
    };
    let repeat = match status.at_end {
        EndOfMaterial::Repeat => "on",
        EndOfMaterial::HoldLastFrame => "off",
    };
    let pace = match status.pace {
        PlaybackPace::Speed(speed) => json!(speed.value()),
        PlaybackPace::Unlimited => json!("max"),
    };
    json!({
        "state": state,
        "lap": status.lap,
        "frame": status.frame,
        "frames_total": status.frames_total,
        "recorded_fps": status.recorded_fps,
        "delivered_fps": status.delivered_fps,
        "lag_ms": status.lag_ms,
        "warm_up": warm_up,
        "repeat": repeat,
        "paused": status.paused,
        "time_frozen": status.time_frozen,
        "pace": pace,
        "still_repeats": status.still_repeats,
    })
}
