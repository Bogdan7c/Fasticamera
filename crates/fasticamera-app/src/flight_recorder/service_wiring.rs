//! Сборка журнала в composition root: служба, управляющий поток и ссылка [`FlightRecorderLink`], которую получают
//! остальные части приложения.
//!
//! # Кто чем владеет
//! * [`FlightRecorder`] — владелец жизни: создаётся ОДИН раз при `NativeRuntime::initialize`, живёт весь процесс
//!   (статика процесса не дропается, поэтому остановки с ожиданием здесь нет — как у службы снимков).
//! * [`FlightRecorderLink`] — дешёвая копия для тех, кому нужен журнал: настройки (желаемое состояние), исполнитель
//!   эффекта очистки, рекордер видео (начало и конец записи), маршрутизатор (события тепла), системы (приёмник).
//!   Копия не раскрывает ни службу, ни замки: только намерения («примени тумблер», «очисти», «открой запись»).
//!
//! # Нет каталога или служба не создалась
//! Журнал недоступен, камера работает, тумблер в настройках остаётся: ссылка отвечает `Unavailable`, приёмник —
//! пустышка. Причина пишется в лог предупреждением (громко, но без паники).

use std::sync::Arc;
use std::time::Duration;

use frame_journal::{AppInfo, DeviceInfo, JournalDirectory, JournalService, JournalSink};
use settings_contract::DebugSettings;
use shell_contract::thermal_policy::ThermalPolicy;

use super::control::{ControlHandle, ControlOutcome, JournalControl, PostOutcome};
use super::launch::FlightRecorderLaunch;
use super::recording_journal::RecordingJournal;
use super::thermal_source::ThermalSource;
use crate::runtime_config::{BuildType, RuntimeConfig};

const LOG_TARGET: &str = "fasticamera::flight_recorder";

/// Кто записывает: сборка приложения и телефон. Попадает в заголовок каждого журнала записи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecorderIdentity {
    pub app: AppInfo,
    pub device: DeviceInfo,
}

impl RecorderIdentity {
    /// Кто записывает, по конфигу запуска: версия crate-а, тип сборки (`debug`/`release`/`rec`) и модель телефона
    /// (Kotlin присылает её секцией `device`; нет секции — честное `unknown`, а не выдуманное значение).
    pub fn from_config(config: &RuntimeConfig) -> Self {
        let build_type = match config.build_type() {
            BuildType::Debug => "debug",
            BuildType::Release => "release",
            BuildType::Rec => "rec",
        };
        Self {
            app: AppInfo {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                build_type: build_type.to_owned(),
            },
            device: DeviceInfo {
                model: config.device().model.clone().unwrap_or_else(|| "unknown".to_owned()),
            },
        }
    }
}

/// Живая часть ссылки: служба, поток управления и то, что нужно для заголовка.
struct Running {
    service: Arc<JournalService>,
    control: ControlHandle,
    sink: JournalSink,
    identity: RecorderIdentity,
    launch: FlightRecorderLaunch,
    /// Уровень нагрева для заголовков записей; тепловая политика подключается позже (`attach_thermal_policy`).
    thermal: ThermalSource,
}

enum LinkState {
    Running(Box<Running>),
    /// Журнала нет: причина для лога и отчётов, приёмник-пустышка.
    Unavailable {
        reason: String,
        sink: JournalSink,
    },
}

/// Ссылка на журнал для остальных частей приложения. Дёшево клонируется, потокобезопасна.
#[derive(Clone)]
pub struct FlightRecorderLink {
    state: Arc<LinkState>,
}

impl FlightRecorderLink {
    /// Журнала нет по названной причине (нет каталога, служба не создалась, в тесте он не нужен).
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            state: Arc::new(LinkState::Unavailable {
                reason: reason.into(),
                sink: JournalSink::disabled(),
            }),
        }
    }

    /// Работает ли служба журнала (тумблер имеет смысл).
    pub fn is_available(&self) -> bool {
        matches!(*self.state, LinkState::Running(_))
    }

    /// Почему журнала нет; `None` — он есть.
    pub fn unavailable_reason(&self) -> Option<&str> {
        match &*self.state {
            LinkState::Running(_) => None,
            LinkState::Unavailable { reason, .. } => Some(reason),
        }
    }

    /// Приёмник для систем; у недоступного журнала это пустышка, которая ничего не делает.
    pub fn sink(&self) -> &JournalSink {
        match &*self.state {
            LinkState::Running(running) => &running.sink,
            LinkState::Unavailable { sink, .. } => sink,
        }
    }

    /// Передаёт журналу группу настроек Debug целиком (тумблер, слои, сетка): желаемое состояние = настройки с учётом
    /// переопределений запуска (`launch_override`, слои и сетка из конфига запуска сильнее настроек). Не ждёт:
    /// просьба уходит управляющему потоку (см. `control.rs`).
    pub fn post_debug_settings(&self, settings: DebugSettings) -> PostOutcome {
        match &*self.state {
            LinkState::Running(running) => running.control.post_desired(running.launch.desired_for(settings)),
            LinkState::Unavailable { .. } => PostOutcome::Unavailable,
        }
    }

    /// Просит очистить закрытые журналы (открытый не трогается). Не ждёт; исход — в логе и в `drain_outcomes`.
    pub fn post_clear(&self) -> PostOutcome {
        match &*self.state {
            LinkState::Running(running) => running.control.post_clear(),
            LinkState::Unavailable { .. } => PostOutcome::Unavailable,
        }
    }

    /// Ждёт, пока управляющий поток исполнит все принятые просьбы (тесты, остановка). Недоступный журнал — `true`.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        match &*self.state {
            LinkState::Running(running) => running.control.wait_until_idle(timeout),
            LinkState::Unavailable { .. } => true,
        }
    }

    /// Исходы исполненных просьб (диагностика и тесты).
    pub fn drain_outcomes(&self) -> Vec<ControlOutcome> {
        match &*self.state {
            LinkState::Running(running) => running.control.drain_outcomes(),
            LinkState::Unavailable { .. } => Vec::new(),
        }
    }

    /// Журнал записей для рекордера видео. Недоступный журнал даёт «выключенный»: рекордер работает как раньше.
    pub fn recording_journal(&self) -> RecordingJournal {
        match &*self.state {
            LinkState::Running(running) => RecordingJournal::connected(
                Arc::clone(&running.service),
                running.sink.clone(),
                running.identity.clone(),
                running.thermal.clone(),
            ),
            LinkState::Unavailable { .. } => RecordingJournal::off(),
        }
    }

    /// Подключает тепловую политику (владельца показаний): рекордер видео берёт у неё уровень нагрева на старте
    /// записи для заголовка. Политика создаётся позже журнала, поэтому подключается отдельно и один раз; копии
    /// показаний журнал не держит. `false` — журнала нет или политика уже подключена.
    pub fn attach_thermal_policy(&self, policy: Arc<ThermalPolicy>) -> bool {
        match &*self.state {
            LinkState::Running(running) => running.thermal.attach(policy),
            LinkState::Unavailable { .. } => false,
        }
    }

    /// Паника в потоке приложения: событие в очередь журнала (`try_send`, без замков), файл допишет поток записи.
    pub fn note_panic(&self, thread_name: &str, message: &str) {
        if let LinkState::Running(running) = &*self.state {
            running.service.note_panic(thread_name, message);
        }
    }
}

/// Владелец жизни журнала: держит поток управления.
pub struct FlightRecorder {
    link: FlightRecorderLink,
    /// Поток управления живёт, пока жив владелец.
    _control: Option<JournalControl>,
}

impl FlightRecorder {
    /// Создаёт журнал по конфигу запуска. Никогда не падает: любой отказ — недоступный журнал с причиной в логе.
    pub fn start(launch: &FlightRecorderLaunch, identity: RecorderIdentity) -> Self {
        match Self::try_start(launch, identity) {
            Ok(recorder) => recorder,
            Err(reason) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    %reason,
                    "журнал «чёрный ящик» недоступен: камера работает без него, тумблер в настройках остаётся"
                );
                Self::unavailable(reason)
            }
        }
    }

    /// Журнала нет (в тестах и когда запуск не дал каталога).
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            link: FlightRecorderLink::unavailable(reason),
            _control: None,
        }
    }

    fn try_start(launch: &FlightRecorderLaunch, identity: RecorderIdentity) -> Result<Self, String> {
        let Some(directory) = launch.directory() else {
            return Err("Kotlin не прислал каталог журналов (flight_recorder.directory)".to_owned());
        };
        let service = JournalService::new(launch.journal_config().clone(), JournalDirectory::new(directory))
            .map_err(|error| format!("служба журнала не создана: {error}"))?;
        let service = Arc::new(service);
        let control = JournalControl::spawn(Arc::clone(&service))
            .map_err(|error| format!("поток управления журналом не запущен: {error}"))?;
        let sink = service.sink();
        let running = Running {
            service,
            control: control.handle(),
            sink,
            identity,
            launch: launch.clone(),
            thermal: ThermalSource::default(),
        };
        Ok(Self {
            link: FlightRecorderLink {
                state: Arc::new(LinkState::Running(Box::new(running))),
            },
            _control: Some(control),
        })
    }

    /// Ссылка для остальных частей приложения.
    pub fn link(&self) -> &FlightRecorderLink {
        &self.link
    }
}
