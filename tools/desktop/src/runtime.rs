//! Общая часть обеих оболочек: приложение + сокет агента + ссылка `runs/latest`.
//!
//! Окно и режим без окна различаются только тем, кто показывает экран и ждёт выхода; запуск приложения, сокет и
//! остановка у них одни, поэтому живут здесь один раз (без дублирования).

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use desktop_platform::app::display::DesktopSurfaceKind;
use desktop_platform::app::launch::DesktopLaunchOptions;
use desktop_platform::recorder::{DesktopRecorderConfig, FreeSpace, RecorderConfigError};
use desktop_platform::vsync::RefreshRate;
use gpu_vulkan::swapchain::DisplayColorReport;

use crate::agent_socket::client::SOCKET_FILE_NAME;
use crate::agent_socket::executor::{CommandExecutor, QuitSignal, WindowControl};
use crate::agent_socket::latest_link::{LatestLink, LatestLinkError, LinkRetirement};
use crate::agent_socket::server::{AgentServer, ServerError};
use crate::cli::{RunArgs, SceneSelection};
use crate::host::{AppHost, HostConfig, HostError};
use crate::simulator::settings::{SettingsError, ToolConfig};
use replay_camera::device::{PlanError, VirtualDevicePlan};

/// Почему общая часть не запустилась.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// Приложение не собралось.
    #[error("запуск приложения: {0}")]
    Launch(#[from] HostError),
    /// Конфиг инструмента не читается.
    #[error(transparent)]
    ToolConfig(#[from] SettingsError),
    /// Настройки кодера записи не читаются.
    #[error(transparent)]
    Recorder(#[from] RecorderConfigError),
    /// Файл виртуального устройства не читается.
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// Сокет агента не создан.
    #[error("сокет агента: {0}")]
    Server(#[from] ServerError),
    /// Ссылка на последний запуск не поставлена.
    #[error("ссылка на последний запуск: {0}")]
    Link(#[from] LatestLinkError),
}

/// Частота такта по умолчанию, миллигерц: монитор владельца (60 Гц). Нужна там, где монитор неизвестен (режим без
/// окна, монитор не сообщил частоту): период нужен запасному метроному такта экрана (E152).
const DEFAULT_REFRESH_MILLIHERTZ: NonZeroU32 = match NonZeroU32::new(60_000) {
    Some(value) => value,
    None => NonZeroU32::MIN,
};

/// Частота такта, когда монитор её не сообщил.
pub fn default_refresh_rate() -> RefreshRate {
    RefreshRate::from_non_zero(DEFAULT_REFRESH_MILLIHERTZ)
}

/// Что нужно общей части от оболочки.
pub struct RuntimeSettings {
    /// Параметры запуска из командной строки.
    pub args: RunArgs,
    /// Куда приложение показывает экран.
    pub surface: DesktopSurfaceKind,
    /// Частота монитора (период запасного метронома такта).
    pub refresh_rate: RefreshRate,
    /// Управление окном для команд сокета.
    pub windowing: Arc<dyn WindowControl>,
}

/// Запущенное приложение с сокетом агента.
pub struct ToolRuntime {
    /// Приложение и его общие части.
    pub host: Arc<AppHost>,
    /// Сигнал «агент попросил выйти».
    pub quit: QuitSignal,
    server: AgentServer,
    latest: LatestLink,
}

impl ToolRuntime {
    /// Запускает приложение, сокет и ссылку. Любой сбой откатывает уже сделанное.
    pub fn start(settings: RuntimeSettings) -> Result<Self, RuntimeError> {
        let args = settings.args;
        let plan = match &args.simulator.selection {
            None => None,
            Some(SceneSelection::Scene(directory)) => Some(VirtualDevicePlan::single(directory)),
            Some(SceneSelection::DeviceFile(file)) => Some(VirtualDevicePlan::load(file)?),
        };
        let scenes_root = match args.simulator.scenes_root {
            Some(root) => root,
            None => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                ToolConfig::load(&args.tool_config_path)?.scenes_root(home.as_deref())?
            }
        };
        let recorder = DesktopRecorderConfig::load(&args.recorder_config_path)?;
        let host = AppHost::launch(
            HostConfig {
                launch: DesktopLaunchOptions {
                    data_root: args.data_root,
                    config_path: args.config_path,
                    screen_profile_path: args.screen_profile_path,
                    surface: settings.surface,
                    refresh_rate: settings.refresh_rate,
                    source: None,
                    frame_sums: None,
                    phone_tempo: None,
                    color_report: DisplayColorReport::AsSurface,
                    free_space: FreeSpace::OfTheDisk,
                    recorder,
                },
                scenes_root,
                repeat: args.simulator.repeat,
                pace: args.simulator.pace,
            },
            plan,
        )?;
        let quit = QuitSignal::new();
        let executor = Arc::new(CommandExecutor::new(
            Arc::clone(&host),
            settings.windowing,
            quit.clone(),
        ));
        let server = match AgentServer::start(host.run_dir.join(SOCKET_FILE_NAME), executor) {
            Ok(server) => server,
            Err(error) => {
                log_stop_problems(&host);
                return Err(error.into());
            }
        };
        let runs_root = host.run_dir.parent().map(PathBuf::from).unwrap_or_default();
        let latest = match LatestLink::publish(&runs_root, &host.run_dir) {
            Ok(latest) => latest,
            Err(error) => {
                server.stop();
                log_stop_problems(&host);
                return Err(error.into());
            }
        };
        Ok(Self {
            host,
            quit,
            server,
            latest,
        })
    }

    /// Путь сокета агента.
    pub fn socket_path(&self) -> &std::path::Path {
        self.server.socket_path()
    }

    /// Останавливает сокет и приложение и возвращает сбои остановки. Экран убирает хозяин (`AppHost::stop`).
    pub fn stop(self) -> Vec<String> {
        let mut problems = Vec::new();
        self.server.stop();
        match self.latest.retire() {
            Ok(LinkRetirement::Removed | LinkRetirement::TakenOverByNewerRun | LinkRetirement::AlreadyGone) => {}
            Err(error) => problems.push(format!("ссылка на последний запуск не снята: {error}")),
        }
        problems.extend(self.host.stop().problems().iter().cloned());
        problems
    }
}

/// Откат запуска: остановка приложения и запись сбоев остановки в лог (причина отката уже возвращается).
fn log_stop_problems(host: &AppHost) {
    for problem in host.stop().problems() {
        tracing::warn!(%problem, "сбой остановки при откате запуска");
    }
}
