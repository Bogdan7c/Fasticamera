//! Инструмент замера движения камеры по сериям RAW: `motion-measure analyze ...` (см. `motion_calibration::cli`).

use std::process::ExitCode;

use motion_calibration::cli::{CliCommand, USAGE, parse_args, run_analyze};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&arguments) {
        Ok(CliCommand::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Analyze(args)) => match run_analyze(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ошибка замера: {error}");
                ExitCode::from(error.exit_code())
            }
        },
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
