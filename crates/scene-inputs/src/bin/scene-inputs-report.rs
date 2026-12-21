//! `scene-inputs-report <каталог сцены>` — отчёт о входах RAW-сцены для приёмки.
//!
//! Код выхода: 0 — сцена читается и журнал либо прочитан, либо честно отсутствует или старой схемы; 1 — сцену или
//! журнал прочитать нельзя; 2 — неверный вызов.

use std::path::PathBuf;
use std::process::ExitCode;

use scene_inputs::SceneInputs;
use scene_inputs::report::{ReportVerdict, build_report};

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(directory), None) = (arguments.next(), arguments.next()) else {
        eprintln!("использование: scene-inputs-report <каталог сцены>");
        return ExitCode::from(2);
    };
    let directory = PathBuf::from(directory);
    let scene = match SceneInputs::open(&directory) {
        Ok(scene) => scene,
        Err(error) => {
            eprintln!("сцену {} прочитать нельзя: {error}", directory.display());
            return ExitCode::from(1);
        }
    };
    let report = build_report(&scene);
    print!("{}", report.text);
    match report.verdict {
        ReportVerdict::Readable => ExitCode::SUCCESS,
        ReportVerdict::Problem => ExitCode::from(1),
    }
}
