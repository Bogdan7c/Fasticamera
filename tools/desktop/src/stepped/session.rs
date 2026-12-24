//! Приложение под пошаговым водителем: запуск, шаги, остановка.
//!
//! Всё, что ждёт приложение (сборка, показ экрана, остановка), идёт поручениями водителя: сам он ждать не может —
//! без его ходов приложение стоит.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_source::EndOfMaterial;
use camera_source::stepping::{MaterialSegment, PhoneTempoError, SteppedFeed, TakeControlError};
use desktop_platform::app::display::{DesktopSurfaceKind, HeadlessWindow};
use desktop_platform::app::launch::{DesktopApp, DesktopLaunchError, DesktopLaunchOptions, launch_desktop_app_in};
use desktop_platform::recorder::{DesktopRecorderConfig, RecorderConfigError};
use desktop_platform::stepping::{DriverError, StepDriver, StepPace};
use desktop_platform::storage::DataRoot;
use gpu_vulkan::swapchain::DisplayColorReport;
use replay_camera::device::VirtualDevicePlan;
use replay_camera::{ReplayConfig, SourceError, open_scene_source};

use super::args::PhoneTempo;
use super::config::SteppingConfig;
use super::export::FrameExport;
use super::sums_file::SumsFile;
use crate::host::{replay_config, stop_app};
use crate::scene_color::declare_scene_color;

/// Папка данных приложения внутри папки прогона. Она всегда новая: запомненное прошлыми запусками (настройки, белое,
/// пресеты) изменило бы прогон, а данные владельца пошаговый прогон не трогает вовсе.
const DATA_DIR: &str = "data";

/// Почему пошаговый сеанс не состоялся или прервался.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// Папка прогона или её файлы не созданы.
    #[error("папка прогона {path}: {source}")]
    RunDir {
        /// Папка.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Сцена не открылась.
    #[error("сцена не открыта: {0}")]
    Source(#[from] SourceError),
    /// Источник не умеет по шагам.
    #[error("этот источник кадров нельзя вести по шагам")]
    NotStepped,
    /// Отрезок не подходит сцене.
    #[error("сцену не взять под управление: {0}")]
    TakeControl(#[from] TakeControlError),
    /// Темп телефона повторить нечем.
    #[error("темп «как на телефоне» не включён: {0}")]
    PhoneTempo(#[from] PhoneTempoError),
    /// Настройки кодера записи не читаются.
    #[error(transparent)]
    Recorder(#[from] RecorderConfigError),
    /// Приложение не собралось.
    #[error("приложение не собрано: {0}")]
    Launch(#[from] DesktopLaunchError),
    /// Экран не показан.
    #[error("экран не показан: {0}")]
    Screen(String),
    /// Видеокарта не поднялась: картинок нет, сравнивать нечего.
    #[error("видеокарта не поднялась: {0}")]
    Gpu(String),
    /// Водитель остановился.
    #[error(transparent)]
    Driver(#[from] DriverError),
}

/// С чем открывается сеанс.
pub struct SessionSettings<'args> {
    /// Что играть.
    pub plan: &'args VirtualDevicePlan,
    /// Какой кусок.
    pub segment: MaterialSegment,
    /// Папка прогона (новая).
    pub run_dir: &'args Path,
    /// Основа конфига запуска.
    pub config_path: &'args Path,
    /// Профиль экрана телефона.
    pub screen_profile_path: &'args Path,
    /// Настройки кодера записи.
    pub recorder_config_path: &'args Path,
    /// Такт и пределы.
    pub stepping: SteppingConfig,
    /// Задержка чтения кадров (помеха).
    pub read_delay: std::time::Duration,
    /// Что разыгрывать из темпа телефона.
    pub tempo: PhoneTempo,
    /// Выгрузка кадров: она получает картинки вместе с суммами.
    pub export: Option<&'args FrameExport>,
}

/// Запущенное приложение, которое ведёт водитель.
pub struct StepSession {
    /// Водитель: шаги и поручения.
    pub driver: StepDriver,
    /// Источник: начало материала.
    pub feed: Arc<dyn SteppedFeed>,
    /// Суммы кадров прогона.
    pub sums: Arc<SumsFile>,
    app: DesktopApp,
    color_report: DisplayColorReport,
}

impl StepSession {
    /// Открывает сцену, собирает приложение и показывает экран. Материал стоит перед первым кадром отрезка.
    ///
    /// # Errors
    /// [`SessionError`].
    pub fn start(settings: &SessionSettings<'_>) -> Result<Self, SessionError> {
        let run_dir = settings.run_dir;
        let in_run_dir = |source| SessionError::RunDir {
            path: run_dir.to_owned(),
            source,
        };
        std::fs::create_dir_all(run_dir).map_err(in_run_dir)?;
        let sums = Arc::new(SumsFile::create(run_dir).map_err(in_run_dir)?);
        let config = ReplayConfig {
            read_delay: settings.read_delay,
            ..replay_config(run_dir, EndOfMaterial::HoldLastFrame)
        };
        let source = open_scene_source(settings.plan, config)?;
        let feed = source.stepped_feed().ok_or(SessionError::NotStepped)?;
        feed.take_control(settings.segment)?;
        // До запуска приложения: расписание входит в конфиг его видеокарты.
        let phone_tempo = match settings.tempo {
            PhoneTempo::Even => None,
            PhoneTempo::Phone => Some(feed.follow_phone_tempo()?),
        };
        feed.hold_before_material();

        let mut driver = StepDriver::new(
            Arc::clone(&feed),
            source.time(),
            settings.stepping.limits(),
            // Подготовку сдерживать незачем: темп прогона ставится, когда начинается материал.
            StepPace::Unlimited,
        );
        let mut options = DesktopLaunchOptions {
            data_root: DataRoot::Explicit(run_dir.join(DATA_DIR)),
            config_path: settings.config_path.to_owned(),
            screen_profile_path: settings.screen_profile_path.to_owned(),
            surface: DesktopSurfaceKind::Headless,
            refresh_rate: settings.stepping.refresh_rate(),
            source: Some(source),
            frame_sums: Some(match settings.export {
                Some(export) => export.tee(Arc::clone(&sums) as _),
                None => Arc::clone(&sums) as _,
            }),
            phone_tempo,
            color_report: DisplayColorReport::AsSurface,
            free_space: settings.stepping.free_space(),
            recorder: DesktopRecorderConfig::load(settings.recorder_config_path)?,
        };
        // Считать в цвете экрана телефона: без окна байты никто не показывает, а сверке цвет обязан совпасть.
        declare_scene_color(&mut options, &settings.plan.scene);
        let color_report = options.color_report;
        let app_run_dir = run_dir.to_owned();
        let app = driver.run_job("launch", move || launch_desktop_app_in(&options, app_run_dir))??;
        driver.attach_ticks(app.step_ticks())?;
        let control = Arc::clone(&app.control);
        driver
            .run_job("show-screen", move || control.show_screen(Box::new(HeadlessWindow)))?
            .map_err(|error| SessionError::Screen(error.to_string()))?;
        if let Some(failure) = app.gpu_failure() {
            return Err(SessionError::Gpu(failure));
        }
        Ok(Self {
            driver,
            feed,
            sums,
            app,
            color_report,
        })
    }

    /// Каким цветом экрана считает приложение этого сеанса.
    pub fn color_report(&self) -> DisplayColorReport {
        self.color_report
    }

    /// Приложение: управление, журнал заглушек, отчёты приёмника записи.
    pub fn app(&self) -> &DesktopApp {
        &self.app
    }

    /// Останавливает приложение и возвращает, что прошло не штатно.
    ///
    /// # Errors
    /// Приложение не остановилось под водителем.
    pub fn stop(self) -> Result<Vec<String>, SessionError> {
        let Self { mut driver, app, .. } = self;
        let problems = driver.run_job("shut-down", move || stop_app(app))?;
        driver.dismiss();
        Ok(problems)
    }
}
