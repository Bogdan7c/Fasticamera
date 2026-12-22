//! Разбор команд агента: верные строки дают ровно ту команду, неверные — названную ошибку, а не догадку.

use std::num::NonZeroU32;
use std::time::Duration;

use camera_source::{PlaybackPace, SpeedFactor};
use shell_contract::orientation::DeviceOrientation;
use shell_contract::touch::SurfacePoint;

use super::{AgentCommand, CommandParseError};
use crate::input::keys::DesktopKey;
use crate::stubs::commands::PermissionPolicy;

fn at(x_px: f32, y_px: f32) -> SurfacePoint {
    SurfacePoint { x_px, y_px }
}

#[test]
fn every_command_parses_into_its_meaning() {
    let cases = [
        ("snapshot", AgentCommand::Snapshot),
        ("  tap 540 2065  ", AgentCommand::Tap(at(540.0, 2065.0))),
        (
            "press 10.5 20 600",
            AgentCommand::Press {
                at: at(10.5, 20.0),
                hold: Duration::from_millis(600),
            },
        ),
        (
            "drag 1 2 3 4 250",
            AgentCommand::Drag {
                from: at(1.0, 2.0),
                to: at(3.0, 4.0),
                duration: Duration::from_millis(250),
            },
        ),
        (
            "wheel 540 1200 -3",
            AgentCommand::Wheel {
                at: at(540.0, 1200.0),
                lines: -3.0,
            },
        ),
        (
            "key volume_down 80",
            AgentCommand::VolumeKey {
                key: DesktopKey::PageDown,
                hold: Duration::from_millis(80),
            },
        ),
        (
            "orientation landscape_left",
            AgentCommand::Orientation(DeviceOrientation::LandscapeLeft),
        ),
        (
            "text-enter Мой  пресет ",
            AgentCommand::TextEnter("Мой  пресет".to_owned()),
        ),
        ("text-cancel", AgentCommand::TextCancel),
        ("permission denied", AgentCommand::Permission(PermissionPolicy::Denied)),
        ("journal", AgentCommand::Journal),
        ("wait 5", AgentCommand::Wait(Duration::from_millis(5))),
        ("quit", AgentCommand::Quit),
    ];
    for (line, expected) in cases {
        assert_eq!(AgentCommand::parse(line), Ok(expected), "строка «{line}»");
    }
}

#[test]
fn wrong_lines_name_what_is_wrong() {
    assert_eq!(AgentCommand::parse("   "), Err(CommandParseError::Empty));
    assert_eq!(
        AgentCommand::parse("swipe 1 2"),
        Err(CommandParseError::Unknown("swipe".to_owned()))
    );
    assert!(matches!(
        AgentCommand::parse("tap 1"),
        Err(CommandParseError::Usage { command: "tap", .. })
    ));
    assert!(matches!(
        AgentCommand::parse("snapshot now"),
        Err(CommandParseError::Usage {
            command: "snapshot",
            ..
        })
    ));
    assert!(matches!(
        AgentCommand::parse("tap -1 5"),
        Err(CommandParseError::Argument { command: "tap", .. })
    ));
    assert!(matches!(
        AgentCommand::parse("tap NaN 5"),
        Err(CommandParseError::Argument { command: "tap", .. })
    ));
    assert!(matches!(
        AgentCommand::parse("press 1 1 99999999"),
        Err(CommandParseError::Argument { command: "press", .. })
    ));
    assert!(matches!(
        AgentCommand::parse("wheel 1 1 0"),
        Err(CommandParseError::Argument { command: "wheel", .. })
    ));
    assert!(matches!(
        AgentCommand::parse("key mute 10"),
        Err(CommandParseError::Argument { command: "key", .. })
    ));
    assert!(matches!(
        AgentCommand::parse("permission maybe"),
        Err(CommandParseError::Argument {
            command: "permission",
            ..
        })
    ));
}

#[test]
fn tempo_commands_parse_into_their_meaning() {
    let frames = |count| NonZeroU32::new(count).expect("не ноль");
    let speed = |factor| PlaybackPace::Speed(SpeedFactor::new(factor).expect("темп"));
    let cases = [
        ("pause", AgentCommand::Pause),
        ("resume", AgentCommand::Resume),
        ("step", AgentCommand::StepStill(frames(1))),
        ("step 12", AgentCommand::StepStill(frames(12))),
        ("speed 0.25", AgentCommand::Speed(speed(0.25))),
        ("speed 4", AgentCommand::Speed(speed(4.0))),
        ("speed max", AgentCommand::Speed(PlaybackPace::Unlimited)),
        ("freeze", AgentCommand::FreezeTime),
        ("unfreeze", AgentCommand::UnfreezeTime),
        ("step-exact", AgentCommand::StepExact),
    ];
    for (line, expected) in cases {
        assert_eq!(AgentCommand::parse(line), Ok(expected), "строка «{line}»");
    }
}

#[test]
fn a_tempo_that_means_nothing_is_refused() {
    for line in [
        "speed 0",
        "speed -1",
        "speed inf",
        "speed NaN",
        "speed быстро",
        "step 0",
        "step 1.5",
    ] {
        assert!(
            matches!(AgentCommand::parse(line), Err(CommandParseError::Argument { .. })),
            "строка «{line}»: {:?}",
            AgentCommand::parse(line)
        );
    }
    for line in ["speed", "step 1 2", "pause now"] {
        assert!(
            matches!(AgentCommand::parse(line), Err(CommandParseError::Usage { .. })),
            "строка «{line}»: {:?}",
            AgentCommand::parse(line)
        );
    }
}
