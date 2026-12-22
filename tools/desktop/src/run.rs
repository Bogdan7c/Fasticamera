//! Запуск приложения выбранной оболочкой и общий итог.

use std::path::PathBuf;

use crate::cli::{RunArgs, RunMode, SceneSelection, SimulatorArgs, absolutize_data_root};
use crate::logging::LoggingSetupError;
use crate::runtime::RuntimeError;

/// Почему приложение не отработало.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// Логи не настроены.
    #[error("логи: {0}")]
    Logging(#[from] LoggingSetupError),
    /// Приложение, сокет или ссылка не запустились.
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    /// Экран не показан.
    #[error("экран не показан: {0}")]
    ShowScreen(String),
    /// Оконная часть: не Wayland, цикл событий или окно не создались.
    #[error("окно: {0}")]
    Window(String),
}

/// Итог прогона.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    /// Папка прогона (журнал заглушек, снимки агента).
    pub run_dir: PathBuf,
    /// Сколько обращений к заглушкам записано за прогон.
    pub journal_total: u64,
    /// Сбои остановки (пусто — всё чисто).
    pub stop_problems: Vec<String>,
}

/// Запускает приложение так, как просит командная строка.
pub fn run_application(args: &RunArgs) -> Result<RunSummary, RunError> {
    crate::logging::install_from_config(&args.config_path)?;
    let current_dir =
        std::env::current_dir().map_err(|error| RunError::Window(format!("текущая папка не определена: {error}")))?;
    let args = &RunArgs {
        data_root: absolutize_data_root(args.data_root.clone(), &current_dir),
        simulator: absolutize_simulator(&args.simulator, &current_dir),
        ..args.clone()
    };
    match args.mode {
        RunMode::Headless => crate::headless::run_headless(args),
        RunMode::Window => crate::window::run_window_mode(args),
    }
}

/// Пути камеры симулятора — от текущей папки: панель и смена сцены живут дольше неё.
fn absolutize_simulator(args: &SimulatorArgs, current_dir: &std::path::Path) -> SimulatorArgs {
    SimulatorArgs {
        selection: args.selection.as_ref().map(|selection| match selection {
            SceneSelection::Scene(path) => SceneSelection::Scene(current_dir.join(path)),
            SceneSelection::DeviceFile(path) => SceneSelection::DeviceFile(current_dir.join(path)),
        }),
        scenes_root: args.scenes_root.as_ref().map(|path| current_dir.join(path)),
        repeat: args.repeat,
        pace: args.pace,
    }
}

/// Печатает итог в stderr: путь папки прогона и сбои остановки.
pub fn print_summary(summary: &RunSummary) {
    eprintln!("Итог: папка прогона {}", summary.run_dir.display());
    eprintln!("Обращений к заглушкам за прогон: {}", summary.journal_total);
    for problem in &summary.stop_problems {
        eprintln!("сбой остановки: {problem}");
    }
}
