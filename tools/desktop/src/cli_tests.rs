//! Проверки разбора командной строки: результат разбора, а не вызов функции.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use std::path::PathBuf;

use camera_source::SpeedFactor;

use super::*;

fn defaults() -> RepoDefaults {
    RepoDefaults::from_repo_root(std::path::Path::new("/repo"))
}

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn run_args(line: &str) -> RunArgs {
    match parse_invocation(&words(line), &defaults()).expect("разбор") {
        Invocation::Run(run) => run,
        other => panic!("ждали запуск, получили {other:?}"),
    }
}

#[test]
fn bare_invocation_is_window_mode_with_repo_defaults_and_xdg_data() {
    let run = run_args("");
    assert_eq!(run.mode, RunMode::Window);
    assert_eq!(run.data_root, DataRoot::Xdg);
    assert_eq!(
        run.config_path,
        PathBuf::from("/repo/crates/desktop-platform/config/desktop.json")
    );
    assert_eq!(
        run.screen_profile_path,
        PathBuf::from("/repo/device-profiles/oneplus-cph2447/screen.json")
    );
    assert_eq!(
        run.recorder_config_path,
        PathBuf::from("/repo/crates/desktop-platform/config/recorder.json")
    );
}

#[test]
fn flags_override_defaults() {
    let run =
        run_args("--headless --data-dir /tmp/d --config /c.json --screen-profile /s.json --recorder-config /r.json");
    assert_eq!(run.mode, RunMode::Headless);
    assert_eq!(run.data_root, DataRoot::Explicit(PathBuf::from("/tmp/d")));
    assert_eq!(run.config_path, PathBuf::from("/c.json"));
    assert_eq!(run.screen_profile_path, PathBuf::from("/s.json"));
    assert_eq!(run.recorder_config_path, PathBuf::from("/r.json"));
}

#[test]
fn help_is_recognized_in_both_positions() {
    assert_eq!(parse_invocation(&words("--help"), &defaults()), Ok(Invocation::Help));
    assert_eq!(
        parse_invocation(&words("--headless -h"), &defaults()),
        Ok(Invocation::Help)
    );
}

#[test]
fn ctl_joins_command_words_and_keeps_text_that_looks_like_a_flag() {
    let Invocation::Control(control) =
        parse_invocation(&words("ctl --socket /s.sock text-enter --мой пресет"), &defaults()).unwrap()
    else {
        panic!("ждали ctl");
    };
    assert_eq!(control.socket, Some(PathBuf::from("/s.sock")));
    assert_eq!(control.command_line, "text-enter --мой пресет");
    assert_eq!(control.data_root, DataRoot::Xdg);
}

#[test]
fn ctl_data_dir_selects_where_to_look_for_the_latest_run() {
    let Invocation::Control(control) = parse_invocation(&words("ctl --data-dir /tmp/d journal"), &defaults()).unwrap()
    else {
        panic!("ждали ctl");
    };
    assert_eq!(control.data_root, DataRoot::Explicit(PathBuf::from("/tmp/d")));
    assert_eq!(control.command_line, "journal");
}

#[test]
fn wrong_invocations_are_rejected_with_a_reason() {
    let reject = |line: &str| parse_invocation(&words(line), &defaults()).unwrap_err();
    assert_eq!(reject("--bogus"), CliError::UnknownArgument("--bogus".to_owned()));
    assert_eq!(reject("--data-dir"), CliError::MissingValue("--data-dir".to_owned()));
    assert_eq!(
        reject("snapshot"),
        CliError::UnexpectedPositional("snapshot".to_owned())
    );
    assert_eq!(reject("ctl"), CliError::MissingCommand);
    assert_eq!(reject("ctl --socket /s.sock"), CliError::MissingCommand);
    assert_eq!(reject("ctl --socket"), CliError::MissingValue("--socket".to_owned()));
    assert!(matches!(reject("--socket /s.sock"), CliError::FlagNotApplicable { .. }));
    assert_eq!(
        reject("ctl --nope tap 1 2"),
        CliError::UnknownArgument("--nope".to_owned())
    );
}

#[test]
fn simulator_arguments_select_the_scene_folder_and_repeat() {
    let run = run_args("--scene /a --scenes-root /root --repeat off");

    assert_eq!(run.simulator.selection, Some(SceneSelection::Scene("/a".into())));
    assert_eq!(run.simulator.scenes_root, Some("/root".into()));
    assert_eq!(run.simulator.repeat, Some(EndOfMaterial::HoldLastFrame));
    assert_eq!(
        run_args("--device /d.json").simulator.selection,
        Some(SceneSelection::DeviceFile("/d.json".into()))
    );
    assert_eq!(run_args("").simulator, SimulatorArgs::default());
}

#[test]
fn contradicting_simulator_arguments_are_refused() {
    let both = parse_invocation(&words("--scene /a --device /b"), &defaults());
    assert_eq!(both, Err(CliError::SceneAndDevice));
    assert!(matches!(
        parse_invocation(&words("--repeat maybe"), &defaults()),
        Err(CliError::BadValue { .. })
    ));
}

#[test]
fn the_speed_flag_sets_the_scene_tempo_and_refuses_nonsense() {
    let speed = |factor| PlaybackPace::Speed(SpeedFactor::new(factor).expect("темп"));
    assert_eq!(run_args("--speed 0.25").simulator.pace, Some(speed(0.25)));
    assert_eq!(run_args("--speed max").simulator.pace, Some(PlaybackPace::Unlimited));
    assert_eq!(run_args("").simulator.pace, None);
    assert!(matches!(
        parse_invocation(&words("--speed 0"), &defaults()),
        Err(CliError::BadValue { .. })
    ));
    assert_eq!(
        parse_invocation(&words("--speed"), &defaults()),
        Err(CliError::MissingValue("--speed".to_owned()))
    );
}
