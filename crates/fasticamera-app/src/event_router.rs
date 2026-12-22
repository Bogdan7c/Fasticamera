//! Маршрутизатор событий оболочки — единственный получатель очереди `ShellEvent`.
//!
//! Composition root: решений фич здесь нет, только раздача событий владельцам.
//! * Состояние экрана ([`DisplayState`]): на переднем плане ли приложение, текущая surface,
//!   ориентация. В сессии 02 маршрутизатор — временный владелец surface (рендера ещё нет):
//!   он держит её и сразу подтверждает освобождение. В сессии 03 это место займёт рендер.
//! * Тепловые показания → [`ThermalPolicy`] (единственный владелец тепловых решений, V8).
//! * Наблюдающий smoke-сценарий (если запущен) получает сводку каждого события и тики.
//!
//! Работает в своём потоке; главный поток Android его никогда не ждёт.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use shell_contract::commands::CommandOutcome;
use shell_contract::commands::PlatformCommand;
use shell_contract::event::{ShellEvent, ShellEventKind};
use shell_contract::event_queue::{ReceiveError, ShellEventReceiver};
use shell_contract::motion::GyroRequest;
use shell_contract::thermal_policy::ThermalPolicy;
use shell_contract::time_source::SharedTimeSource;

use render_loop::mailbox::InboxDelivery;

use crate::app_settings::SettingsWiring;
use crate::camera_screen_config::CameraScreenConfig;
use crate::camera_screen_service::{CameraScreenService, ScreenEnvironment};
use crate::camera_service::{AppVisibility, CameraDispatch, CameraServices};
use crate::capture_backend::CaptureWiring;
use crate::gpu_services::GpuServices;
use crate::jni_boundary::run_guarded;
use crate::look_service::LookHandle;
use crate::render_route::RenderRoute;
use crate::result_echo::{EchoDue, ResultEcho};
use crate::result_line::{LogcatResultLineWriter, ResultLineWriter, ResultLines, emit_stage_line, format_result_lines};
use crate::saf_picker_broker::SafPickerBroker;
use crate::scenario::observing::{
    DisplayState, ObservedEvent, ObservingScenario, RepeatOutcome, ScenarioContext, ScenarioOutput, ScenarioStep,
    ShellServices, StageLine,
};
use crate::scenario::{ScenarioConfig, ScenarioOutcome, ScenarioReport};
use crate::text_input_broker::TextInputBroker;
use crate::video_recording::VideoInterruptSignal;

#[path = "event_router_pause.rs"]
mod pause;

use pause::{
    CameraPausePort, DeferredRelease, PauseCause, PauseSequencer, PauseStep, RecordingStateSource, ResumeAfterPause,
    ServiceRecordingPause,
};
pub use pause::{PauseSequenceConfig, PauseSequenceCounters};

/// Шаг таймера наблюдающих сценариев. Это не порог поведения, а точность их часов:
/// сценарии меряют секунды, 50 мс точности им достаточно.
pub const SCENARIO_TICK: Duration = Duration::from_millis(50);

/// Пишет стадии и итоги сценариев в logcat.
#[derive(Debug)]
pub struct LogcatScenarioOutput {
    /// Куда уходят строки итога: в бою logcat, в тестах — память.
    result_writer: Box<dyn ResultLineWriter>,
    /// Строки последнего выданного итога — для повторов (решение 58): logcat может их потерять.
    /// Хранятся готовыми целиком (одна строка или вся группа частей): формат передачи этому
    /// выводу неизвестен, повтор — ровно те же строки.
    last_result_lines: Option<ResultLines>,
}

impl LogcatScenarioOutput {
    /// Вывод с заданным приёмником строк итога (тесты подставляют запись в память).
    pub fn with_result_writer(result_writer: Box<dyn ResultLineWriter>) -> Self {
        Self {
            result_writer,
            last_result_lines: None,
        }
    }
}

impl Default for LogcatScenarioOutput {
    fn default() -> Self {
        Self::with_result_writer(Box::new(LogcatResultLineWriter))
    }
}

impl ScenarioOutput for LogcatScenarioOutput {
    fn stage(&mut self, line: StageLine) {
        emit_stage_line(&line);
    }

    fn result(&mut self, report: ScenarioReport) {
        let result_lines = format_result_lines(&report);
        result_lines.write_all_to(self.result_writer.as_mut());
        self.last_result_lines = Some(result_lines);
    }

    fn repeat_last_result(&mut self) -> RepeatOutcome {
        match &self.last_result_lines {
            Some(result_lines) => {
                result_lines.write_all_to(self.result_writer.as_mut());
                RepeatOutcome::Repeated
            }
            None => RepeatOutcome::NothingToRepeat,
        }
    }
}

/// Передаёт наблюдающие сценарии в поток маршрутизатора (из JNI-вызова `runScenario`).
#[derive(Clone)]
pub struct ScenarioStarter {
    sender: Sender<Box<dyn ObservingScenario>>,
}

impl ScenarioStarter {
    pub fn start(&self, scenario: Box<dyn ObservingScenario>) -> Result<(), String> {
        self.sender
            .send(scenario)
            .map_err(|_| "маршрутизатор событий не работает".to_owned())
    }
}

/// Что вошло в маршрутизатор.
pub struct RouterParts {
    pub events: ShellEventReceiver,
    pub services: ShellServices,
    pub thermal_policy: Arc<ThermalPolicy>,
    pub scenario_config: ScenarioConfig,
    pub gyro_request: GyroRequest,
    pub output: Box<dyn ScenarioOutput + Send>,
    /// Получатель surface и событий жизненного цикла.
    pub route: Box<dyn RenderRoute>,
    /// Что сценарии видят о GPU и рендере.
    pub gpu: GpuServices,
    /// Движок камеры и политика его жизненного цикла.
    pub camera: CameraServices,
    /// Экран камеры (сессия 12): включён ли и параметры его обвязки.
    pub camera_screen: CameraScreenConfig,
    /// Кто снимает для экрана: фейк по замыслу или готовый набор composition root (настоящая служба снимков,
    /// либо фейк-запасной с причиной).
    pub capture: CaptureWiring,
    /// Библиотека пресетов вида, открытая при старте процесса (`None` — сборка без хранилища пресетов).
    pub look: Option<LookHandle>,
    /// Настройки пользователя (`None` — сборка без хранилища настроек: ПК-сценарии и тесты).
    pub settings: Option<SettingsWiring>,
    /// Платформа RAW-сцен (sim-04): `None` — сцен нет (нет каталога в конфиге запуска, ПК-сценарии, тесты).
    pub scene_recording: Option<crate::scene_recording::SceneRecordingWiring>,
    /// Часы приложения: по ним принимаются все решения со сроком (пауза, восстановление экрана, повтор итога,
    /// сценарии). Темп тика при этом настоящий: маршрутизатор обязан жить и на стоящих часах.
    pub time: SharedTimeSource,
}

/// Итог одного шага маршрутизатора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterStep {
    Handled(ShellEventKind),
    Idle,
    /// Отправителей событий больше нет — маршрутизатору нечего делать.
    Stopped,
}

pub struct EventRouter {
    events: ShellEventReceiver,
    services: ShellServices,
    thermal_policy: Arc<ThermalPolicy>,
    scenario_config: ScenarioConfig,
    gyro_request: GyroRequest,
    output: Box<dyn ScenarioOutput + Send>,
    route: Box<dyn RenderRoute>,
    gpu: GpuServices,
    camera: CameraServices,
    /// Экран камеры: владелец установки/снятия и маршрутизации входа (`camera_screen_service`).
    camera_screen: CameraScreenService,
    display: DisplayState,
    arrivals: Receiver<Box<dyn ObservingScenario>>,
    active: Option<Box<dyn ObservingScenario>>,
    /// Повторы строки последнего итога (решение 58): logcat теряет строки во всплеске записи.
    result_echo: ResultEcho,
    /// Брокер запросов текста (решение 197): получает ответы диалога ввода. `None` — запросов текста нет.
    text_input: Option<TextInputBroker>,
    saf_picker: Option<SafPickerBroker>,
    /// Сигнал автосохранения активной видеозаписи при сворачивании (`A2`) или критическом тепле (`VD2`).
    video_interrupt: Option<VideoInterruptSignal>,
    /// Порядок паузы: сначала запись дописывается, потом камера уходит в фон (`event_router_pause.rs`).
    pause: PauseSequencer,
    /// Откуда порядок паузы узнаёт, дописан ли файл.
    recording_state: RecordingStateProbe,
    /// Журнал «чёрный ящик»: показания монитора нагрева (`thermal_changed`, `power_sample`). По умолчанию — пустышка.
    journal: crate::flight_recorder::ThermalJournal,
    /// Журнал «чёрный ящик» ЭТОГО приложения для рекордеров наблюдающих сценариев (E16): из него сценарий берёт журнал
    /// записи (sim-06: раньше — из среды процесса). По умолчанию — недоступный: записи сценариев идут без журнала.
    scenario_flight_recorder: crate::flight_recorder::FlightRecorderLink,
    /// Часы приложения (см. [`RouterParts::time`]).
    time: SharedTimeSource,
}

/// Источник состояния видеозаписи для порядка паузы.
enum RecordingStateProbe {
    /// Служба видеозаписи экрана камеры (продукт).
    CameraScreenService,
    /// Подставленный источник (тесты маршрутизатора с поддельным рекордером).
    #[cfg(test)]
    Injected(Arc<dyn RecordingStateSource + Send + Sync>),
}

impl RecordingStateProbe {
    /// Источник состояния записи: служба экрана камеры или подставленный.
    fn source<'a>(&'a self, camera_screen: &'a CameraScreenService) -> &'a dyn RecordingStateSource {
        match self {
            Self::CameraScreenService => camera_screen,
            #[cfg(test)]
            Self::Injected(source) => source.as_ref(),
        }
    }
}

impl EventRouter {
    pub fn new(parts: RouterParts) -> (Self, ScenarioStarter) {
        let (sender, arrivals) = channel();
        let result_echo = ResultEcho::new(parts.scenario_config.result_echo);
        let camera_screen = {
            let capture = parts.capture.into_backend(&parts.camera_screen);
            let service = CameraScreenService::with_capture(parts.camera_screen, capture);
            let service = match parts.look {
                Some(look) => service.with_look(look),
                None => service,
            };
            let service = match parts.settings {
                Some(settings) => service.with_settings(settings),
                None => service,
            };
            match parts.scene_recording {
                Some(scene) => service.with_scene_recording(scene),
                None => service,
            }
        };
        let video_interrupt = camera_screen.video_interrupt();
        let router = Self {
            events: parts.events,
            services: parts.services,
            thermal_policy: parts.thermal_policy,
            scenario_config: parts.scenario_config,
            gyro_request: parts.gyro_request,
            output: parts.output,
            route: parts.route,
            gpu: parts.gpu,
            camera: parts.camera,
            camera_screen,
            display: DisplayState::default(),
            arrivals,
            active: None,
            result_echo,
            text_input: None,
            saf_picker: None,
            video_interrupt: Some(video_interrupt),
            pause: PauseSequencer::new(PauseSequenceConfig::default()),
            recording_state: RecordingStateProbe::CameraScreenService,
            journal: crate::flight_recorder::ThermalJournal::default(),
            scenario_flight_recorder: crate::flight_recorder::FlightRecorderLink::unavailable(
                "журнал сценариям не подключён",
            ),
            time: parts.time,
        };
        (router, ScenarioStarter { sender })
    }

    /// Подключает сигнал аварийного сохранения видеозаписи (`A2` / `VD2`).
    #[must_use]
    pub fn with_video_interrupt(mut self, signal: VideoInterruptSignal) -> Self {
        self.set_video_interrupt(Some(signal));
        self
    }

    /// Устанавливает или снимает сигнал аварийного сохранения видеозаписи на лету.
    pub fn set_video_interrupt(&mut self, signal: Option<VideoInterruptSignal>) {
        self.video_interrupt = signal;
    }

    /// Задаёт настройки порядка паузы (срок ожидания финализации записи перед выпуском камеры).
    #[must_use]
    pub fn with_pause_sequence_config(mut self, config: PauseSequenceConfig) -> Self {
        self.pause = PauseSequencer::new(config);
        self
    }

    /// То же, что [`Self::with_pause_sequence_config`], для уже собранного маршрутизатора (тесты).
    #[cfg(test)]
    pub(crate) fn set_pause_sequence_config(&mut self, config: PauseSequenceConfig) {
        self.pause = PauseSequencer::new(config);
    }

    /// Подменяет источник состояния записи для порядка паузы (тесты без настоящей службы видеозаписи).
    #[cfg(test)]
    pub(crate) fn set_recording_state_source(&mut self, source: Arc<dyn RecordingStateSource + Send + Sync>) {
        self.recording_state = RecordingStateProbe::Injected(source);
    }

    /// Счётчики порядка паузы: причины пауз и как отпускалась камера.
    pub fn pause_sequence_counters(&self) -> PauseSequenceCounters {
        self.pause.counters()
    }

    /// Подключает журнал «чёрный ящик» для показаний тепла: голый приёмник (только `thermal_changed`) или
    /// `FlightRecorderLink::thermal_journal` (ещё и `power_sample`).
    #[must_use]
    pub fn with_journal_sink(mut self, sink: impl Into<crate::flight_recorder::ThermalJournal>) -> Self {
        self.set_journal_sink(sink);
        self
    }

    /// Подключает журнал приложения к рекордерам наблюдающих сценариев: запуск сценария с `-e flight_recorder on`
    /// снимает журнал записи без нажатий (E16). Без вызова — записи сценариев идут без журнала.
    #[must_use]
    pub fn with_scenario_flight_recorder(mut self, link: crate::flight_recorder::FlightRecorderLink) -> Self {
        self.scenario_flight_recorder = link;
        self
    }

    /// То же, что [`Self::with_journal_sink`], для уже собранного маршрутизатора (тесты).
    pub(crate) fn set_journal_sink(&mut self, sink: impl Into<crate::flight_recorder::ThermalJournal>) {
        self.journal = sink.into();
    }

    /// Подключает брокер запросов текста: ответы диалога (`ShellEvent::TextInput`) и отказы показа идут ему.
    #[must_use]
    pub fn with_text_input(mut self, broker: TextInputBroker) -> Self {
        self.set_text_input(broker);
        self
    }

    /// То же, что [`Self::with_text_input`], для уже собранного маршрутизатора (тесты).
    pub(crate) fn set_text_input(&mut self, broker: TextInputBroker) {
        // Экран просит имя через тот же брокер, ответы которого принимает маршрутизатор.
        self.camera_screen.set_text_input(broker.clone());
        self.text_input = Some(broker);
    }

    /// Подключает брокер SAF-пикера каталогов и USB OTG.
    #[must_use]
    pub fn with_saf_picker(mut self, broker: SafPickerBroker) -> Self {
        self.set_saf_picker(broker);
        self
    }

    pub(crate) fn set_saf_picker(&mut self, broker: SafPickerBroker) {
        self.camera_screen.set_saf_picker(broker.clone());
        self.saf_picker = Some(broker);
    }

    /// Подключает владельца раздачи сцен по сети: пауза и возврат приложения доходят до него через сервис экрана.
    #[must_use]
    pub fn with_scene_sharing(mut self, handle: crate::lan_sharing::SceneSharingHandle) -> Self {
        self.camera_screen.set_scene_sharing(handle);
        self
    }

    /// Ячейка, куда экран камеры кладёт свои ручки при установке (прогон сцены на ПК).
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub(crate) fn with_screen_remote(mut self, remote: crate::scene_replay::ScreenRemote) -> Self {
        self.camera_screen.set_remote(remote);
        self
    }

    /// Работает, пока живы отправители событий (на телефоне — весь процесс).
    pub fn run(mut self) {
        self.install_camera_screen();
        while self.step(SCENARIO_TICK) != RouterStep::Stopped {}
        tracing::info!(target: "fasticamera::router", "очередь событий закрыта, маршрутизатор остановлен");
    }

    /// Один шаг: принять новый сценарий, дождаться события (не дольше `wait`), дать тик.
    pub fn step(&mut self, wait: Duration) -> RouterStep {
        self.accept_new_scenario();
        let step = match self.events.recv_timeout(wait) {
            Ok(event) => {
                // Сценарий, запущенный до события, должен его увидеть (он мог прийти, пока ждали).
                self.accept_new_scenario();
                let observed = self.apply(event);
                self.drive_scenario(|scenario, context| scenario.on_event(observed, context));
                RouterStep::Handled(observed.kind)
            }
            Err(ReceiveError::Timeout) => RouterStep::Idle,
            Err(ReceiveError::SendersGone) => return RouterStep::Stopped,
        };
        self.drive_scenario(|scenario, context| scenario.on_tick(context));
        // Одно «сейчас» на тик: сроки всех решений ниже сверяются с одним моментом часов приложения.
        let now = self.time.instant();
        self.release_camera_after_recording_if_due(now);
        self.maintain_camera_screen(now);
        self.saf_picker.iter().for_each(|broker| _ = broker.redeliver_parked());
        self.repeat_result_if_due(now);
        step
    }

    /// Очередная копия строки последнего итога, если по расписанию пора (решение 58).
    fn repeat_result_if_due(&mut self, now: Instant) {
        if self.result_echo.take_due(now) != EchoDue::Repeat {
            return;
        }
        if self.output.repeat_last_result() == RepeatOutcome::NothingToRepeat {
            // Расписание взводится только после выдачи итога, так что сюда попасть нельзя;
            // если всё же попали — расписание неверно, громко и без повторов дальше.
            tracing::warn!(target: "fasticamera::router", "повтор итога запрошен, но итога ещё не было");
            self.result_echo.cancel();
        }
    }

    pub fn display(&self) -> &DisplayState {
        &self.display
    }

    /// Диагностика экрана камеры (для сценариев и тестов).
    pub fn camera_screen(&self) -> &CameraScreenService {
        &self.camera_screen
    }

    /// Ставит экран камеры поверх видоискателя (при запуске маршрутизатора). Решений о содержимом экрана здесь
    /// нет: это забота сервиса экрана.
    pub(crate) fn install_camera_screen(&mut self) {
        let environment = ScreenEnvironment {
            services: &self.services,
            gpu: &self.gpu,
            camera: &self.camera,
            orientation: self.display.orientation(),
            safe_area: self.display.safe_area(),
            time: &self.time,
        };
        self.camera_screen.install(&environment);
    }

    /// Тик экрана камеры: досылка долга разрыва касаний и переустановка экрана, снятого рендером.
    fn maintain_camera_screen(&mut self, now: Instant) {
        let environment = ScreenEnvironment {
            services: &self.services,
            gpu: &self.gpu,
            camera: &self.camera,
            orientation: self.display.orientation(),
            safe_area: self.display.safe_area(),
            time: &self.time,
        };
        self.camera_screen.maintain(now, &environment);
    }

    /// Применяет событие к состоянию и возвращает его сводку для сценария.
    fn apply(&mut self, event: ShellEvent) -> ObservedEvent {
        let observed = ObservedEvent::of(&event);
        log_event(&event);
        match event {
            ShellEvent::SurfaceCreated(surface) => {
                self.display.surface_created(surface.generation());
                let delivery = self.route.surface_created(surface);
                log_undelivered(delivery, "surface_created");
            }
            ShellEvent::SurfaceChanged { generation, size } => {
                self.display.surface_changed(generation, size);
                let delivery = self.route.surface_changed(generation, size);
                log_undelivered(delivery, "surface_changed");
            }
            ShellEvent::SurfaceDestroyed(request) => {
                self.display.release_surface(request.generation());
                // Квитанцию подтвердит получатель после того, как реально отпустит surface.
                let delivery = self.route.surface_destroyed(request);
                log_undelivered(delivery, "surface_destroyed");
            }
            ShellEvent::Resumed => {
                self.display.set_resumed(true);
                let delivery = self.route.resumed();
                log_undelivered(delivery, "resumed");
                // Камера, ждавшая финализации записи, так и не отпускалась — отпускать её уже не нужно.
                if self.pause.on_resumed() == ResumeAfterPause::DeferredReleaseCancelled {
                    tracing::info!(target: "fasticamera::router", "возврат до финализации записи: камера не отпускалась");
                }
                log_camera_dispatch(self.camera.app_resumed(), "resumed");
                // Служба видеозаписи снова на переднем плане: разрешает старт и перепроверяет носитель.
                self.camera_screen.app_resumed();
            }
            ShellEvent::Paused => self.on_paused(),
            ShellEvent::ThermalStatus(reading) => {
                if reading.status >= shell_contract::thermal::ThermalStatus::Critical
                    && let Some(signal) = &self.video_interrupt
                {
                    signal.request_stop(video_contract::VideoStopReason::ThermalCriticalFinalized);
                }
                // `thermal_changed` — только на смену уровня: прежнее показание держит политика, читаем ДО `observe`.
                self.journal
                    .note_reading(self.thermal_policy.latest_reading(), &reading);
                self.thermal_policy.observe(reading);
            }
            ShellEvent::DeviceOrientation(orientation) => {
                self.display.set_orientation(orientation);
                self.camera_screen.route_orientation(orientation);
            }
            // Касания и клавиши идут экрану камеры (на поток рендера — через ограниченный канал, без ожиданий).
            ShellEvent::Touch(sample) => self.camera_screen.route_touch(sample),
            ShellEvent::TouchGap { .. } => self.camera_screen.route_touch_gap(),
            ShellEvent::HardwareKey(key) => self.camera_screen.route_hardware_key(key),
            ShellEvent::SystemGestureZones(zones) => self.camera_screen.route_system_gesture_zones(zones),
            ShellEvent::SafeArea(insets) => {
                self.display.set_safe_area(insets);
                self.camera_screen.route_safe_area(insets);
            }
            // Ответ диалога ввода текста отдаём брокеру: он сверит номер запроса и передаст приёмнику.
            ShellEvent::TextInput(result) => match &self.text_input {
                Some(broker) => {
                    broker.deliver_platform_result(result);
                }
                None => {
                    tracing::warn!(target: "fasticamera::router", id = result.id.0, "ответ диалога ввода текста без брокера")
                }
            },
            // Платформа не смогла показать диалог: открытый запрос не должен висеть без ответа.
            ShellEvent::PlatformCommandFailed(failure) if failure.command == PlatformCommand::RequestTextInput => {
                if let Some(broker) = &self.text_input {
                    broker.platform_refused();
                }
            }
            ShellEvent::SafDirectoryPicked(result) => match &self.saf_picker {
                Some(broker) => {
                    broker.deliver_platform_result(result);
                }
                None => {
                    tracing::warn!(target: "fasticamera::router", id = result.id.0, "ответ SAF-пикера без брокера")
                }
            },
            ShellEvent::PlatformCommandFailed(failure)
                if failure.command == PlatformCommand::RequestSafDirectoryTree =>
            {
                if let Some(broker) = &self.saf_picker {
                    broker.platform_refused();
                }
            }
            ShellEvent::CameraPermission(_) | ShellEvent::AudioPermission(_) | ShellEvent::PlatformCommandFailed(_) => {
            }
        }
        observed
    }

    /// Activity ушла с переднего плана. Порядок — инвариант: (1) настройки на диск; (2) запись просится остановиться
    /// и дописать файл; (3) только потом камера уходит в фон (сразу или после финализации, `event_router_pause.rs`).
    fn on_paused(&mut self) {
        self.display.set_resumed(false);
        let delivery = self.route.paused();
        log_undelivered(delivery, "paused");
        // Процесс в фоне могут убить: правка настроек, ждущая паузу записи, уходит на диск сейчас.
        self.camera_screen.app_paused();
        let cause = self.pause_cause();
        let recording = ServiceRecordingPause {
            signal: self.video_interrupt.as_ref(),
            state: self.recording_state.source(&self.camera_screen),
        };
        match self
            .pause
            .on_paused(cause, self.time.instant(), &recording, &self.camera)
        {
            PauseStep::CameraReleased(dispatch) => log_camera_dispatch(dispatch, "paused"),
            PauseStep::ReleaseDeferredUntilRecordingSettles => {}
        }
    }

    /// Причина паузы: открытый запрос нашего SAF-пикера значит, что Activity закрыл он.
    /// Брокер записывает открытый запрос под замком раньше, чем платформа успевает открыть пикер.
    fn pause_cause(&self) -> PauseCause {
        match self.saf_picker.as_ref().and_then(SafPickerBroker::in_flight_request) {
            Some(request) => PauseCause::OwnSafPicker { request },
            None => PauseCause::LeftForeground,
        }
    }

    /// Отложенный выпуск камеры: запись дописана или срок вышел.
    fn release_camera_after_recording_if_due(&mut self, now: Instant) {
        let recording = ServiceRecordingPause {
            signal: self.video_interrupt.as_ref(),
            state: self.recording_state.source(&self.camera_screen),
        };
        match self.pause.on_tick(now, &recording, &self.camera) {
            Some(DeferredRelease::RecordingSettled(dispatch)) => {
                log_camera_dispatch(dispatch, "paused_after_recording")
            }
            Some(DeferredRelease::GraceExpired(dispatch)) => log_camera_dispatch(dispatch, "paused_after_grace"),
            None => {}
        }
    }

    fn accept_new_scenario(&mut self) {
        let scenario = match self.arrivals.try_recv() {
            Ok(scenario) => scenario,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return,
        };
        if let Some(previous) = self.active.take() {
            // Новый запуск вытесняет незавершённый — у старого честный итог, а не тишина.
            self.finish(
                previous.name(),
                ScenarioOutcome::Failed {
                    error: format!("сценарий вытеснен новым запуском ({})", scenario.name()),
                },
            );
        }
        // Экран камеры уступает место сценарию (если тот не просит его оставить); вернётся в `finish`.
        self.camera_screen.suspend_for_scenario(
            scenario.name(),
            scenario.camera_screen_policy_for(&self.camera),
            &self.gpu,
        );
        // Повторы прежнего итога (и только что выданного «вытеснен») больше не нужны: скрипт уже
        // ждёт новый сценарий, и копия чужого итога не должна ему попасться.
        self.result_echo.cancel();
        tracing::info!(target: "fasticamera::router", scenario = scenario.name(), "наблюдающий сценарий запущен");
        self.active = Some(scenario);
        self.drive_scenario(|scenario, context| scenario.start(context));
    }

    /// Вызывает активный сценарий с контекстом; завершившийся пишет итог и снимается.
    fn drive_scenario(
        &mut self,
        call: impl FnOnce(&mut dyn ObservingScenario, &mut ScenarioContext<'_>) -> ScenarioStep,
    ) {
        let Some(mut scenario) = self.active.take() else {
            return;
        };
        let name = scenario.name();
        let mut context = ScenarioContext::new(
            &self.services,
            &self.display,
            &self.thermal_policy,
            &self.scenario_config,
            &self.gpu,
            &self.camera,
            &self.camera_screen,
            &self.scenario_flight_recorder,
            self.gyro_request,
            &self.time,
            self.output.as_mut(),
            name,
        );
        // Паника сценария не должна убить маршрутизатор: тогда умерла бы вся обработка событий
        // (surface не подтверждалась бы, тепло не доходило бы до политики). Сценарий снимается
        // с честным итогом `panicked`, маршрутизатор работает дальше.
        match run_guarded(|| call(scenario.as_mut(), &mut context)) {
            Ok(ScenarioStep::Continue) => self.active = Some(scenario),
            Ok(ScenarioStep::Finished(outcome)) => self.finish(name, outcome),
            Err(panic) => {
                tracing::error!(target: "fasticamera::router", scenario = name, "сценарий запаниковал и снят");
                self.finish(name, ScenarioOutcome::Panicked { panic });
            }
        }
    }

    /// Любой конец сценария (успех, провал, вытеснение другим, паника, дедлайн) проходит здесь, поэтому
    /// именно здесь политика камеры возвращается к умолчанию, а камера, которую открывал сценарий,
    /// закрывается, а тронутые сценарием настройки рендера возвращаются. Делается ДО строки результата:
    /// скрипт, увидев результат, застаёт камеру и рендер в штатном состоянии.
    fn finish(&mut self, name: &'static str, outcome: ScenarioOutcome) {
        let visibility = if self.display.is_resumed() {
            AppVisibility::Foreground
        } else {
            AppVisibility::Background
        };
        let effects = self.camera.scenario_ended(visibility);
        if let Some(dispatch) = effects.close_claimed_camera {
            log_camera_dispatch(dispatch, "scenario_ended_close");
        }
        if let Some(dispatch) = effects.release_after_hold {
            log_camera_dispatch(dispatch, "scenario_ended_release_after_hold");
        }
        // Настройки рендера, которые сценарий менял (рисовальщик, стадии ISP, стенд, линия кадра,
        // частота экрана), возвращаются к штатным — тоже при любом конце сценария.
        let restored = self.gpu.render_scenario_ended(self.services.commands.as_ref());
        if !restored.is_empty() {
            tracing::info!(target: "fasticamera::router", scenario = name, ?restored, "настройки рендера возвращены");
        }
        // Экран камеры возвращается ПОСЛЕ возврата рендера: `render_scenario_ended` снял источник сценария (`glass`),
        // и порядок команд в ящике рендера — «снять источник сценария, поставить свежий экран».
        let environment = ScreenEnvironment {
            services: &self.services,
            gpu: &self.gpu,
            camera: &self.camera,
            orientation: self.display.orientation(),
            safe_area: self.display.safe_area(),
            time: &self.time,
        };
        self.camera_screen.resume_after_scenario(&environment);
        // Подсказка владельцу — состояние на экране, а не импульс: при любом конце сценария (в том числе
        // ошибке, таймауте, вытеснении и панике) она обязана исчезнуть, иначе «ЩЁЛКНИ ЛАМПОЙ» повисла бы навсегда.
        self.clear_operator_prompt(name);
        self.output.result(ScenarioReport {
            scenario: name.to_owned(),
            outcome,
        });
        self.result_echo.arm(self.time.instant());
    }
}

impl EventRouter {
    /// Снимает подсказку владельцу. Отказ не молчит: переполненная очередь оставила бы подсказку на экране.
    fn clear_operator_prompt(&self, scenario: &'static str) {
        match self.services.operator_prompt.clear() {
            CommandOutcome::Queued => {}
            // Activity уже нет — снимать нечего.
            CommandOutcome::NotAttached => {
                tracing::debug!(target: "fasticamera::router", scenario, "подсказка не снята: Activity не подключена");
            }
            CommandOutcome::Backpressure => {
                tracing::warn!(target: "fasticamera::router", scenario, "очередь команд полна: подсказка владельцу могла остаться на экране");
            }
        }
    }
}

/// Служба видеозаписи экрана камеры сообщает состояние записи для порядка паузы: камера отпускается, когда файл
/// дописан (`Idle`), а не сразу после просьбы остановиться.
impl RecordingStateSource for CameraScreenService {
    fn recording_state(&self) -> video_contract::RecordingState {
        self.video_recording_state()
    }

    fn video_preview_hold(&self) -> crate::video_control::PreviewHold {
        CameraScreenService::video_preview_hold(self)
    }

    fn own_stop_signal(&self) -> VideoInterruptSignal {
        self.video_interrupt()
    }
}

impl CameraPausePort for CameraServices {
    fn release_for_pause(&self) -> CameraDispatch {
        self.app_paused()
    }
}

/// Поток рендера уже завершён: событие потеряно (для `surface_destroyed` квитанция уничтожена,
/// и оболочка сразу увидит `DroppedWithoutConfirmation`). Громко, но маршрутизатор живёт дальше.
fn log_undelivered(delivery: InboxDelivery, event: &'static str) {
    if delivery == InboxDelivery::ReceiverGone {
        tracing::error!(target: "fasticamera::router", event, "поток рендера не принимает события");
    }
}

/// Команда жизненного цикла не дошла до движка камеры: громко, но маршрутизатор живёт дальше.
/// Счётчики отказов ведёт сам сервис камеры.
fn log_camera_dispatch(dispatch: CameraDispatch, event: &'static str) {
    match dispatch {
        CameraDispatch::Sent(_) | CameraDispatch::KeptOpenByPolicy => {}
        CameraDispatch::EngineUnavailable => {
            tracing::debug!(target: "fasticamera::router", event, "движка камеры нет: команда не отправлена");
        }
        CameraDispatch::Rejected(rejected) => {
            tracing::error!(target: "fasticamera::router", event, %rejected, "движок камеры не принял команду");
        }
    }
}

fn log_event(event: &ShellEvent) {
    let kind = event.kind().name();
    match event {
        // Частые события — только на trace, чтобы не забивать буфер logcat (256 КиБ).
        ShellEvent::Touch(_) | ShellEvent::ThermalStatus(_) | ShellEvent::DeviceOrientation(_) => {
            tracing::trace!(target: "fasticamera::router", event = kind, "событие оболочки");
        }
        _ => tracing::debug!(target: "fasticamera::router", event = kind, "событие оболочки"),
    }
}

#[cfg(test)]
#[path = "event_router_tests.rs"]
mod tests;
