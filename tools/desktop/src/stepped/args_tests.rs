//! Разбор команд пошаговых прогонов: что значит каждый флаг и какие ошибки названы.

use super::*;
use crate::stepped::export::request::{ExportFormat, ExportRequest, FramePick};

fn strings(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn defaults() -> RepoDefaults {
    RepoDefaults::from_repo_root(std::path::Path::new("/repo"))
}

fn play(text: &str) -> Result<PlayArgs, CliError> {
    parse_play(&strings(text), &defaults())
}

#[test]
fn a_bare_scene_plays_whole_at_full_speed_with_the_recorded_human() {
    let args = play("--scene s").unwrap();
    assert_eq!(args.selection, SceneSelection::Scene(PathBuf::from("s")));
    assert_eq!(args.segment, MaterialSegment::Whole);
    assert_eq!(args.pace, StepPace::Unlimited);
    assert_eq!(args.actions, RecordedActions::All);
    assert_eq!(args.mode, RunMode::Video);
    assert_eq!(
        args.tempo,
        PhoneTempo::Even,
        "без флага результат тот же, что до появления темпа"
    );
}

#[test]
fn every_flag_reaches_its_field() {
    let args = play(
        "--device d.json --mode photo --frames 10..20 --pace 0.5 --set video.x=true --set look.y=\"a\" \
         --actions without=torch,lens_intent --layers exposure,white --read-delay 7 --run-dir r --tempo phone",
    )
    .unwrap();
    assert_eq!(args.selection, SceneSelection::DeviceFile(PathBuf::from("d.json")));
    assert_eq!(args.mode, RunMode::Photo);
    assert_eq!(args.segment, MaterialSegment::Frames { first: 10, last: 20 });
    assert_eq!(args.pace, StepPace::Paced(0.5));
    assert_eq!(args.tempo, PhoneTempo::Phone);
    assert_eq!(
        args.overrides,
        [
            SettingOverride {
                path: "video.x".to_owned(),
                value: Value::Bool(true)
            },
            SettingOverride {
                path: "look.y".to_owned(),
                value: Value::from("a")
            }
        ]
    );
    assert!(!args.actions.keeps("torch"));
    assert!(args.actions.keeps("metering_point"));
    assert_eq!(args.layers, LayerSet::from_names(["exposure", "white"]).unwrap());
    assert_eq!(args.read_delay, Duration::from_millis(7));
    assert_eq!(args.run_dir, Some(PathBuf::from("r")));
}

#[test]
fn a_wrong_call_is_named() {
    assert_eq!(play(""), Err(CliError::NoScene));
    assert_eq!(play("--scene a --device b"), Err(CliError::SceneAndDevice));
    assert_eq!(play("--scene"), Err(CliError::MissingValue("--scene".to_owned())));
    assert_eq!(play("--moon"), Err(CliError::UnknownArgument("--moon".to_owned())));
    for wrong in [
        "--frames 9..3",
        "--time 2..2",
        "--pace 0",
        "--set novalue",
        "--set a=не-json",
        "--actions only=",
        "--mode night",
        "--tempo life",
        "--layers moon",
    ] {
        assert!(
            matches!(play(&format!("--scene s {wrong}")), Err(CliError::BadValue { .. })),
            "{wrong}"
        );
    }
}

#[test]
fn a_time_span_is_given_in_seconds() {
    assert_eq!(
        play("--scene s --time 0.5..2").unwrap().segment,
        MaterialSegment::Span {
            from: Duration::from_millis(500),
            to: Duration::from_secs(2)
        }
    );
}

#[test]
fn verify_keeps_its_own_flags_and_checks_the_rest_at_once() {
    let parse = |text: &str| parse_verify(&strings(text), &defaults());
    let verify = parse("--scene s --interference cpu --mode photo --out o").unwrap();
    assert_eq!(verify.play, strings("--scene s --mode photo"));
    assert_eq!(verify.interference, BTreeSet::from([Interference::BusyCpu]));
    assert_eq!(verify.out_dir, Some(PathBuf::from("o")));
    assert!(matches!(
        parse("--scene s --run-dir r"),
        Err(CliError::FlagNotApplicable { .. })
    ));
    assert!(matches!(parse("--scene s --moon 1"), Err(CliError::UnknownArgument(_))));
}

#[test]
fn reference_frames_need_a_video_run_that_does_not_record_the_whole_material() {
    assert_eq!(play("--scene s").unwrap().reference_frames, ReferenceFrames::Off);
    let args = play("--scene s --record scene --reference-frames like-scene").unwrap();
    assert_eq!(args.reference_frames, ReferenceFrames::LikeScene);
    for refused in [
        "--scene s --reference-frames like-scene",
        "--scene s --mode photo --record scene --reference-frames like-scene",
    ] {
        assert!(
            matches!(play(refused), Err(CliError::FlagNotApplicable { ref flag, .. }) if flag == "--reference-frames"),
            "{refused}"
        );
    }
}

#[test]
fn export_flags_collect_both_lists_and_default_to_both_formats() {
    let args = play("--scene s --export-frames 3,10..11 --export-time 0.5 --export-frames all").unwrap();
    assert_eq!(
        args.export,
        ExportRequest::Frames {
            picks: vec![
                FramePick::Frames { first: 3, last: 3 },
                FramePick::Frames { first: 10, last: 11 },
                FramePick::Moment(Duration::from_millis(500)),
                FramePick::All,
            ],
            format: ExportFormat::Both,
        }
    );
    let raw = play("--scene s --export-time 1..2 --export-format raw").unwrap();
    assert!(matches!(
        raw.export,
        ExportRequest::Frames {
            format: ExportFormat::Raw,
            ..
        }
    ));
    assert_eq!(play("--scene s").unwrap().export, ExportRequest::Off);
}

#[test]
fn export_that_cannot_give_a_picture_is_refused_at_parse_time() {
    assert!(matches!(
        play("--scene s --mode photo --export-frames 1"),
        Err(CliError::FlagNotApplicable { .. })
    ));
    assert!(matches!(
        play("--scene s --export-format png"),
        Err(CliError::FlagNotApplicable { .. })
    ));
    for bad in [
        "--export-frames 5..1",
        "--export-time x",
        "--export-frames 1 --export-format jpg",
    ] {
        assert!(
            matches!(play(&format!("--scene s {bad}")), Err(CliError::BadValue { .. })),
            "{bad}"
        );
    }
}
