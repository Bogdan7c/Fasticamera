//! Наблюдающие smoke-сценарии: живут в маршрутизаторе событий и завершаются позже запуска.
//!
//! Сценарий жизненного цикла, разрешения, датчиков и платформы не может ответить сразу:
//! ему нужно дождаться событий оболочки (свернули приложение, ответили в диалоге, прошло
//! три секунды гироскопа). Маршрутизатор передаёт ему каждое событие и тик таймера, а
//! сценарий пишет промежуточные стадии (`FASTICAMERA_STAGE`) и в конце — строку результата.
//!
//! Сценарии зависят только от трейтов `shell-contract` (через [`ShellServices`]), поэтому
//! на ПК проверяются с fake-сервисами.

use std::sync::Arc;
use std::time::Instant;

use android_shell::encoder_experiment::EncoderExperiment;
use android_shell::encoder_operating_rate::EncoderOperatingRate;
use serde::Serialize;

use crate::flight_recorder::{FlightRecorderLink, RecordingJournal};
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::commands::{PlatformCommand, ShellCommands};
use shell_contract::diagnostics::ShellDiagnostics;
use shell_contract::event::{ShellEvent, ShellEventKind};
use shell_contract::haptics::HapticsService;
use shell_contract::motion::{GyroRequest, MotionSource};
use shell_contract::operator_prompt::OperatorPromptService;
use shell_contract::orientation::DeviceOrientation;
use shell_contract::permission::{AudioPermission, CameraPermission};
use shell_contract::power::PowerSource;
use shell_contract::saf_storage::SafStorageService;
use shell_contract::safe_area::SafeAreaInsets;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::surface::{SurfaceGeneration, SurfaceSize};
use shell_contract::thermal::ThermalSource;
use shell_contract::thermal_policy::ThermalPolicy;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::video_probe::VideoProbeRecorderService;
use shell_contract::video_recorder::VideoRecorderService;
use shell_contract::vsync::VsyncSource;

use crate::camera_screen_service::{CameraScreenPolicy, CameraScreenService};
use crate::camera_service::CameraServices;
use crate::gpu_services::GpuServices;
use crate::video_recording::VideoStillPlatformServices;

use super::{ScenarioConfig, ScenarioOutcome, ScenarioReport};

/// Состояние подписки на тепловой статус (то, что сценарию `platform` нужно знать о мониторе).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThermalListenerReport {
    Registered,
    Failed { reason: String },
}

impl ThermalListenerReport {
    /// `"registered"` либо `"failed: <причина>"` — контракт с `scripts/smoke_checks.py`.
    pub fn report_text(&self) -> String {
        match self {
            ThermalListenerReport::Registered => "registered".to_owned(),
            ThermalListenerReport::Failed { reason } => format!("failed: {reason}"),
        }
    }
}

/// Факты платформы, которых нет в нейтральных трейтах (нужны только отчётам сценариев).
pub trait PlatformFacts: Send + Sync {
    fn thermal_listener(&self) -> ThermalListenerReport;
    fn has_vibrator(&self) -> bool;

    /// Какая рабочая частота назначена видеокодеру относительно частоты файла (параметр запуска
    /// `--encoder-operating-rate-percent`). Умолчание — «равна частоте файла»: стенды без оболочки запас не знают.
    fn encoder_operating_rate(&self) -> EncoderOperatingRate {
        EncoderOperatingRate::MatchesFrameRate
    }

    /// Какие переключатели кодера назначены (параметры запуска `--encoder-max-b-frames` и `--encoder-muxer-write`).
    /// Умолчание — поведение без параметров: стенды без оболочки переключателей не знают.
    fn encoder_experiment(&self) -> EncoderExperiment {
        EncoderExperiment::default()
    }
}

/// Сервисы оболочки, которые видят сценарии (на телефоне — один `AndroidShellServices`).
#[derive(Clone)]
pub struct ShellServices {
    pub commands: Arc<dyn ShellCommands>,
    pub haptics: Arc<dyn HapticsService>,
    /// Подсказки владельцу на экране (вместо вибрации-сигнала в сценариях, где человек действует руками).
    pub operator_prompt: Arc<dyn OperatorPromptService>,
    pub motion: Arc<dyn MotionSource>,
    pub thermal: Arc<dyn ThermalSource>,
    pub diagnostics: Arc<dyn ShellDiagnostics>,
    /// Источник тиков vsync (его запускает composition root для потока рендера).
    pub vsync: Arc<dyn VsyncSource>,
    pub facts: Arc<dyn PlatformFacts>,
    /// Показания батареи (ток, заряд, температура) для замера цены стадий ISP (сессия 07).
    pub power: Arc<dyn PowerSource>,
    /// Служба аппаратного кодера/аудио/муксера измерительной пробы видео 06a (`None` — в стендах без видеопробы).
    pub video_probe: Option<Arc<dyn VideoProbeRecorderService>>,
    /// Продуктовая служба видеозаписи (`None` — в старых стендах без видеорекордера).
    pub video_recorder: Option<Arc<dyn VideoRecorderService>>,
    /// Служба захвата звука с микрофонов (`None` — в стендах без аудиозахвата).
    pub audio_capture: Option<Arc<dyn AudioCaptureService>>,
    /// Звуки затвора и старта/стопа видеозаписи.
    pub shutter_sound: Option<Arc<dyn ShutterSoundService>>,
    /// Сервисы публикации фото во время видеозаписи (`VD19` / A1).
    pub video_still: Option<VideoStillPlatformServices>,
    /// Сервис SAF-папок и внешнего USB OTG (`VD15`).
    pub saf_storage: Option<Arc<dyn SafStorageService>>,
}

/// Что маршрутизатор знает об экране: только ФАКТЫ. Сама surface принадлежит получателю событий
/// экрана (`RenderRoute`, решение 31): поток рендера или запасной маршрут.
#[derive(Debug, Default)]
pub struct DisplayState {
    resumed: bool,
    surface_generation: Option<SurfaceGeneration>,
    surface_size: Option<SurfaceSize>,
    orientation: Option<DeviceOrientation>,
    safe_area: SafeAreaInsets,
}

impl DisplayState {
    /// Приложение на переднем плане (получено `Resumed` и не получено `Paused`).
    pub fn is_resumed(&self) -> bool {
        self.resumed
    }

    /// Приложение на переднем плане и у него есть surface — на экране можно рисовать.
    pub fn is_presenting(&self) -> bool {
        self.resumed && self.surface_generation.is_some()
    }

    /// На экране, и размер surface уже известен (`surfaceChanged`) — рендеру есть куда рисовать.
    pub fn is_ready_to_draw(&self) -> bool {
        self.is_presenting() && self.surface_size.is_some()
    }

    /// Поколение текущей surface (`None` — surface нет).
    pub fn surface_generation(&self) -> Option<SurfaceGeneration> {
        self.surface_generation
    }

    pub fn orientation(&self) -> Option<DeviceOrientation> {
        self.orientation
    }

    /// Последняя безопасная зона, которую сообщила платформа (до первого сообщения отступов нет).
    pub fn safe_area(&self) -> SafeAreaInsets {
        self.safe_area
    }

    pub fn surface_size(&self) -> Option<SurfaceSize> {
        self.surface_size
    }

    pub(crate) fn set_resumed(&mut self, resumed: bool) {
        self.resumed = resumed;
    }

    /// Новая surface; прежняя (если Android не прислал destroyed) вытесняется с предупреждением.
    pub(crate) fn surface_created(&mut self, generation: SurfaceGeneration) {
        if let Some(previous) = self.surface_generation.replace(generation) {
            tracing::warn!(
                target: "fasticamera::router",
                previous = previous.value(),
                "новая surface без уничтожения прежней"
            );
        }
        self.surface_size = None;
    }

    pub(crate) fn surface_changed(&mut self, generation: SurfaceGeneration, size: SurfaceSize) {
        if self.surface_generation == Some(generation) {
            self.surface_size = Some(size);
        }
    }

    /// Забывает surface указанного поколения (если она текущая).
    pub(crate) fn release_surface(&mut self, generation: SurfaceGeneration) {
        if self.surface_generation == Some(generation) {
            self.surface_generation = None;
            self.surface_size = None;
        }
    }

    pub(crate) fn set_orientation(&mut self, orientation: DeviceOrientation) {
        self.orientation = Some(orientation);
    }

    pub(crate) fn set_safe_area(&mut self, safe_area: SafeAreaInsets) {
        self.safe_area = safe_area;
    }
}

/// Сводка события для сценария (сами события потребляет маршрутизатор: surface — ресурс).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservedEvent {
    pub kind: ShellEventKind,
    pub camera_permission: Option<CameraPermission>,
    pub audio_permission: Option<AudioPermission>,
    pub failed_command: Option<PlatformCommand>,
}

impl ObservedEvent {
    pub fn of(event: &ShellEvent) -> Self {
        Self {
            kind: event.kind(),
            camera_permission: match event {
                ShellEvent::CameraPermission(permission) => Some(*permission),
                _ => None,
            },
            audio_permission: match event {
                ShellEvent::AudioPermission(permission) => Some(*permission),
                _ => None,
            },
            failed_command: match event {
                ShellEvent::PlatformCommandFailed(failure) => Some(failure.command),
                _ => None,
            },
        }
    }
}

/// Промежуточная стадия сценария (`FASTICAMERA_STAGE {json}`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StageLine {
    pub scenario: &'static str,
    pub stage: &'static str,
    #[serde(flatten)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// Чем кончилась просьба повторить последний итог.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatOutcome {
    /// Та же строка итога выдана ещё раз.
    Repeated,
    /// Итога ещё не было — повторять нечего.
    NothingToRepeat,
}

/// Куда сценарии пишут стадии и итог (на телефоне — logcat, в тестах — сборщик).
pub trait ScenarioOutput {
    fn stage(&mut self, line: StageLine);
    fn result(&mut self, report: ScenarioReport);
    /// Выдать ещё раз последнюю строку итога — байт-в-байт ту же (решение 58, [`crate::result_echo`]).
    /// Когда повторять, решает маршрутизатор; вывод только хранит то, что уже ушло.
    fn repeat_last_result(&mut self) -> RepeatOutcome;
}

/// Контекст одного вызова сценария.
pub struct ScenarioContext<'call> {
    pub services: &'call ShellServices,
    pub display: &'call DisplayState,
    pub thermal_policy: &'call ThermalPolicy,
    pub config: &'call ScenarioConfig,
    /// Состояние потока рендера и разовые GPU-диагностики.
    pub gpu: &'call GpuServices,
    /// Движок камеры, диагностика бэкенда и политика жизненного цикла камеры.
    pub camera: &'call CameraServices,
    /// Диагностика экрана камеры (только чтение): статус, отчёт кадров, счётчики входа, журнал фейк-снимков.
    pub camera_screen: &'call CameraScreenService,
    /// Журнал «чёрный ящик» приложения, которое ведёт сценарий (sim-06: не процесса). Наружу — только
    /// [`ScenarioContext::recording_journal`].
    flight_recorder: &'call FlightRecorderLink,
    pub gyro_request: GyroRequest,
    /// «Сейчас» по часам приложения на момент этого вызова: сроки сценария считаются от него.
    pub now: Instant,
    /// Часы приложения: моменты и метки, которые сценарий берёт внутри вызова, обязаны быть с той же шкалы.
    pub time: &'call SharedTimeSource,
    output: &'call mut dyn ScenarioOutput,
    scenario: &'static str,
}

impl<'call> ScenarioContext<'call> {
    #[expect(
        clippy::too_many_arguments,
        reason = "контекст собирается в одном месте маршрутизатора"
    )]
    pub(crate) fn new(
        services: &'call ShellServices,
        display: &'call DisplayState,
        thermal_policy: &'call ThermalPolicy,
        config: &'call ScenarioConfig,
        gpu: &'call GpuServices,
        camera: &'call CameraServices,
        camera_screen: &'call CameraScreenService,
        flight_recorder: &'call FlightRecorderLink,
        gyro_request: GyroRequest,
        time: &'call SharedTimeSource,
        output: &'call mut dyn ScenarioOutput,
        scenario: &'static str,
    ) -> Self {
        Self {
            services,
            display,
            thermal_policy,
            config,
            gpu,
            camera,
            camera_screen,
            flight_recorder,
            gyro_request,
            now: time.instant(),
            time,
            output,
            scenario,
        }
    }

    /// Журнал записи для рекордера сценария (E16): журнал приложения или «выключенный», если журнала нет —
    /// тогда рекордер работает как без журнала.
    pub fn recording_journal(&self) -> RecordingJournal {
        self.flight_recorder.recording_journal()
    }

    /// Пишет стадию сценария с дополнительными полями.
    pub fn emit_stage(&mut self, stage: &'static str, fields: serde_json::Map<String, serde_json::Value>) {
        tracing::info!(target: "fasticamera::scenario", scenario = self.scenario, stage, "стадия сценария");
        self.output.stage(StageLine {
            scenario: self.scenario,
            stage,
            fields,
        });
    }
}

/// Что сценарий решил после события или тика.
#[derive(Debug)]
pub enum ScenarioStep {
    Continue,
    Finished(ScenarioOutcome),
}

/// Наблюдающий сценарий.
pub trait ObservingScenario: Send {
    fn name(&self) -> &'static str;

    /// Что делать с экраном камеры на время сценария. По умолчанию экран снимается (сценарии меряют и
    /// снимают «чистый» видоискатель); сценарий, проверяющий сам экран, возвращает `KeepRunning`.
    fn camera_screen_policy(&self) -> CameraScreenPolicy {
        CameraScreenPolicy::SuspendForScenario
    }

    /// То же, но с доступом к настройкам: роутер спрашивает политику ДО `start`, а у сценария, чьё место замера
    /// выбирает конфиг (`viewfinder-stage-budget`, 16a), ответ зависит от него. По умолчанию — статический ответ.
    fn camera_screen_policy_for(&self, _camera: &CameraServices) -> CameraScreenPolicy {
        self.camera_screen_policy()
    }

    /// Вызывается один раз, когда маршрутизатор принял сценарий.
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep;

    /// Событие оболочки (уже применённое к [`DisplayState`]).
    fn on_event(&mut self, event: ObservedEvent, context: &mut ScenarioContext<'_>) -> ScenarioStep;

    /// Тик таймера маршрутизатора (для сценариев, которые ждут время).
    fn on_tick(&mut self, context: &mut ScenarioContext<'_>) -> ScenarioStep;
}

/// Поля стадии из пар «имя — значение».
pub fn stage_fields<const N: usize>(
    pairs: [(&str, serde_json::Value); N],
) -> serde_json::Map<String, serde_json::Value> {
    pairs
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// Итог «прошёл» с отчётом; ошибка сериализации отчёта — честный провал, а не паника.
pub fn passed(report: impl Serialize) -> ScenarioOutcome {
    match serde_json::to_value(report) {
        Ok(report) => ScenarioOutcome::Passed { report },
        Err(error) => ScenarioOutcome::Failed {
            error: format!("отчёт сценария не сериализован: {error}"),
        },
    }
}

/// Итог по правилам сценария: список нарушений пуст — «прошёл», иначе «упал» с перечислением
/// нарушений и тем же отчётом (по нему видно, какое число подвело).
pub fn judged(report: impl Serialize, violations: Vec<String>) -> ScenarioOutcome {
    let report = match serde_json::to_value(report) {
        Ok(report) => report,
        Err(error) => return failed(format!("отчёт сценария не сериализован: {error}")),
    };
    if violations.is_empty() {
        ScenarioOutcome::Passed { report }
    } else {
        ScenarioOutcome::FailedWithReport {
            error: violations.join("; "),
            report,
        }
    }
}

/// Итог «упал» с объяснением.
pub fn failed(error: impl Into<String>) -> ScenarioOutcome {
    ScenarioOutcome::Failed { error: error.into() }
}
