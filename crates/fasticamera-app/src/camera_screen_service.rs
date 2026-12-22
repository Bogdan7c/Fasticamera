//! Сервис экрана камеры на стороне маршрутизатора (сессия 12): установка, снятие, маршрутизация входа, диагностика.
//!
//! # Роли
//! * ВЛАДЕЕТ жизненным циклом экрана: когда источник UI поставлен на поток рендера, а когда снят;
//! * принимает от маршрутизатора касания, клавиши и ориентацию и кладёт их в канал входа
//!   ([`crate::camera_screen_input`]); если экрана нет — отбрасывает со счётчиком;
//! * собирает источник ([`CameraScreenSource`]) из сервисов оболочки, камеры и рендера;
//! * отдаёт сценариям только диагностику (чтение), а не управление экраном.
//!
//! # Жизненный цикл
//! ```text
//!  NotInstalledYet ──install──▶ Installed ──suspend_for_scenario──▶ SuspendedForScenario
//!                                  ▲                                        │
//!                                  └─────────── resume_after_scenario ◀─────┘
//! ```
//! * `install` — при запуске маршрутизатора (постоянная установка, БЕЗ учёта сценария: см.
//!   `GpuServices::install_product_ui_overlay`);
//! * на время ЛЮБОГО сценария, кроме объявившего [`CameraScreenPolicy::KeepRunning`], экран снимается:
//!   прежние телефонные эталоны (`glass`, `viewfinder`, `3a`, скриншоты) остаются сравнимыми;
//! * в `EventRouter::finish` экран ставится ЗАНОВО (свежий `CameraScreen`; состояние экрана между сценариями
//!   не сохраняется). Сценарий `glass` ставит свой источник — после его конца рендер снимает его, и экран возвращается.
//!
//! # Рендер снял экран сам
//! Рендер вправе снять источник без ведома сервиса (паника источника, отказ создания рендера UI): получатель
//! канала входа уничтожается ([`ReceiverState::Gone`]). Сервис проверяет это на каждом тике маршрутизатора
//! ([`CameraScreenService::maintain`]), переходит в явный статус [`CameraScreenStatus::DroppedByRenderer`] и через
//! паузу из конфига ставит СВЕЖИЙ экран. Попытки ограничены (`camera_screen.reinstall`); после исчерпания
//! статус [`CameraScreenStatus::ReinstallExhausted`] (отказ) — вечный цикл «упал — поставил» батарею не жжёт.
//! Тот же тик досылает долг разрыва касаний ([`CameraScreenService::maintain`], см. `camera_screen_input`).
//!
//! Остальные исходы ([`CameraScreenStatus`]) — явные: `Disabled` (выключен конфигом), `BuildFailed`,
//! `RenderUnavailable` (GPU не поднялся — запасной путь `HoldAndConfirmRoute`), `RenderGone`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_screen::shutter::ShotRequest;
use camera_screen::{CameraScreen, ScreenAction, ScreenBuildError, ScreenTouch};
use shell_contract::commands::CommandOutcome;
use shell_contract::hardware_key::HardwareKeyEvent;
use shell_contract::motion::{MotionSource, OrientationSubscription};
use shell_contract::orientation::DeviceOrientation;
use shell_contract::safe_area::SafeAreaInsets;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::system_gesture::SystemGestureZones;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::touch::TouchSample;

use crate::app_settings::SettingsWiring;
use crate::app_settings::engine_port::settings_engine_port;
use crate::camera_screen_config::CameraScreenConfig;
use crate::camera_screen_effects::{
    AbsentCameraPort, CameraIntentPort, EffectExecutor, EffectTargets, HandleCameraPort,
};
use crate::camera_screen_facts::{AbsentEngineFactsSource, CameraFactsSource, EngineFactsSource};
use crate::camera_screen_gravity::start_gravity_feed;
use crate::camera_screen_input::{
    InputDelivery, ReceiverState, ScreenInputInjector, ScreenInputSender, ScreenInputStats, screen_input_channel,
    volume_key_action,
};
use crate::camera_screen_saf_effects::SafResultToScreen;
use crate::camera_screen_source::{CameraScreenSource, GravityLink, ScreenBoard, ScreenReport, ScreenSourceParts};
use crate::camera_service::CameraServices;
use crate::capture_backend::{CaptureBackend, CaptureDiagnostics};
use crate::gpu_services::{GpuServices, RenderObservation};
use crate::horizon_facts::HorizonFactsWatcher;
use crate::look_facts::{LookFactsCatalog, LookFactsSource};
use crate::look_service::LookHandle;
use crate::look_white_stops::LookWhiteStopsWatcher;
use crate::saf_picker_broker::SafPickerBroker;
use crate::scenario::observing::ShellServices;
use crate::scene_recording::SceneRecordingWiring;
use crate::scope_labels::ScopeLabelsWatcher;
use crate::still_phase_log::{PhaseBatch, PhaseCursor};
use crate::text_effects::TextResultToScreen;
use crate::text_input_broker::TextInputBroker;
use crate::video_recording::VideoInterruptSignal;
use crate::viewfinder_control::ControlDelivery;

#[path = "camera_screen_service_diagnostics.rs"]
mod diagnostics;
#[path = "camera_screen_service_edges.rs"]
mod edges;
#[cfg(not(target_os = "android"))]
#[path = "camera_screen_service_remote.rs"]
mod remote;
#[path = "camera_screen_service_scene.rs"]
mod scene;
#[path = "camera_screen_service_settings.rs"]
mod settings;
#[path = "camera_screen_service_sharing.rs"]
mod sharing;
#[path = "camera_screen_service_video.rs"]
mod video;

pub use settings::ScenarioSettingOutcome;

const LOG_TARGET: &str = "fasticamera::camera_screen";

/// Причина снятия экрана рендером: последняя ошибка UI-прохода из диагностики рендера, если она доступна.
fn renderer_drop_reason(gpu: &GpuServices) -> String {
    const UNKNOWN: &str = "причина не сообщена рендером";
    match gpu.render.observe() {
        RenderObservation::Live { status, .. } => status
            .backend
            .viewfinder
            .and_then(|viewfinder| viewfinder.ui_overlay.last_error)
            .unwrap_or_else(|| UNKNOWN.to_owned()),
        RenderObservation::Unavailable { reason } => format!("рендер недоступен: {reason}"),
    }
}

/// Что сценарий хочет от экрана на время своей работы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraScreenPolicy {
    /// Экран снимается на время сценария (по умолчанию: сценарии меряют и снимают «чистый» видоискатель).
    #[default]
    SuspendForScenario,
    /// Экран остаётся на месте и продолжает получать вход (сценарий `zoom`, проверяющий объективы на экране).
    KeepRunning,
    /// Как [`CameraScreenPolicy::KeepRunning`], но снимки на время сценария идут в фейк: сценарий жмёт затвор ради
    /// проверки экрана (сценарий `screen`), и файлы в галерее владельца ему не нужны. После сценария — снова
    /// настоящие (`resume_after_scenario`).
    KeepRunningWithFakeCapture,
}

impl CameraScreenPolicy {
    /// Остаётся ли экран на месте на время сценария.
    pub fn keeps_screen(self) -> bool {
        match self {
            Self::SuspendForScenario => false,
            Self::KeepRunning | Self::KeepRunningWithFakeCapture => true,
        }
    }

    /// Нужно ли на время сценария заменить настоящие снимки фейком.
    pub fn wants_fake_capture(self) -> bool {
        matches!(self, Self::KeepRunningWithFakeCapture)
    }
}

/// Состояние экрана. Не `bool`: «выключен», «не собран», «нет рендера» и «снят на сценарий» — разные ответы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraScreenStatus {
    /// Экран выключен конфигом (`camera_screen.enabled = false`).
    Disabled,
    /// Установка ещё не запрашивалась (маршрутизатор не запущен).
    NotInstalledYet,
    /// Источник отправлен в ящик потока рендера. Применил ли его рендер, видно в `UiOverlayDiagnostics`.
    Installed,
    /// Экран снят на время сценария; после его конца будет поставлен заново.
    SuspendedForScenario { scenario: &'static str },
    /// Экран не собран (неверный конфиг или токены).
    BuildFailed { error: String },
    /// Рендер не поднимался (GPU или vsync): экрана нет, касания отбрасываются со счётчиком.
    RenderUnavailable { reason: String },
    /// Поток рендера уже завершён: источник потерян.
    RenderGone,
    /// Рендер снял источник экрана сам (паника, отказ создания рендера UI); свежий экран будет поставлен
    /// после паузы. `attempt` — номер ближайшей попытки переустановки (с 1).
    DroppedByRenderer { reason: String, attempt: u32 },
    /// Рендер снимал экран столько раз подряд, что попытки (`camera_screen.reinstall.max_attempts`) исчерпаны:
    /// экрана нет до следующего сценария или перезапуска. Явный отказ, а не молчаливая пропажа.
    ReinstallExhausted { reason: String, attempts: u32 },
}

impl CameraScreenStatus {
    /// Принимает ли экран вход сейчас.
    pub fn is_installed(&self) -> bool {
        matches!(self, Self::Installed)
    }
}

/// Сколько входа отброшено, потому что экрана не было (по статусу видно, почему).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DroppedInputCounters {
    pub touches: u64,
    /// Клавиши и ориентация.
    pub actions: u64,
}

/// Счётчики восстановления экрана после снятия его рендером.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryCounters {
    /// Сколько раз рендер снял экран сам.
    pub renderer_drops: u64,
    /// Сколько раз экран поставлен заново после такого снятия (успешная доставка в рендер).
    pub reinstalls: u64,
    /// Сколько раз попытки исчерпались (статус `ReinstallExhausted`).
    pub exhausted: u64,
}

/// Учёт текущей серии падений (сбрасывается началом сценария и «здоровой» жизнью экрана).
#[derive(Debug, Default)]
struct RecoveryPlan {
    /// Сколько раз подряд рендер снимал экран, не дав ему «здоровой» жизни.
    consecutive_drops: u32,
    /// Когда можно ставить свежий экран; `None` — ничего не запланировано.
    retry_at: Option<Instant>,
    /// Когда последний раз экран был поставлен (для «здоровой» жизни).
    installed_at: Option<Instant>,
}

/// Сервисы окружения, из которых собирается экран (маршрутизатор передаёт ссылки на свои поля).
pub struct ScreenEnvironment<'a> {
    pub services: &'a ShellServices,
    pub gpu: &'a GpuServices,
    pub camera: &'a CameraServices,
    /// Известная маршрутизатору ориентация телефона: экран узнаёт её сразу при установке.
    pub orientation: Option<DeviceOrientation>,
    /// Известная безопасная зона: свежий экран сразу строит раскладку внутри неё.
    pub safe_area: SafeAreaInsets,
    /// Часы приложения: моменты установки экрана и службы видеозаписи, которую экран поднимает.
    pub time: &'a SharedTimeSource,
}

/// Установленный экран: писатель канала входа и датчик ориентации на его жизнь.
struct InstalledScreen {
    sender: ScreenInputSender,
    /// Держится ради побочного эффекта (RAII): пока экран стоит, классификатор оболочки шлёт
    /// `ShellEvent::DeviceOrientation`, маршрутизатор пересылает его экрану (`route_orientation`), значки
    /// поворачиваются. Экран снят (сценарий, паника источника) — подписка сброшена и датчик свободен: `motion`
    /// занимает его сам. Без подписки событий ориентации в продукте не было вовсе (дефект 12b).
    _orientation_sensor: OrientationSensor,
}

/// Датчик ориентации экрана: работает или недоступен (причина уже в логе, экран живёт с портретными значками).
enum OrientationSensor {
    Running(#[expect(dead_code, reason = "держится ради RAII: сброс останавливает датчик")] OrientationSubscription),
    Unavailable,
}

impl OrientationSensor {
    /// Запуск датчика; отказ — предупреждение в лог и явное «недоступен», а не молчание.
    fn start(motion: &dyn MotionSource) -> Self {
        match motion.start_orientation() {
            Ok(subscription) => Self::Running(subscription),
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "датчик ориентации недоступен: значки экрана не повернутся");
                Self::Unavailable
            }
        }
    }
}

/// Звук затвора «звука нет»: честная заглушка до подключения платформенного `MediaActionSound` (его делает
/// оболочка, главный агент подставляет вместо этой заглушки). Запросы звука не теряются молча: считаются,
/// а ответ — `NotAttached` («играть некому»), поэтому исполнитель эффектов ведёт свой счётчик отказов.
#[derive(Default)]
pub struct SilentShutterSound {
    requests: std::sync::atomic::AtomicU64,
}

impl SilentShutterSound {
    /// Сколько раз экран просил сыграть звук затвора.
    pub fn requests(&self) -> u64 {
        self.requests.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl ShutterSoundService for SilentShutterSound {
    fn play_shutter_sound(&self) -> CommandOutcome {
        self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        CommandOutcome::NotAttached
    }
}

/// Сервис экрана камеры.
pub struct CameraScreenService {
    config: CameraScreenConfig,
    status: CameraScreenStatus,
    installed: Option<InstalledScreen>,
    /// Доска отчёта последнего источника: остаётся после снятия, пока не поставлен новый.
    board: Option<Arc<ScreenBoard>>,
    /// Статистика канала последнего экрана на момент снятия (после снятия канал уже недоступен).
    last_input_stats: ScreenInputStats,
    /// Кто снимает (настоящая служба или фейк), адрес её ответов, звук затвора и диагностика режима.
    capture: CaptureBackend,
    dropped: DroppedInputCounters,
    installs: u64,
    recovery: RecoveryPlan,
    recovery_counters: RecoveryCounters,
    /// Последние зоны системных жестов от платформы. Платформа шлёт их только при изменении (обычно один раз,
    /// до установки экрана), а экран ставится и переставляется — свежий экран получает их сразу при установке.
    system_gesture_zones: SystemGestureZones,
    /// Библиотека пресетов вида: ставится один раз при сборке приложения и переживает пересборку экрана
    /// (`None` — в сборке нет хранилища пресетов).
    look: Option<LookHandle>,
    /// Брокер запросов текста (решение 197): общий на процесс. Просьбы экрана идут через него, а приёмник его
    /// ответов — канал входа ТЕКУЩЕГО экрана (ставится при установке). `None` — диалога ввода в сборке нет.
    text_input: Option<TextInputBroker>,
    saf_picker: Option<SafPickerBroker>,
    settings: Option<SettingsWiring>,
    /// Служба видеозаписи (одна на приложение, переживает переустановку экрана), сигнал автосохранения, журнал.
    video: video::ScreenVideoLink,
    /// Платформа RAW-сцен (sim-04): порты, каталог и настройки; `None` — сцены в сборке не снимаются.
    scene_recording: Option<SceneRecordingWiring>,
    /// Владелец раздачи сцен по сети (один на процесс, переживает переустановку экрана); `None` — раздачи нет.
    scene_sharing: Option<crate::lan_sharing::SceneSharingHandle>,
    /// Куда класть ручки установленного экрана для прогона сцены на ПК.
    #[cfg(not(target_os = "android"))]
    remote: crate::scene_replay::ScreenRemote,
}

impl CameraScreenService {
    /// Сервис с фейк-снимком (ПК, тесты). Настоящий набор подставляет [`CameraScreenService::with_capture`].
    pub fn new(config: CameraScreenConfig) -> Self {
        let capture = CaptureBackend::fake(&config);
        Self::with_capture(config, capture)
    }

    /// Сервис с готовым набором «кто снимает» (его собирает composition root).
    pub fn with_capture(config: CameraScreenConfig, capture: CaptureBackend) -> Self {
        let status = if config.enabled {
            CameraScreenStatus::NotInstalledYet
        } else {
            CameraScreenStatus::Disabled
        };
        Self {
            config,
            status,
            installed: None,
            board: None,
            last_input_stats: ScreenInputStats::default(),
            capture,
            dropped: DroppedInputCounters::default(),
            installs: 0,
            recovery: RecoveryPlan::default(),
            recovery_counters: RecoveryCounters::default(),
            system_gesture_zones: SystemGestureZones::NONE,
            look: None,
            text_input: None,
            saf_picker: None,
            settings: None,
            video: video::ScreenVideoLink::new(),
            scene_recording: None,
            scene_sharing: None,
            #[cfg(not(target_os = "android"))]
            remote: Default::default(),
        }
    }

    /// Тот же сервис с настройками пользователя: каждый экран, который он поставит, исполняет изменения настроек и
    /// доносит их до движка, рендера и плана снимка.
    #[must_use]
    pub fn with_settings(mut self, settings: SettingsWiring) -> Self {
        self.settings = Some(settings);
        self
    }

    /// Приложение ушло в фон: настройки, которые хранилище ещё выдерживает до записи, пишутся сразу, чтобы
    /// последняя правка не пропала при убийстве процесса. Без настроек ничего не делает; диск не ждёт.
    pub fn app_paused(&self) {
        if let Some(settings) = &self.settings {
            settings.write_pending_now();
        }
        self.video.app_paused();
        self.pause_scene_sharing();
    }

    /// Приложение снова на экране: служба видеозаписи перепроверяет носитель. Маршрутизатору событий нужно
    /// звать это на `ShellEvent::Resumed` (запасной путь — первое действие экрана после возвращения).
    pub fn app_resumed(&self) {
        self.video.app_resumed();
        self.resume_scene_sharing();
    }

    /// Состояние видеозаписи службы: не `Idle` — файл ещё пишется или дописывается.
    pub fn video_recording_state(&self) -> video_contract::RecordingState {
        self.video.recording_state()
    }

    /// Держит ли служба видеозаписи камеру под взводом превью видео (порядок паузы ждёт снятия, D1/P2).
    pub fn video_preview_hold(&self) -> crate::video_control::PreviewHold {
        self.video.preview_hold()
    }

    pub fn video_interrupt(&self) -> VideoInterruptSignal {
        self.video.interrupt()
    }

    /// URI записанных роликов и видео-фото с продуктового видеопорта (`(video_uris, still_uris)`).
    pub fn recorded_video_media(&self) -> (Vec<String>, Vec<String>) {
        self.video.journal().snapshot()
    }

    /// Тот же сервис с библиотекой пресетов вида: каждый экран, который он поставит, получит ту же ручку.
    #[must_use]
    pub fn with_look(mut self, look: LookHandle) -> Self {
        self.look = Some(look);
        self
    }

    /// Тот же сервис с брокером запросов текста: каждый экран, который он поставит, просит имя через него, а ответы
    /// брокера идут в канал входа этого экрана.
    #[must_use]
    pub fn with_text_input(mut self, broker: TextInputBroker) -> Self {
        self.text_input = Some(broker);
        self
    }

    /// Подключает брокер к уже собранному сервису (маршрутизатор получает брокера после сборки).
    pub(crate) fn set_text_input(&mut self, broker: TextInputBroker) {
        self.text_input = Some(broker);
    }

    /// Подключает платформу RAW-сцен: служба видео получит службу сцены, а «Clear Scenes» — очистку каталога.
    #[must_use]
    pub fn with_scene_recording(mut self, wiring: SceneRecordingWiring) -> Self {
        self.scene_recording = Some(wiring);
        self
    }

    #[must_use]
    pub fn with_saf_picker(mut self, broker: SafPickerBroker) -> Self {
        self.saf_picker = Some(broker);
        self
    }

    pub(crate) fn set_saf_picker(&mut self, broker: SafPickerBroker) {
        self.saf_picker = Some(broker);
    }

    // ---- Жизненный цикл -------------------------------------------------------------------------------------

    /// Ставит экран. Безопасно вызывать повторно: уже установленный экран не пересоздаётся.
    pub fn install(&mut self, env: &ScreenEnvironment<'_>) {
        if !self.config.enabled || self.installed.is_some() {
            return;
        }
        let video_port = self.video.attach_screen(
            env,
            self.capture.shutter_sound(),
            self.settings.as_ref(),
            self.scene_recording.as_ref(),
        );
        let (source, sender, board) = match self.build_source(env, video_port) {
            Ok(built) => built,
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "экран камеры не собран");
                self.status = CameraScreenStatus::BuildFailed {
                    error: error.to_string(),
                };
                return;
            }
        };
        self.capture.completion_slot().attach(sender.injector());
        match env.gpu.install_product_ui_overlay(Box::new(source)) {
            ControlDelivery::Delivered => {
                self.installs += 1;
                self.attach_text_sink(&sender);
                self.attach_saf_sink(&sender);
                self.recovery.installed_at = Some(env.time.instant());
                self.board = Some(board);
                self.installed = Some(InstalledScreen {
                    sender,
                    _orientation_sensor: OrientationSensor::start(env.services.motion.as_ref()),
                });
                self.status = CameraScreenStatus::Installed;
                #[cfg(not(target_os = "android"))]
                self.publish_remote();
                // Ориентацию экран узнаёт сразу, а не при следующем повороте телефона.
                if let Some(orientation) = env.orientation {
                    self.route_orientation(orientation);
                }
                self.announce_screen_edges(env.safe_area);
                tracing::info!(target: LOG_TARGET, installs = self.installs, "экран камеры поставлен");
            }
            ControlDelivery::RenderGone => {
                self.capture.completion_slot().detach();
                tracing::error!(target: LOG_TARGET, "поток рендера завершён: экран камеры не поставлен");
                self.status = CameraScreenStatus::RenderGone;
            }
            ControlDelivery::RenderUnavailable { reason } => {
                self.capture.completion_slot().detach();
                tracing::warn!(target: LOG_TARGET, %reason, "рендер недоступен: экрана камеры нет, касания отбрасываются");
                self.status = CameraScreenStatus::RenderUnavailable { reason };
            }
        }
    }

    /// Сценарий начался: снять экран, если сценарий не просит оставить.
    pub fn suspend_for_scenario(&mut self, scenario: &'static str, policy: CameraScreenPolicy, gpu: &GpuServices) {
        if policy.wants_fake_capture() {
            self.capture.substitute_fake_for_scenario(scenario, &self.config);
        }
        if policy.keeps_screen() {
            return;
        }
        if self.installed.is_none() {
            // Экран уже снят рендером и ждёт переустановки (или отказ): на время сценария ничего не ставим,
            // свежий экран вернёт `resume_after_scenario`.
            if matches!(
                self.status,
                CameraScreenStatus::DroppedByRenderer { .. } | CameraScreenStatus::ReinstallExhausted { .. }
            ) {
                self.recovery = RecoveryPlan::default();
                self.status = CameraScreenStatus::SuspendedForScenario { scenario };
            }
            return;
        }
        self.recovery = RecoveryPlan::default();
        self.remember_input_stats();
        self.installed = None;
        #[cfg(not(target_os = "android"))]
        self.remote.withdraw();
        // Сценарий приносит свой рекордер: запись службы сохраняется, чтобы два рекордера не делили кодер.
        self.video.screen_suspended();
        self.capture.completion_slot().detach();
        let delivery = gpu.remove_product_ui_overlay();
        if !delivery.is_delivered() {
            tracing::warn!(target: LOG_TARGET, scenario, ?delivery, "снятие экрана на время сценария не доставлено");
        }
        self.status = CameraScreenStatus::SuspendedForScenario { scenario };
    }

    /// Сценарий закончился любым путём: вернуть экран (свежий). Не трогает экран, который сценарий не снимал.
    pub fn resume_after_scenario(&mut self, env: &ScreenEnvironment<'_>) {
        // Настоящие снимки возвращаются при ЛЮБОМ конце сценария, в том числе когда экран не снимался.
        self.capture.restore_after_scenario();
        if matches!(self.status, CameraScreenStatus::SuspendedForScenario { .. }) {
            self.recovery = RecoveryPlan::default();
            self.status = CameraScreenStatus::NotInstalledYet;
            self.install(env);
        }
    }

    /// Тик маршрутизатора: досылает долг разрыва касаний и следит за экраном, снятым рендером.
    ///
    /// Дешёвый вызов (слабая ссылка и флаг): вызывается на каждом шаге маршрутизатора, в том числе на пустых.
    pub fn maintain(&mut self, now: Instant, env: &ScreenEnvironment<'_>) {
        if let Some(installed) = &mut self.installed {
            if installed.sender.receiver_state() == ReceiverState::Gone {
                self.note_dropped_by_renderer(now, env.gpu);
            } else {
                // Результат не нужен: долг, не влезший сейчас, будет досылаться на следующих тиках, а счётчики
                // (`gaps_queued`, `overflowed_touches`) канал ведёт сам.
                let _flush = installed.sender.flush_owed_gap();
            }
        }
        self.reinstall_if_due(now, env);
    }

    /// Экран снят рендером: запомнить статистику, решить, пробовать ли ещё.
    fn note_dropped_by_renderer(&mut self, now: Instant, gpu: &GpuServices) {
        self.remember_input_stats();
        self.installed = None;
        #[cfg(not(target_os = "android"))]
        self.remote.withdraw();
        self.capture.completion_slot().detach();
        self.recovery_counters.renderer_drops += 1;
        // Экран, проживший «здоровый» срок, — новый сбой, а не повтор прежнего.
        let lived_healthy = self.recovery.installed_at.is_some_and(|installed_at| {
            now.saturating_duration_since(installed_at) >= self.config.reinstall.healthy_after()
        });
        if lived_healthy {
            self.recovery.consecutive_drops = 0;
        }
        self.recovery.consecutive_drops += 1;
        self.recovery.installed_at = None;
        let attempts = self.recovery.consecutive_drops;
        let reason = renderer_drop_reason(gpu);
        if attempts > self.config.reinstall.max_attempts {
            self.recovery.retry_at = None;
            self.recovery_counters.exhausted += 1;
            tracing::error!(target: LOG_TARGET, %reason, attempts = attempts - 1, "рендер снимает экран камеры снова и снова: попытки исчерпаны");
            self.status = CameraScreenStatus::ReinstallExhausted {
                reason,
                attempts: attempts - 1,
            };
            return;
        }
        self.recovery.retry_at = Some(now + self.config.reinstall.pause());
        tracing::warn!(target: LOG_TARGET, %reason, attempt = attempts, "рендер снял экран камеры: поставлю свежий после паузы");
        self.status = CameraScreenStatus::DroppedByRenderer {
            reason,
            attempt: attempts,
        };
    }

    /// Пауза вышла: ставит свежий экран на место снятого.
    fn reinstall_if_due(&mut self, now: Instant, env: &ScreenEnvironment<'_>) {
        let Some(retry_at) = self.recovery.retry_at else {
            return;
        };
        if now < retry_at || !matches!(self.status, CameraScreenStatus::DroppedByRenderer { .. }) {
            return;
        }
        self.recovery.retry_at = None;
        self.status = CameraScreenStatus::NotInstalledYet;
        self.install(env);
        if self.status.is_installed() {
            self.recovery_counters.reinstalls += 1;
        }
    }

    /// Ответы диалога ввода идут в канал входа ТОЛЬКО что поставленного экрана (прежний приёмник заменяется).
    /// Вызывается после успешной установки: не поставленному экрану приёмник не нужен.
    fn attach_text_sink(&self, sender: &ScreenInputSender) {
        if let Some(broker) = &self.text_input {
            broker.set_sink(Arc::new(TextResultToScreen::new(sender.injector())));
        }
    }

    fn attach_saf_sink(&self, sender: &ScreenInputSender) {
        if let Some(broker) = &self.saf_picker {
            broker.set_sink(Arc::new(SafResultToScreen::new(sender.injector())));
        }
    }

    fn remember_input_stats(&mut self) {
        if let Some(installed) = &self.installed {
            self.last_input_stats = installed.sender.stats();
        }
    }

    // ---- Маршрутизация входа ----------------------------------------------------------------------------------

    pub fn route_touch(&mut self, sample: TouchSample) {
        self.send_touch(ScreenTouch::Sample(sample));
    }

    /// Разрыв потока касаний (`ShellEvent::TouchGap`): жесты экрана сбрасываются.
    pub fn route_touch_gap(&mut self) {
        self.send_touch(ScreenTouch::Gap);
    }

    pub fn route_hardware_key(&mut self, event: HardwareKeyEvent) {
        self.send_action(volume_key_action(event));
    }

    pub fn route_orientation(&mut self, orientation: DeviceOrientation) {
        self.send_action(ScreenAction::DeviceOrientationChanged(orientation));
    }

    fn send_touch(&mut self, touch: ScreenTouch) {
        match &mut self.installed {
            // Переполнение уже посчитано каналом; здесь считаем только «экрана нет».
            Some(installed) => {
                if installed.sender.send_touch(touch) == InputDelivery::ReceiverGone {
                    self.dropped.touches += 1;
                }
            }
            None => self.dropped.touches += 1,
        }
    }

    pub(crate) fn send_action(&mut self, action: ScreenAction) {
        match &self.installed {
            Some(installed) => {
                if installed.sender.send_action(action) == InputDelivery::ReceiverGone {
                    self.dropped.actions += 1;
                }
            }
            None => self.dropped.actions += 1,
        }
    }

    // ---- Сборка ------------------------------------------------------------------------------------------------

    fn build_source(
        &self,
        env: &ScreenEnvironment<'_>,
        video_port: Option<Box<dyn crate::camera_screen_video::VideoScreenPort>>,
    ) -> Result<(CameraScreenSource, ScreenInputSender, Arc<ScreenBoard>), ScreenBuildError> {
        // Токены — из конфига (решение 301): поверхность PHOTO и раздела подбирается на телефоне без пересборки.
        let screen = CameraScreen::new(
            self.config.screen.clone(),
            self.config.tokens.clone(),
            self.config.motion,
        )?;
        let (sender, receiver) = screen_input_channel(self.config.input_queue_capacity);
        let board = Arc::new(ScreenBoard::default());
        let (camera_port, facts): (Box<dyn CameraIntentPort>, Box<dyn CameraFactsSource>) = match env.camera.running() {
            Ok(running) => (
                Box::new(
                    HandleCameraPort::new(running.handle().clone()).with_active_warp(env.gpu.active_warp_slot.clone()),
                ),
                Box::new(EngineFactsSource::with_white_readings(
                    running.handle().clone(),
                    env.camera.white_readings().clone(),
                )),
            ),
            Err(_) => (Box::new(AbsentCameraPort), Box::new(AbsentEngineFactsSource)),
        };
        let gravity = match start_gravity_feed(env.services.motion.start_gravity(), self.config.gravity_every_n_frames)
        {
            Ok(feed) => GravityLink::Active(feed),
            Err(reason) => {
                tracing::warn!(target: LOG_TARGET, %reason, "гравитация недоступна: экран без наклона");
                GravityLink::Unavailable { reason }
            }
        };
        let mut executor = EffectExecutor::new(EffectTargets {
            camera: camera_port,
            haptics: Arc::clone(&env.services.haptics),
            commands: Arc::clone(&env.services.commands),
            render: env.gpu.render_control(),
            capture: self.capture.service(),
            shutter_sound: self.capture.shutter_sound(),
            lens: env.camera.lens_intents().clone(),
            look: self.look.clone(),
        });
        if let Some(broker) = &self.text_input {
            executor = executor.with_text_input(broker.clone());
        }
        if let Some(broker) = &self.saf_picker {
            executor = executor.with_saf_picker(broker.clone());
        }
        if let Some(settings) = &self.settings {
            executor = executor
                .with_settings(settings.runtime_for_screen(settings_engine_port(env.camera), env.gpu.render_control()))
                // Вид картинки пишется входом в тот же журнал, что и настройки (sim-05).
                .with_input_journal(settings.flight_recorder.sink().clone());
        }
        if let Some(video_port) = video_port {
            executor = executor.with_video(video_port);
        }
        if let Some(cleaner) = self.video.scene_cleaner() {
            executor = executor.with_scene_cleaner(cleaner);
        }
        if let Some(handle) = &self.scene_sharing {
            executor = executor.with_scene_sharing(handle.clone());
        }
        // Факты о виде есть, только когда есть библиотека: каталог полос и проба ручек — из конфига рендера.
        let look_facts = self.look.clone().map(|handle| {
            LookFactsSource::new(
                handle,
                LookFactsCatalog::from_render_config(&env.gpu.render_config, &self.config.band_swatch)
                    .with_wheel_ring_style(&self.config.wheel_ring),
            )
        });
        let source = CameraScreenSource::new(ScreenSourceParts {
            screen,
            input: receiver,
            facts,
            look_facts,
            look_white_stops: LookWhiteStopsWatcher::new(env.camera.look_white_stops().clone()),
            scope_labels: ScopeLabelsWatcher::new(env.camera.scope_labels().clone()),
            gravity,
            executor,
            board: Arc::clone(&board),
            report_min_interval: Duration::from_millis(self.config.report_min_interval_ms),
        })
        .with_horizon_facts(HorizonFactsWatcher::new(env.gpu.render.horizon_facts_board()));
        Ok((source, sender, board))
    }
}
