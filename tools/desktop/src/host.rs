//! Хозяин запущенного приложения: единая точка запуска, смены сцены и остановки настольной сборки для обеих оболочек
//! (окно и режим без окна).
//!
//! Приложение (`DesktopApp`) нельзя разделить между потоками: остановка забирает его целиком (`shut_down(self)`). А
//! сокет агента, окно и панель живут на разных потоках и должны видеть его общие части. Поэтому хозяин держит
//! приложение под замком и раздаёт снимок общих частей — [`Session`]. Смена сцены = новое приложение и новый
//! `Session` с бóльшим номером поколения; сокет, панель и окно переживают смену и берут свежий `Session`.
//!
//! Порядок остановки (инвариант): сначала экран уходит и рендер подтверждает, что отпустил поверхность, и только
//! потом приложение останавливается. Иначе Vulkan рисовал бы в `wl_surface` уже закрытого окна.
//!
//! Замки: `switch_turn` — смены и остановка идут по одной; `state` держится коротко и никогда не на время ожидания
//! рендера или сборки — окно и панель не зависают, пока открывается сцена.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use camera_source::{EndOfMaterial, PaceOutOfRange, PlaybackPace, SourceDescription};
use desktop_platform::app::agent_hooks::AgentHooks;
use desktop_platform::app::control::{ControlError, DesktopControl};
use desktop_platform::app::display::{DesktopSurfaceKind, HeadlessWindow};
use desktop_platform::app::launch::{
    BUILD_REVISION, DesktopApp, DesktopLaunchError, DesktopLaunchOptions, launch_desktop_app_in,
};
use desktop_platform::app::prompts::PromptBoard;
use desktop_platform::run_journal::RunJournal;
use desktop_platform::storage::{DesktopDirectories, StorageError};
use desktop_platform::stubs::video_recorder::RecordingLog;
use replay_camera::device::VirtualDevicePlan;
use replay_camera::{ReplayConfig, SourceError, open_scene_source};
use shell_contract::surface::{PlatformWindow, SurfaceReleaseOutcome};

use crate::scene_color::declare_scene_color;
use crate::simulator::settings::{Preferences, SettingsError};

/// Сколько ждать, пока рендер отпустит поверхность при остановке: он занят кадром максимум доли секунды, а
/// завис — ждать бессмысленно, и остановка идёт дальше с записью причины.
pub const SURFACE_RELEASE_TIMEOUT_ON_STOP: Duration = Duration::from_secs(10);
/// Сколько ждать, пока маршрутизатор приложения дочитает очередь событий и отпустит рендер, камеру и экран.
pub const ROUTER_EXIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Имя журнала камеры симулятора в папке прогона.
pub const REPLAY_JOURNAL_NAME: &str = "replay.jsonl";

/// Почему приложение не запустилось или сцена не открылась.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// Приложение не собралось.
    #[error(transparent)]
    Launch(#[from] DesktopLaunchError),
    /// Папка прогона не создана.
    #[error("папка прогона: {0}")]
    Storage(#[from] StorageError),
    /// Сцена не читается.
    #[error("сцена не открыта: {0}")]
    Source(#[from] SourceError),
    /// Экран не принят.
    #[error("приложение не приняло экран: {0}")]
    Screen(#[from] ControlError),
    /// Настройки панели не прочитаны или не записаны.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// Скорость из командной строки вне пределов источника.
    #[error(transparent)]
    Pace(#[from] PaceOutOfRange),
    /// У источника нет перемотки и повтора.
    #[error("у источника нет перемотки и повтора: сцена не открыта или камера живая")]
    NoTransport,
    /// Приложение остановлено.
    #[error("приложение уже остановлено")]
    Stopped,
    /// Поток смены сцены не запущен.
    #[error("поток открытия сцены не запущен: {0}")]
    Thread(std::io::Error),
}

/// Как идёт смена сцены.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SwitchState {
    /// Смены не идёт.
    #[default]
    Settled,
    /// Открывается сцена с этим путём.
    Opening(PathBuf),
    /// Последняя смена не удалась: причина для человека.
    Failed(String),
}

/// Общие части одного запуска приложения. Живёт, пока не сменили сцену.
pub struct Session {
    /// Номер запуска: растёт с каждой сменой сцены.
    pub generation: u64,
    /// Управление: окно, мышь, клавиши, снимок.
    pub control: Arc<DesktopControl>,
    /// Открытое окно ввода текста.
    pub prompts: PromptBoard,
    /// Журнал обращений к заглушкам.
    pub journal: RunJournal,
    /// Папка этого запуска (журнал заглушек, `replay.jsonl`).
    pub run_dir: PathBuf,
    /// Пометки, воспроизведение и сценарии.
    pub hooks: AgentHooks,
    /// Что принял приёмник записи.
    pub recordings: RecordingLog,
    /// Что играется; `None` — сцена не открыта.
    pub source: Option<SourceDescription>,
    /// План открытой сцены.
    pub plan: Option<VirtualDevicePlan>,
}

/// Что нужно хозяину для запуска.
pub struct HostConfig {
    /// Основа запуска; источник кадров хозяин подставляет сам.
    pub launch: DesktopLaunchOptions,
    /// Папка сцен.
    pub scenes_root: PathBuf,
    /// Повтор из командной строки; `None` — как запомнено.
    pub repeat: Option<EndOfMaterial>,
    /// Темп из командной строки; `None` — как записана.
    pub pace: Option<PlaybackPace>,
}

#[derive(Default)]
struct State {
    app: Option<DesktopApp>,
    session: Option<Arc<Session>>,
    switch: SwitchState,
    generation: u64,
    at_end: Option<EndOfMaterial>,
    stopped: bool,
}

impl State {
    /// Темп идущей сцены: следующая открывается с ним же.
    fn current_pace(&self) -> Option<PlaybackPace> {
        let transport = self.session.as_ref()?.hooks.transport.as_ref()?;
        Some(transport.status().pace)
    }
}

/// Запущенное приложение и смена сцен.
pub struct AppHost {
    launch: DesktopLaunchOptions,
    directories: DesktopDirectories,
    /// Папка сцен.
    pub scenes_root: PathBuf,
    /// Папка первого запуска: там сокет агента и снимки.
    pub run_dir: PathBuf,
    /// Темп из командной строки: для сцены, открытой после запуска без камеры.
    pace: Option<PlaybackPace>,
    state: Mutex<State>,
    switch_turn: Mutex<()>,
    /// Журнал последнего запуска: нужен для итога после остановки.
    last_journal: Mutex<RunJournal>,
}

impl AppHost {
    /// Собирает и запускает приложение. Экран ещё не показан: его показывает окно или режим без окна.
    pub fn launch(config: HostConfig, plan: Option<VirtualDevicePlan>) -> Result<Arc<Self>, HostError> {
        let directories = DesktopDirectories::prepare(&config.launch.data_root)?;
        let at_end = match config.repeat {
            Some(at_end) => at_end,
            None => Preferences::load(&directories.app_dir)?.at_end(),
        };
        let run_dir = directories.create_run_dir()?;
        let app = build_app(&config.launch, &run_dir, plan.as_ref(), at_end)?;
        if let Err(error) = apply_pace(&app, config.pace) {
            stop_app_logged(app);
            return Err(error.into());
        }
        let session = Arc::new(session_of(&app, 1, plan));
        Ok(Arc::new(Self {
            last_journal: Mutex::new(app.journal.clone()),
            state: Mutex::new(State {
                app: Some(app),
                session: Some(session),
                generation: 1,
                at_end: Some(at_end),
                ..State::default()
            }),
            launch: config.launch,
            directories,
            scenes_root: config.scenes_root,
            run_dir,
            pace: config.pace,
            switch_turn: Mutex::new(()),
        }))
    }

    /// Общие части текущего запуска; `None` — идёт смена сцены или приложение остановлено.
    pub fn session(&self) -> Option<Arc<Session>> {
        self.state().session.clone()
    }

    /// Как идёт смена сцены.
    pub fn switch_state(&self) -> SwitchState {
        self.state().switch.clone()
    }

    /// Папка данных настольной сборки (там `virtual-device.json`).
    pub fn app_dir(&self) -> &Path {
        &self.directories.app_dir
    }

    /// Обращений к заглушкам у последнего запуска (для итога).
    pub fn journal_total(&self) -> u64 {
        lock(&self.last_journal).snapshot().total()
    }

    /// Почему видеокарта не поднялась.
    pub fn gpu_failure(&self) -> Option<String> {
        self.state().app.as_ref().and_then(DesktopApp::gpu_failure)
    }

    /// Показывает экран на `window`. Замок состояния держится на время вызова, чтобы смена сцены не забрала
    /// приложение посередине; сам вызов только кладёт событие в очередь.
    pub fn show_screen(&self, window: Box<dyn PlatformWindow>) -> Result<(), HostError> {
        let state = self.state();
        let session = state.session.as_ref().ok_or(HostError::Stopped)?;
        session.control.show_screen(window)?;
        Ok(())
    }

    /// Повтор вкл/выкл: действует на идущую сцену, на следующие и запоминается в папке данных.
    pub fn set_end_of_material(&self, at_end: EndOfMaterial) -> Result<(), HostError> {
        let transport = {
            let mut state = self.state();
            let transport = state
                .session
                .as_ref()
                .and_then(|session| session.hooks.transport.clone());
            if transport.is_some() {
                state.at_end = Some(at_end);
            }
            transport.ok_or(HostError::NoTransport)?
        };
        transport.set_end_of_material(at_end);
        Preferences {
            repeat: at_end == EndOfMaterial::Repeat,
        }
        .save(&self.directories.app_dir)?;
        Ok(())
    }

    /// Открывает сцену на отдельном потоке: окно и панель не ждут. Итог виден в [`Self::switch_state`].
    pub fn open_scene_in_background(self: &Arc<Self>, plan: VirtualDevicePlan) -> Result<(), HostError> {
        let host = Arc::clone(self);
        self.state().switch = SwitchState::Opening(plan.scene.clone());
        std::thread::Builder::new()
            .name("scene-switch".to_owned())
            .spawn(move || {
                if let Err(error) = host.open_scene(plan) {
                    tracing::error!(%error, "сцена не открыта");
                }
            })
            .map(|_| ())
            .map_err(HostError::Thread)
    }

    /// Останавливает приложение и собирает его заново над сценой `plan`. Возвращается, когда новое приложение готово.
    ///
    /// Сцена открывается ДО остановки: битая сцена оставляет прежнее приложение работать. Если отказала сама сборка,
    /// поднимается приложение без камеры — панель и агент остаются живыми.
    pub fn open_scene(&self, plan: VirtualDevicePlan) -> Result<(), HostError> {
        let _turn = lock(&self.switch_turn);
        {
            let mut state = self.state();
            if state.stopped {
                return Err(HostError::Stopped);
            }
            state.switch = SwitchState::Opening(plan.scene.clone());
        }
        let outcome = self.switch_to(plan);
        self.state().switch = match &outcome {
            Ok(()) => SwitchState::Settled,
            Err(error) => SwitchState::Failed(error.to_string()),
        };
        outcome
    }

    /// Тело смены; вызывается только под `switch_turn`.
    fn switch_to(&self, plan: VirtualDevicePlan) -> Result<(), HostError> {
        let at_end = self.state().at_end.unwrap_or(EndOfMaterial::Repeat);
        let run_dir = self.directories.create_run_dir()?;
        let source = open_scene_source(&plan, replay_config(&run_dir, at_end))?;
        let (old, generation, pace) = {
            let mut state = self.state();
            let pace = state.current_pace().or(self.pace);
            state.session = None;
            state.generation += 1;
            (state.app.take(), state.generation, pace)
        };
        let was_shown = old.as_ref().is_some_and(|app| app.control.is_screen_shown());
        if let Some(app) = old {
            for problem in stop_app(app) {
                tracing::warn!(%problem, "сбой остановки перед сменой сцены");
            }
        }
        let mut options = DesktopLaunchOptions {
            source: Some(source),
            ..self.launch.clone()
        };
        declare_scene_color(&mut options, &plan.scene);
        let (app, plan, failure) = match launch_desktop_app_in(&options, run_dir) {
            Ok(app) => (app, Some(plan), None),
            Err(error) => {
                let run_dir = self.directories.create_run_dir()?;
                (launch_desktop_app_in(&self.launch, run_dir)?, None, Some(error))
            }
        };
        // Темп уже проверен у прежней сцены или при запуске; отказ новой называется, а не роняет приложение.
        let pace_refused = apply_pace(&app, pace).err();
        let failure = failure.map(HostError::from).or(pace_refused.map(HostError::from));
        let session = Arc::new(session_of(&app, generation, plan));
        *lock(&self.last_journal) = app.journal.clone();
        {
            let mut state = self.state();
            state.app = Some(app);
            state.session = Some(Arc::clone(&session));
        }
        // Без окна экран показывает хозяин; в окне это делает поток окна, увидев новое поколение. Приложение уже
        // у хозяина: отказ экрана не оставит его без остановки.
        if was_shown && self.launch.surface == DesktopSurfaceKind::Headless {
            session.control.show_screen(Box::new(HeadlessWindow))?;
        }
        failure.map_or(Ok(()), Err)
    }

    /// Останавливает приложение: убирает экран (если он показан), ждёт отпускания поверхности и останавливает
    /// сборку. Окно уничтожать можно только ПОСЛЕ этого вызова. Идущую смену сцены дожидается.
    pub fn stop(&self) -> StopReport {
        let _turn = lock(&self.switch_turn);
        // Приложение забирается под замком и дальше живёт у нас: замок не держится на время ожиданий.
        let app = {
            let mut state = self.state();
            state.stopped = true;
            state.session = None;
            state.app.take()
        };
        match app {
            Some(app) => StopReport::Stopped {
                problems: stop_app(app),
            },
            None => StopReport::AlreadyStopped,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

/// Состояние под замком меняется целиком: чужая паника не оставляет его наполовину записанным.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn replay_config(run_dir: &Path, at_end: EndOfMaterial) -> ReplayConfig {
    let mut config = ReplayConfig::new(run_dir.join(REPLAY_JOURNAL_NAME));
    config.at_end = at_end;
    config.build_revision = Some(BUILD_REVISION.to_owned());
    config
}

/// Ставит темп сцены; у приложения без перематываемого источника делать нечего.
fn apply_pace(app: &DesktopApp, pace: Option<PlaybackPace>) -> Result<(), PaceOutOfRange> {
    match (app.transport(), pace) {
        (Some(transport), Some(pace)) => transport.set_pace(pace),
        _ => Ok(()),
    }
}

/// Останавливает приложение, которое так и не стало сеансом, и называет сбои.
fn stop_app_logged(app: DesktopApp) {
    for problem in stop_app(app) {
        tracing::warn!(%problem, "сбой остановки при откате запуска");
    }
}

/// Приложение в готовой папке прогона: со сценой по плану или без камеры.
fn build_app(
    template: &DesktopLaunchOptions,
    run_dir: &Path,
    plan: Option<&VirtualDevicePlan>,
    at_end: EndOfMaterial,
) -> Result<DesktopApp, HostError> {
    let source = plan
        .map(|plan| open_scene_source(plan, replay_config(run_dir, at_end)))
        .transpose()?;
    let mut options = DesktopLaunchOptions {
        source,
        ..template.clone()
    };
    if let Some(plan) = plan {
        declare_scene_color(&mut options, &plan.scene);
    }
    Ok(launch_desktop_app_in(&options, run_dir.to_path_buf())?)
}

fn session_of(app: &DesktopApp, generation: u64, plan: Option<VirtualDevicePlan>) -> Session {
    Session {
        generation,
        control: Arc::clone(&app.control),
        prompts: app.prompts.clone(),
        journal: app.journal.clone(),
        run_dir: app.run_dir.clone(),
        hooks: app.agent_hooks(),
        recordings: app.recordings(),
        source: app.source().map(|source| source.describe()),
        plan,
    }
}

/// Убирает экран и останавливает приложение; возвращает, что прошло не штатно.
pub(crate) fn stop_app(app: DesktopApp) -> Vec<String> {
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
    problems
}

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
