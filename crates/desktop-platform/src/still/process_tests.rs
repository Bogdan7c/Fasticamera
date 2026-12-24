use std::process::Command;
use std::time::Duration;

use super::*;

#[test]
fn a_program_that_outlives_the_limit_is_reported_as_timed_out() {
    let mut command = Command::new("sleep");
    command.arg("30");

    let result = run_with_limit(&mut command, Duration::from_millis(100));

    assert!(matches!(result, Err(RunError::TimedOut)), "{result:?}");
}

#[test]
fn the_exit_code_and_error_text_of_a_finished_program_are_returned() {
    let mut command = Command::new("sh");
    command.args(["-c", "echo boom >&2; exit 3"]);

    let finished = run_with_limit(&mut command, Duration::from_secs(10)).unwrap();

    assert_eq!(finished.status.code(), Some(3));
    assert_eq!(finished.stderr, "boom");
}
