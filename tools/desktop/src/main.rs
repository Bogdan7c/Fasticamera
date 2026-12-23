//! Точка входа `fasticamera-desktop`: разбор вызова и выбор режима.

use std::process::ExitCode;

use fasticamera_desktop::agent_socket::client::{reply_is_ok, run_control};
use fasticamera_desktop::cli::{EXIT_USAGE, Invocation, RepoDefaults, USAGE, parse_invocation};
use fasticamera_desktop::reconcile::command::run_reconcile;
use fasticamera_desktop::run::{print_summary, run_application};
use fasticamera_desktop::stepped::commands::{CommandAnswer, run_compare, run_play, run_steps, run_verify};

/// Код выхода при сбое запуска или команды.
const EXIT_FAILURE: u8 = 1;
/// Код выхода, когда пошаговая команда не смогла дать ответ (у `compare` это «сравнить нельзя»).
const EXIT_CANNOT_RUN: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_invocation(&args, &RepoDefaults::from_build_location()) {
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            ExitCode::from(u8::try_from(EXIT_USAGE).unwrap_or(EXIT_FAILURE))
        }
        Ok(Invocation::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Invocation::Run(run)) => match run_application(&run) {
            Ok(summary) => {
                print_summary(&summary);
                if summary.stop_problems.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(EXIT_FAILURE)
                }
            }
            Err(error) => {
                eprintln!("ОШИБКА: {error}");
                ExitCode::from(EXIT_FAILURE)
            }
        },
        Ok(Invocation::Play(args)) => answer(run_play(&args)),
        Ok(Invocation::Steps(args)) => answer(run_steps(&args)),
        Ok(Invocation::Verify(args)) => answer(run_verify(&args)),
        Ok(Invocation::Compare(args)) => answer(run_compare(&args)),
        Ok(Invocation::Reconcile(args)) => answer(run_reconcile(&args)),
        Ok(Invocation::Control(control)) => {
            match run_control(control.socket.as_deref(), &control.data_root, &control.command_line) {
                Ok(reply) => {
                    println!("{reply}");
                    if reply_is_ok(&reply) {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(EXIT_FAILURE)
                    }
                }
                Err(error) => {
                    eprintln!("ОШИБКА: {error}");
                    ExitCode::from(EXIT_FAILURE)
                }
            }
        }
    }
}

/// Ответ пошаговой команды: JSON в stdout, код выхода — из итога.
fn answer(outcome: CommandAnswer) -> ExitCode {
    match outcome {
        Ok((json, code)) => {
            println!("{json}");
            ExitCode::from(code)
        }
        Err(error) => {
            eprintln!("ОШИБКА: {error}");
            ExitCode::from(EXIT_CANNOT_RUN)
        }
    }
}
