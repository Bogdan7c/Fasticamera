//! Хозяин запущенного приложения: единая точка запуска и остановки настольной сборки для обеих оболочек
//! (окно и режим без окна).
//!
//! Приложение (`DesktopApp`) нельзя разделить между потоками: остановка забирает его целиком
//! (`shut_down(self)`). А сокет агента, окно и панель живут на разных потоках и должны видеть его общие
//! части (управление, журнал, доску запросов ввода) и спрашивать «почему видеокарта не поднялась». Хозяин держит
//! приложение под замком, раздаёт общие части и останавливает его РОВНО один раз (повторная остановка — не
//! ошибка, но и не работа).
//!
//! Порядок остановки (инвариант): сначала экран уходит и рендер подтверждает, что отпустил поверхность, и только
//! потом приложение останавливается. Иначе Vulkan рисовал бы в `wl_surface` уже закрытого окна.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use desktop_platform::app::control::DesktopControl;
use desktop_platform::app::launch::{DesktopApp, DesktopLaunchError, DesktopLaunchOptions, launch_desktop_app};
use desktop_platform::app::prompts::PromptBoard;
use desktop_platform::run_journal::RunJournal;
use shell_contract::surface::SurfaceReleaseOutcome;

/// Сколько ждать, пока рендер отпустит поверхность при остановке: он занят кадром максимум доли секунды, а
/// завис — ждать бессмысленно, и остановка идёт дальше с записью причины.
pub const SURFACE_RELEASE_TIMEOUT_ON_STOP: Duration = Duration::from_secs(10);
/// Сколько ждать, пока маршрутизатор приложения дочитает очередь событий и отпустит рендер, камеру и экран.
pub const ROUTER_EXIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Итог остановки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReport {
    /// Приложение уже было остановлено раньше: ничего не сделано.
    AlreadyStopped,
    /// Остановка выполнена; `problems` — что пошло не штатно (пусто — всё чисто).
    Stopped {
        /// Описания сбоев по порядку: поверхность не отпущена вовремя, маршрутизатор не вернулся.
        problems: Vec<String>,
    },
}

impl StopReport {
    /// Сбои остановки (у `AlreadyStopped` их нет).
    pub fn problems(&self) -> &[String] {
        match self {
            Self::AlreadyStopped => &[],
            Self::Stopped { problems } => problems,
        }
    }
}

/// Запущенное приложение и его общие части.
pub struct AppHost {
    /// Приложение; `None` — остановлено.
    app: Mutex<Option<DesktopApp>>,
    /// Управление: окно, мышь, клавиши, снимок. Общее для окна и агента.
    pub control: Arc<DesktopControl>,
    /// Открытое окно ввода текста (имя пресета, числа): его видят панель и агент.
    pub prompts: PromptBoard,
    /// Журнал обращений к заглушкам.
    pub journal: RunJournal,
    /// Папка этого прогона.
    pub run_dir: PathBuf,
    /// Родитель папок прогонов (там лежит ссылка `latest`).
    pub runs_root: PathBuf,
}

impl AppHost {
    /// Собирает и запускает приложение. Экран ещё не показан: его показывает окно или режим без окна.
    pub fn launch(options: &DesktopLaunchOptions) -> Result<Arc<Self>, DesktopLaunchError> {
        let app = launch_desktop_app(options)?;
        Ok(Arc::new(Self {
            control: Arc::clone(&app.control),
            prompts: app.prompts.clone(),
            journal: app.journal.clone(),
            run_dir: app.run_dir.clone(),
            runs_root: app.directories.runs_root.clone(),
            app: Mutex::new(Some(app)),
        }))
    }

    /// Почему видеокарта не поднялась (`None` — поднялась, показ ещё не открыт или приложение остановлено).
    pub fn gpu_failure(&self) -> Option<String> {
        self.app
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(DesktopApp::gpu_failure)
    }

    /// Останавливает приложение: убирает экран (если он показан), ждёт отпускания поверхности и останавливает
    /// сборку. Окно уничтожать можно только ПОСЛЕ этого вызова.
    pub fn stop(&self) -> StopReport {
        // Приложение забирается под замком и дальше живёт у нас: замок не держится на время ожиданий.
        let Some(app) = self.app.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return StopReport::AlreadyStopped;
        };
        let mut problems = Vec::new();
        if app.control.is_screen_shown() {
            match app.control.withdraw_screen(SURFACE_RELEASE_TIMEOUT_ON_STOP) {
                Ok(SurfaceReleaseOutcome::Confirmed) => {}
                Ok(outcome) => problems.push(format!("рендер не подтвердил уход поверхности: {outcome:?}")),
                Err(error) => problems.push(format!("экран не убран: {error}")),
            }
        }
        if let Err(error) = app.shut_down(ROUTER_EXIT_TIMEOUT) {
            problems.push(format!("приложение остановлено нештатно: {error}"));
        }
        StopReport::Stopped { problems }
    }
}
