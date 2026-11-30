//! Тесты разбора аргументов: ключи попадают в нужные поля, ошибки различимы.

use super::*;

fn args(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn full_command_fills_every_field() {
    let command = parse_args(&args(
        "analyze --series-root /s --index /i.tsv --scene lens_covered --scene flat_field --series a --tolerance 0.2 --jobs 3 --out-json /o.json --out-markdown /o.md",
    ))
    .unwrap();
    let CliCommand::Analyze(parsed) = command else {
        panic!("ожидалась команда analyze");
    };
    assert_eq!(parsed.series_root, PathBuf::from("/s"));
    assert_eq!(parsed.selection.scenes, ["lens_covered", "flat_field"]);
    assert_eq!(parsed.selection.series_ids, ["a"]);
    assert_eq!(parsed.tolerance, Some(0.2));
    assert_eq!(parsed.jobs, Some(3));
    assert_eq!(parsed.out_markdown, PathBuf::from("/o.md"));
}

#[test]
fn reading_and_writing_the_same_table_file_is_refused_and_session_has_a_default() {
    let same = parse_args(&args(
        "analyze --series-root /s --index /i --out-json /o --out-markdown /m --gate-source table --table /t.json --write-table /t.json",
    ));
    assert!(matches!(same, Err(UsageError::SameTablePath { .. })), "{same:?}");
    let CliCommand::Analyze(default) = parse_args(&args(
        "analyze --series-root /s --index /i --out-json /o --out-markdown /m --write-table /a.json",
    ))
    .unwrap() else {
        panic!("ожидалась команда analyze");
    };
    assert_eq!(default.session, "denoise 03");
    let CliCommand::Analyze(custom) = parse_args(&args(
        "analyze --series-root /s --index /i --out-json /o --out-markdown /m --session denoise_07",
    ))
    .unwrap() else {
        panic!("ожидалась команда analyze");
    };
    assert_eq!(custom.session, "denoise_07");
}

#[test]
fn mistakes_are_reported_with_the_argument_name() {
    assert_eq!(
        parse_args(&args("analyze --index i --out-json j --out-markdown m")),
        Err(UsageError::MissingRequired {
            argument: "--series-root"
        })
    );
    assert_eq!(
        parse_args(&args("analyze --series-root")),
        Err(UsageError::MissingValue {
            argument: "--series-root".to_owned()
        })
    );
    assert!(matches!(
        parse_args(&args("analyze --tolerance -1")),
        Err(UsageError::BadValue { .. })
    ));
    assert!(matches!(
        parse_args(&args("analyze --bogus")),
        Err(UsageError::UnknownArgument { .. })
    ));
    assert!(matches!(
        parse_args(&args("run")),
        Err(UsageError::UnknownCommand { .. })
    ));
    assert_eq!(parse_args(&args("--help")), Ok(CliCommand::Help));
}
