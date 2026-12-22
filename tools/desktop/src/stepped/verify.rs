//! «Сыграть дважды и сравнить».
//!
//! Каждый прогон — отдельный процесс этой же программы: общими у них не бывают ни память, ни кэши, ни порядок
//! запуска потоков. Второй прогон идёт с помехами, если их попросили.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde::Serialize;

use super::args::VerifyArgs;
use super::config::{CompareConfig, InterferenceConfig};
use super::interference::{BusyCores, Interference, chill_shader_cache};
use crate::compare::{CompareReport, compare_runs};

/// Папки двух прогонов внутри папки проверки.
const FIRST_RUN: &str = "a";
const SECOND_RUN: &str = "b";

/// Почему проверка не состоялась (расхождение — не ошибка, а итог).
#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    /// Процесс прогона не запустился.
    #[error("прогон {run} не запущен: {source}")]
    Launch {
        /// Папка прогона.
        run: PathBuf,
        /// Причина.
        source: io::Error,
    },
    /// Прогон закончился сбоем: сравнивать нечего.
    #[error("прогон {run} не удался: {status}")]
    RunFailed {
        /// Папка прогона.
        run: PathBuf,
        /// Как он закончился.
        status: ExitStatus,
    },
    /// Папка проверки или нагрузка не созданы.
    #[error("проверка не подготовлена: {0}")]
    Setup(#[from] io::Error),
}

/// Итог проверки.
#[derive(Debug, Serialize)]
pub struct VerifyReport {
    /// Первый прогон (без помех).
    pub first_run: PathBuf,
    /// Второй прогон.
    pub second_run: PathBuf,
    /// Помехи второго прогона.
    pub interference: Vec<String>,
    /// Сравнение.
    pub comparison: CompareReport,
}

/// Играет дважды в `out_dir` (папка должна быть новой) и сравнивает.
///
/// # Errors
/// [`VerifyError`]: прогон не состоялся.
pub fn verify(
    args: &VerifyArgs,
    out_dir: &Path,
    compare: CompareConfig,
    strength: InterferenceConfig,
) -> Result<VerifyReport, VerifyError> {
    std::fs::create_dir_all(out_dir)?;
    let first_run = out_dir.join(FIRST_RUN);
    let second_run = out_dir.join(SECOND_RUN);
    let program = std::env::current_exe()?;

    let mut first = play_command(&program, args, &first_run);
    finish(&mut first, &first_run)?;

    let mut second = play_command(&program, args, &second_run);
    if args.interference.contains(&Interference::ColdShaders) {
        chill_shader_cache(&mut second);
    }
    if args.interference.contains(&Interference::SlowDisk) {
        second.arg("--read-delay").arg(strength.read_delay_ms.to_string());
    }
    let _busy = args
        .interference
        .contains(&Interference::BusyCpu)
        .then(BusyCores::start)
        .transpose()?;
    finish(&mut second, &second_run)?;

    Ok(VerifyReport {
        comparison: compare_runs(&first_run, &second_run, compare.options()),
        first_run,
        second_run,
        interference: args.interference.iter().map(|kind| format!("{kind:?}")).collect(),
    })
}

fn play_command(program: &Path, args: &VerifyArgs, run_dir: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .arg("play")
        .args(&args.play)
        .arg("--run-dir")
        .arg(run_dir)
        // Итог каждого прогона лежит в его папке; здесь в stdout идёт только общий.
        .stdout(Stdio::null());
    command
}

fn finish(command: &mut Command, run: &Path) -> Result<(), VerifyError> {
    let status = command.status().map_err(|source| VerifyError::Launch {
        run: run.to_owned(),
        source,
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(VerifyError::RunFailed {
            run: run.to_owned(),
            status,
        })
    }
}
