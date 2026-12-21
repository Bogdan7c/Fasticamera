//! Проверки протокола сокета: строка → команда и команда → JSON.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use shell_contract::touch::SurfacePoint;

use super::*;

#[test]
fn snapshot_with_path_keeps_the_rest_of_the_line_as_the_path() {
    let parsed = parse_transport_line("snapshot /tmp/мои снимки/a b.png").unwrap();
    assert_eq!(
        parsed,
        TransportCommand::Agent {
            command: AgentCommand::Snapshot,
            snapshot_path: Some(PathBuf::from("/tmp/мои снимки/a b.png")),
        }
    );
}

#[test]
fn snapshot_without_path_goes_to_the_run_folder() {
    let parsed = parse_transport_line("  snapshot  ").unwrap();
    assert_eq!(
        parsed,
        TransportCommand::Agent {
            command: AgentCommand::Snapshot,
            snapshot_path: None,
        }
    );
}

#[test]
fn application_commands_pass_through_to_the_agent_parser() {
    let parsed = parse_transport_line("tap 339 2268").unwrap();
    assert_eq!(
        parsed,
        TransportCommand::Agent {
            command: AgentCommand::Tap(SurfacePoint {
                x_px: 339.0,
                y_px: 2268.0
            }),
            snapshot_path: None,
        }
    );
    assert!(matches!(
        parse_transport_line("fly").unwrap_err(),
        TransportParseError::Command(CommandParseError::Unknown(_))
    ));
}

#[test]
fn window_size_takes_two_bounded_numbers() {
    assert_eq!(
        parse_transport_line("window-size 400 900").unwrap(),
        TransportCommand::WindowSize(WindowSizeRequest {
            width_px: 400,
            height_px: 900
        })
    );
    for bad in [
        "window-size",
        "window-size 400",
        "window-size 0 900",
        "window-size 400 x",
        "window-size 1 2 3",
        "window-size 99999999 5",
    ] {
        assert_eq!(
            parse_transport_line(bad).unwrap_err(),
            TransportParseError::WindowSize,
            "{bad}"
        );
    }
}

#[test]
fn background_and_foreground_are_bare_words() {
    assert_eq!(
        parse_transport_line(" background ").unwrap(),
        TransportCommand::Screen(ScreenSide::Background)
    );
    assert_eq!(
        parse_transport_line("foreground").unwrap(),
        TransportCommand::Screen(ScreenSide::Foreground)
    );
    // С аргументами это уже не наше слово: уходит в разбор агента и отвергается, а не принимается молча.
    for bad in ["background 5", "foreground now", "backgroundx"] {
        assert!(
            matches!(parse_transport_line(bad).unwrap_err(), TransportParseError::Command(_)),
            "{bad}"
        );
    }
}

#[test]
fn snapshot_path_extraction_ignores_other_commands() {
    assert_eq!(snapshot_path_in("snapshot a.png"), Some("a.png"));
    assert_eq!(snapshot_path_in("snapshot"), None);
    assert_eq!(snapshot_path_in("tap 1 2"), None);
    assert_eq!(snapshot_path_in("text-enter snapshot x.png"), None);
}

#[test]
fn replies_render_as_documented_json() {
    let parse = |reply: &Reply| serde_json::from_str::<Value>(&reply.to_json_line()).unwrap();
    assert_eq!(parse(&Reply::Done), json!({ "ok": true }));
    assert_eq!(
        parse(&Reply::Snapshot {
            path: PathBuf::from("/a/b.png"),
            width: 1080,
            height: 2412
        }),
        json!({ "ok": true, "snapshot": { "path": "/a/b.png", "width": 1080, "height": 2412 } })
    );
    assert_eq!(
        parse(&Reply::failure("нет окна")),
        json!({ "ok": false, "error": "нет окна" })
    );
    let journal = parse(&Reply::Journal(JournalSummary {
        total: 3,
        write_failures: 0,
        services: vec![("haptics", 2), ("camera", 1)],
    }));
    assert_eq!(journal["journal"]["total"], 3);
    assert_eq!(journal["journal"]["services"]["haptics"], 2);
    assert_eq!(
        parse(&Reply::Window(WindowSizeRequest {
            width_px: 441,
            height_px: 984
        })),
        json!({ "ok": true, "window": { "width": 441, "height": 984 } })
    );
    let screen = |side, transition| parse(&Reply::Screen(ScreenOutcome { side, transition }));
    assert_eq!(
        screen(ScreenSide::Background, ScreenTransition::Changed),
        json!({ "ok": true, "screen": "background", "changed": true })
    );
    assert_eq!(
        screen(ScreenSide::Foreground, ScreenTransition::AlreadyThere),
        json!({ "ok": true, "screen": "foreground", "changed": false })
    );
    assert!(!Reply::failure("x").is_ok());
    assert!(Reply::Done.is_ok());
}

#[test]
fn scene_commands_keep_the_rest_of_the_line_as_the_name() {
    assert_eq!(parse_transport_line("scene list"), Ok(TransportCommand::SceneList));
    assert_eq!(
        parse_transport_line("scene open /x/my scene"),
        Ok(TransportCommand::SceneOpen("/x/my scene".to_owned()))
    );
    assert_eq!(parse_transport_line("scene open"), Err(TransportParseError::Scene));
    assert_eq!(parse_transport_line("scene drop x"), Err(TransportParseError::Scene));
    assert_eq!(
        Reply::Report(serde_json::json!({ "lap": 2 })).to_json_line(),
        r#"{"ok":true,"report":{"lap":2}}"#
    );
}
