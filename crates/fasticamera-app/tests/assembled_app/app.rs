//! Запуск приложения теста: то, что на телефоне делает вход JNI, — конфиг, папка, журнал, сборка — и управление им.
//!
//! Тест ходит ровно тем же путём, что телефон: оболочка шлёт события в очередь, сценарий отдаётся стартёру
//! `AssembledApp`, итог читается из вывода сценариев. Ничего из собранного (рекордер, рендер, камера) напрямую не
//! вызывается.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use app_config::{LegacyWhiteSource, SettingsStore};
use fasticamera::app_assembly::{AppLaunch, AssembledApp, AssemblyError, LaunchLook, assemble_app};
use fasticamera::app_directory::AppDirectory;
use fasticamera::flight_recorder::{FlightRecorder, RecorderIdentity};
use fasticamera::runtime_config::RuntimeConfig;
use fasticamera::scenario::Scenario;
use settings_contract::SettingChange;
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::SendOutcome;
use shell_contract::surface::{SurfaceGeneration, SurfaceSize};
use shell_contract::time_source::{SharedTimeSource, SystemTimeSource};
use video_contract::{AudioFormatKind, PcmBitDepth};

use super::config::ConfigSpec;
use super::headless_surface::headless_surface;
use super::hevc::HevcClip;
use super::output::ReportJson;
use super::platform::{PlatformHandles, PlatformOptions, pc_platform};
use super::scratch::Scratch;

use std::sync::Arc;

/// Размер экрана телефона (OnePlus 11): портретный, как у владельца. Экран камеры рассчитан на такой.
pub const PHONE_SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};
/// Поколение поверхности экрана в приложении теста.
const SCREEN_SURFACE_GENERATION: u64 = 1;
/// Сколько ждём конца маршрутизатора при остановке приложения.
const ROUTER_EXIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Чем отличается одно приложение теста от другого.
pub struct AppSpec {
    pub config: ConfigSpec,
    pub shell_refusal: Option<String>,
    pub clip: Arc<HevcClip>,
    /// Звук записи пользователя: `WAV/LPCM` (контейнер `.mov`, файл пишет Rust-муксер продукта) с этой разрядностью.
    /// Выбор кладётся в `settings.json` до сборки, как делает человек в настройках.
    pub wav_bit_depth: PcmBitDepth,
}

/// Запущенное приложение теста вместе со всем, что нужно для проверок.
pub struct LaunchedApp {
    pub app: Option<AssembledApp>,
    pub handles: PlatformHandles,
    /// Рабочая папка приложения живёт, пока жив `LaunchedApp`: тест успевает прочитать файлы после остановки.
    _workspace: Scratch,
    pub app_directory: PathBuf,
    pub journal_directory: PathBuf,
    pub video_directory: PathBuf,
    /// Владелец жизни журнала: без него журнал перестанет писать.
    _flight_recorder: FlightRecorder,
}

/// Сборка отказала: ошибка и всё, что осталось тесту от платформы (обращения к частям, счётчики).
pub struct FailedLaunch {
    pub error: AssemblyError,
    pub handles: PlatformHandles,
    pub video_directory: PathBuf,
    /// Рабочая папка живёт, пока тест проверяет, что в ней ничего не появилось.
    _workspace: Scratch,
}

/// Собирает приложение из ПК-платформы тем же `assemble_app`, что и телефон.
pub fn launch_pc_app(label: &str, spec: AppSpec) -> Result<LaunchedApp, Box<FailedLaunch>> {
    launch_pc_app_with_time(label, spec, SystemTimeSource::shared())
}

/// То же с заданными часами приложения: ими же метят кадры подставные камера, кодер и экран.
pub fn launch_pc_app_with_time(
    label: &str,
    spec: AppSpec,
    time: SharedTimeSource,
) -> Result<LaunchedApp, Box<FailedLaunch>> {
    let workspace = Scratch::new(label);
    let app_directory_path = workspace.subdirectory("app");
    let video_directory = workspace.subdirectory("video");
    let journal_directory = workspace.subdirectory("journal");
    // Журнал включён всегда: он — главное доказательство того, что прошло через приложение.
    let config_spec = spec.config.with_journal_directory(&journal_directory);
    let config_text = config_spec.json_text();
    let config = config_spec.parse();
    choose_wav_audio_in_settings(&app_directory_path, &config, spec.wav_bit_depth);
    let app_directory = AppDirectory::new(app_directory_path.to_string_lossy().into_owned())
        .expect("папка приложения существует и абсолютна");
    // Журнал создаётся так же, как на телефоне при `initialize`: по секции конфига, с подписью модели телефона.
    let flight_recorder = FlightRecorder::start(config.flight_recorder(), RecorderIdentity::from_config(&config));
    let (platform, handles) = pc_platform(PlatformOptions {
        video_output_directory: video_directory.clone(),
        clip: spec.clip,
        shell_refusal: spec.shell_refusal,
        time,
    });
    let assembled = assemble_app(
        AppLaunch {
            config: &config,
            launch_config_text: Some(&config_text),
            app_directory: &app_directory,
            flight_recorder: flight_recorder.link().clone(),
            look: LaunchLook::FromLibrary,
        },
        platform,
    );
    let app = match assembled {
        Ok(app) => app,
        Err(error) => {
            return Err(Box::new(FailedLaunch {
                error,
                handles,
                video_directory,
                _workspace: workspace,
            }));
        }
    };
    Ok(LaunchedApp {
        app: Some(app),
        handles,
        _workspace: workspace,
        app_directory: app_directory_path,
        journal_directory,
        video_directory,
        _flight_recorder: flight_recorder,
    })
}

/// Записывает в `settings.json` выбор человека «звук WAV»: приложение прочтёт его при сборке, как читает на телефоне.
fn choose_wav_audio_in_settings(app_directory: &Path, config: &RuntimeConfig, bit_depth: PcmBitDepth) {
    let opened = SettingsStore::open(
        app_directory,
        config.app_config(),
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("хранилище настроек открывается");
    for change in [
        SettingChange::VideoAudioFormatKind(AudioFormatKind::WavLpcm),
        SettingChange::VideoWavBitDepth(bit_depth),
    ] {
        let outcome = opened.store.apply(change.clone());
        assert!(
            !matches!(outcome, app_config::ChangeOutcome::Rejected(_)),
            "изменение {change:?} принято хранилищем: {outcome:?}"
        );
    }
    assert_eq!(
        opened.store.flush(),
        app_config::FlushOutcome::Completed,
        "настройки записаны на диск до запуска приложения"
    );
}

impl Drop for LaunchedApp {
    /// Если тест упал до `shut_down`, поток оператора камеры всё равно не должен дожить до следующего GPU-теста.
    fn drop(&mut self) {
        self.handles.operator.stop_and_join();
    }
}

impl LaunchedApp {
    /// Причина, по которой GPU не поднялся (`None` — поднялся).
    pub fn gpu_failure(&self) -> Option<String> {
        self.handles.display.gpu_failure()
    }

    fn send(&self, event: ShellEvent) {
        let sender = self.handles.events.as_ref().expect("очередь событий открыта");
        assert_eq!(
            sender.send(event),
            SendOutcome::Delivered,
            "событие оболочки принято очередью"
        );
    }

    /// Экран «появился»: поверхность, её размер, возобновление. Те же события шлёт Android при открытии Activity.
    pub fn show_screen(&self) {
        self.send(ShellEvent::SurfaceCreated(headless_surface(SCREEN_SURFACE_GENERATION)));
        self.send(ShellEvent::SurfaceChanged {
            generation: SurfaceGeneration::new(SCREEN_SURFACE_GENERATION),
            size: PHONE_SURFACE,
        });
        self.send(ShellEvent::Resumed);
    }

    /// Передаёт сценарий маршрутизатору приложения.
    pub fn start_scenario(&self, name: &str) {
        let scenario = Scenario::parse(name)
            .expect("сценарий известен")
            .observing()
            .expect("сценарий наблюдающий");
        self.app
            .as_ref()
            .expect("приложение собрано")
            .start_observing(scenario)
            .expect("маршрутизатор принял сценарий");
    }

    /// Ждёт итог сценария.
    pub fn wait_scenario_result(&self, timeout: Duration) -> ReportJson {
        self.handles
            .output
            .wait_result(timeout)
            .unwrap_or_else(|reason| panic!("{reason}"))
    }

    /// Останавливает приложение, как закрытие Activity: камера «выключается», очередь событий закрывается,
    /// маршрутизатор кончается и отпускает рендер, камеру и экран. Возвращает `Err`, если маршрутизатор завис.
    pub fn shut_down(&mut self) -> Result<(), String> {
        self.handles.operator.stop_and_join();
        // Отправитель очереди — единственный держатель маршрутизатора: закрываем его.
        self.handles.events = None;
        let Some(app) = self.app.take() else {
            return Ok(());
        };
        // Ожидание конца маршрутизатора на отдельном потоке: зависание не должно повесить весь тестовый процесс.
        let (done_sender, done_receiver) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _receiver_gone = done_sender.send(app.wait_for_router_exit());
        });
        match done_receiver.recv_timeout(ROUTER_EXIT_TIMEOUT) {
            Ok(Ok(())) => {
                waiter.join().map_err(|_| "поток ожидания упал".to_owned())?;
                Ok(())
            }
            Ok(Err(lost)) => Err(format!("маршрутизатор не вернулся штатно: {lost}")),
            Err(_timeout) => Err(format!("маршрутизатор не кончился за {ROUTER_EXIT_TIMEOUT:?}")),
        }
    }
}
