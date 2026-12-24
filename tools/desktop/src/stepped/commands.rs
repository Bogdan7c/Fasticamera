//! Пошаговые команды целиком: от разобранных аргументов до JSON и кода выхода.

use std::path::PathBuf;

use serde::Serialize;

use super::args::{CompareArgs, PlayArgs, VerifyArgs};
use super::interactive::run_interactive;
use super::play::{PlaySummary, play};
use super::verify::verify;
use crate::compare::compare_runs;
use crate::simulator::settings::ToolConfig;

/// JSON итога и код выхода или причина, по которой итога нет.
pub type CommandAnswer = Result<(String, u8), Box<dyn std::error::Error>>;

/// `play`: код 0 — сцена сыграна и приложение остановилось штатно.
pub fn run_play(args: &PlayArgs) -> CommandAnswer {
    crate::logging::install_from_config(&args.config_path)?;
    let summary = play(args)?;
    let code = run_code(&summary);
    Ok((to_json(&summary)?, code))
}

/// `steps`: итог тот же, что у `play`, — после команды `finish`.
pub fn run_steps(args: &PlayArgs) -> CommandAnswer {
    crate::logging::install_from_config(&args.config_path)?;
    let summary = run_interactive(args, |socket| eprintln!("Сокет агента: {}", socket.display()))?;
    let code = run_code(&summary);
    Ok((to_json(&summary)?, code))
}

/// Код 1 — приложение остановилось не штатно или выгружены не все названные кадры.
fn run_code(summary: &PlaySummary) -> u8 {
    let export_failed = summary
        .frame_export
        .as_ref()
        .is_some_and(|export| !export.is_complete());
    u8::from(!summary.stop_problems.is_empty() || export_failed)
}

/// `verify`: код сравнения (0 — совпали, 1 — разошлись, 2 — сравнить нельзя).
pub fn run_verify(args: &VerifyArgs) -> CommandAnswer {
    let config = ToolConfig::load(&args.tool_config_path)?;
    let out_dir = match &args.out_dir {
        Some(out_dir) => std::env::current_dir()?.join(out_dir),
        None => default_verify_dir()?,
    };
    let report = verify(args, &out_dir, config.compare, config.interference)?;
    let code = report.comparison.verdict.exit_code();
    Ok((to_json(&report)?, code))
}

/// `compare`: те же коды, что у `verify`.
pub fn run_compare(args: &CompareArgs) -> CommandAnswer {
    let config = ToolConfig::load(&args.tool_config_path)?;
    let report = compare_runs(&args.left, &args.right, config.compare.options());
    let code = report.verdict.exit_code();
    Ok((to_json(&report)?, code))
}

fn default_verify_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    use desktop_platform::storage::{DataRoot, DesktopDirectories};
    Ok(DesktopDirectories::prepare(&DataRoot::Xdg)?.create_run_dir()?)
}

fn to_json(value: &impl Serialize) -> serde_json::Result<String> {
    serde_json::to_string_pretty(value)
}
