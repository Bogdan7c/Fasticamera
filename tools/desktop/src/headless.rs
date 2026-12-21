//! Режим без окна (`--headless`): экран рисуется в картинку, агент смотрит и нажимает через сокет.
//!
//! Выход — только по команде `quit` (или по сигналу процесса). Закрытие stdin выходом НЕ считается: общие
//! проверки и фоновые запуски идут с закрытым stdin, и процесс умирал бы в ту же секунду.

use std::sync::Arc;

use desktop_platform::app::display::{DesktopSurfaceKind, HeadlessWindow};

use crate::agent_socket::executor::NoWindow;
use crate::cli::RunArgs;
use crate::run::{RunError, RunSummary};
use crate::runtime::{RuntimeSettings, ToolRuntime, default_refresh_rate};

/// Запускает приложение без окна и живёт, пока агент не пришлёт `quit`.
pub fn run_headless(args: &RunArgs) -> Result<RunSummary, RunError> {
    let runtime = ToolRuntime::start(RuntimeSettings {
        args: args.clone(),
        surface: DesktopSurfaceKind::Headless,
        refresh_rate: default_refresh_rate(),
        windowing: Arc::new(NoWindow),
    })?;
    let run_dir = runtime.host.run_dir.clone();
    if let Err(error) = runtime.host.control.show_screen(Box::new(HeadlessWindow)) {
        // Экран не показан: сборка бесполезна, но уборка нужна (сокет, ссылка, приложение).
        let problems = runtime.stop();
        report_problems(&problems);
        return Err(RunError::ShowScreen(error.to_string()));
    }
    eprintln!(
        "Без окна: экран рисуется в картинку. Папка прогона: {}",
        run_dir.display()
    );
    eprintln!("Сокет агента: {}", runtime.socket_path().display());
    runtime.quit.wait();
    let journal = runtime.host.journal.clone();
    let problems = runtime.stop();
    // Итог — после остановки: приложение пишет записи и уходя.
    let journal_total = journal.snapshot().total();
    Ok(RunSummary {
        run_dir,
        journal_total,
        stop_problems: problems,
    })
}

fn report_problems(problems: &[String]) {
    for problem in problems {
        eprintln!("сбой остановки: {problem}");
    }
}
