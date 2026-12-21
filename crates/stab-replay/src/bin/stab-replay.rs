//! Повтор стабилизатора по журналу: `stab-replay <журнал> [...]` (см. `stab_replay::cli`).

use std::process::ExitCode;

use stab_replay::cli::{CliCommand, USAGE, execute, parse_args};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&arguments) {
        Ok(CliCommand::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Replay(args)) => match execute(&args, &mut std::io::stdout()) {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("журнал непригоден или ошибка запуска: {error}");
                ExitCode::from(error.exit_code())
            }
        },
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
