//! Оболочка ПК-платформы: подставные службы под нейтральными трейтами `shell-contract`.
//!
//! Один объект [`PcShellServices`] стоит за командами, хаптикой, подсказками, датчиками, теплом и диагностикой, как
//! `AndroidShellServices` на телефоне. Видеорекордер, звук и хранилище снимков — отдельные части платформы.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use android_shell::config::ShellConfig;
use android_shell::still_orphan_sweep::OrphanSweepReport;
use fasticamera::app_assembly::{
    InstalledShell, PowerJournalSources, SceneShellPorts, ShellInstallFailure, ShellPlatform,
};
use fasticamera::scenario::observing::{PlatformFacts, ShellServices, ThermalListenerReport};
use fasticamera::still_runtime::OrphanSweepSource;
use fasticamera::video_recording::VideoStillPlatformServices;
use shell_contract::commands::{CommandOutcome, FrameRate, FrameRateOutcome, ScreenWake, ShellCommands};
use shell_contract::diagnostics::{ShellCounters, ShellDiagnostics};
use shell_contract::event_queue::ShellEventReceiver;
use shell_contract::gravity::{GravitySlot, GravitySource, GravitySubscription};
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticRealizationKind, HapticsService};
use shell_contract::motion::{GyroSubscription, MotionRing, MotionSource, OrientationSubscription, SensorSourceError};
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptService};
use shell_contract::power::BatteryStateError;
use shell_contract::power::battery_sample::fake::FakeBatterySampleSource;
use shell_contract::power::battery_state::fake::FakeBatteryStateSource;
use shell_contract::power::fake::FakePowerSource;
use shell_contract::raw_sensor::fake::FakeSceneSensorSource;
use shell_contract::text_input::{TextInputService, TextRequest};
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};
use shell_contract::time_source::SharedTimeSource;
use shell_contract::video_recorder::VideoRecorderService;

use super::audio_fakes::FakeAudioCaptureService;
use super::calls::{CallLog, names};
use super::still_ports::PcStillPorts;
use super::vsync::TickingVsync;

/// Служба оболочки, стоящая за большинством трейтов. Хранит только то, что тест захочет прочитать.
#[derive(Default)]
pub struct PcShellServices {
    /// Сколько раз платформа получила команду «держать экран включённым».
    keep_screen_on_calls: AtomicU64,
    /// Последние подсказки владельцу (сценарии с руками не используются, но служба обязана ответить).
    prompts: Mutex<Vec<String>>,
}

impl ShellCommands for PcShellServices {
    fn request_camera_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn set_preferred_frame_rate(&self, _rate: FrameRate) -> FrameRateOutcome {
        FrameRateOutcome::Applied
    }

    fn open_system_gallery(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn keep_screen_on(&self, _wake: ScreenWake) -> CommandOutcome {
        self.keep_screen_on_calls.fetch_add(1, Ordering::Relaxed);
        CommandOutcome::Queued
    }
}

impl HapticsService for PcShellServices {
    fn play(&self, _pattern: HapticPattern) -> HapticOutcome {
        HapticOutcome::Queued(HapticRealizationKind::Primitive)
    }
}

impl OperatorPromptService for PcShellServices {
    fn show(&self, prompt: &OperatorPrompt) -> CommandOutcome {
        self.prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(prompt.describe());
        CommandOutcome::Queued
    }

    fn clear(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

impl MotionSource for PcShellServices {
    fn start_gyro(&self, request: shell_contract::motion::GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        // Пустое кольцо: телефон лежит неподвижно, показаний нет (стабилизация в тесте выключена).
        Ok(GyroSubscription::new(
            Arc::new(MotionRing::new(request.ring_capacity())),
            Box::new(()),
        ))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Ok(OrientationSubscription::new(Arc::new(AtomicU64::new(25)), Box::new(())))
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        Ok(GravitySubscription::new(Arc::new(GravitySlot::new()), Box::new(())).with_source(GravitySource::Injected))
    }
}

impl ThermalSource for PcShellServices {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        Ok(ThermalStatus::None)
    }

    fn headroom(&self, _forecast: HeadroomForecast) -> ThermalHeadroom {
        ThermalHeadroom::Measured(0.3)
    }
}

impl ShellDiagnostics for PcShellServices {
    fn counters(&self) -> ShellCounters {
        ShellCounters::default()
    }
}

impl TextInputService for PcShellServices {
    fn request_text(&self, _request: &TextRequest) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

impl PlatformFacts for PcShellServices {
    fn thermal_listener(&self) -> ThermalListenerReport {
        ThermalListenerReport::Registered
    }

    fn has_vibrator(&self) -> bool {
        true
    }
}

/// Уборка сирот на ПК: чистить нечего, итог — «удалено 0».
struct NothingToSweep;

impl OrphanSweepSource for NothingToSweep {
    fn orphan_sweep_report(&self) -> OrphanSweepReport {
        OrphanSweepReport::Removed { count: 0 }
    }
}

/// Оболочка ПК, которую платформа отдаёт сборке при `install`.
pub struct PcShellPlatform {
    /// Читающая половина очереди событий: её получит маршрутизатор. Отправитель остаётся у теста.
    pub events: ShellEventReceiver,
    /// Видеорекордер (подставной кодер, файл пишет муксер продукта).
    pub video_recorder: Arc<dyn VideoRecorderService>,
    /// Микрофон, чей источник времени согласован с кадрами камеры.
    pub microphone: Arc<FakeAudioCaptureService>,
    /// Часы приложения: по ним метит такты подставной экран.
    pub time: SharedTimeSource,
    /// Службы снимков и фото во время записи.
    pub still: PcStillPorts,
    /// `Some(причина)` — оболочка отказывается встать (проверка «обязательная часть отказала»).
    pub refusal: Option<String>,
    /// Журнал обращений сборки к платформе (тест видит вызов `install` после того, как платформа ушла в сборку).
    pub calls: CallLog,
}

impl ShellPlatform for PcShellPlatform {
    fn install(self: Box<Self>, config: &ShellConfig) -> Result<InstalledShell, ShellInstallFailure> {
        self.calls.note(names::SHELL_INSTALL);
        if let Some(reason) = &self.refusal {
            return Err(ShellInstallFailure::with_reason(reason.clone()));
        }
        let validated = config
            .clone()
            .validate()
            .map_err(ShellInstallFailure::from_platform_error)?;
        let services = Arc::new(PcShellServices::default());
        let power = Arc::new(FakePowerSource::new());
        let battery_state = Arc::new(FakeBatteryStateSource::always_failing(BatteryStateError::NotAttached));
        let battery_samples = Arc::new(FakeBatterySampleSource::always_failing(BatteryStateError::NotAttached));
        let Self {
            events,
            video_recorder,
            microphone,
            still,
            time,
            ..
        } = *self;
        let still_ports = still.ports(Arc::new(NothingToSweep));
        Ok(InstalledShell {
            events,
            services: ShellServices {
                commands: services.clone(),
                haptics: services.clone(),
                operator_prompt: services.clone(),
                motion: services.clone(),
                thermal: services.clone(),
                diagnostics: services.clone(),
                vsync: Arc::new(TickingVsync { time }),
                facts: services.clone(),
                power,
                video_probe: None,
                video_recorder: Some(video_recorder),
                audio_capture: Some(microphone.clone()),
                shutter_sound: Some(still.shutter_sound()),
                video_still: Some(VideoStillPlatformServices {
                    media_store: still.media_store(),
                    heif: still.heif(),
                    jpeg: still.jpeg(),
                }),
                saf_storage: None,
            },
            power_journal: PowerJournalSources {
                battery_state,
                battery_samples,
            },
            text_input: services,
            default_gyro_request: validated.default_gyro_request,
            scene: SceneShellPorts {
                // Датчиков сцены на ПК нет: источник отвечает «нет такого датчика» на любой запрос.
                sensors: Arc::new(FakeSceneSensorSource::new(Vec::new())),
                audio_capture: None,
            },
            still: still_ports,
        })
    }
}
