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

use frame_journal::{AppInfo, DeviceInfo, JournalDirectory, JournalService, JournalSink, SimulatorRun};
use render_loop::config::VideoPerformanceHint;
use settings_contract::DebugSettings;
use shell_contract::power::{BatterySampleSource, BatteryStateSource};
use shell_contract::thermal_policy::ThermalPolicy;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::turns;

use super::battery_current::{
    BatteryCurrentCounters, BatteryCurrentSampler, BatteryCurrentSettings, DeviceCurrentConvention,
};
use super::control::{ControlHandle, ControlOutcome, JournalControl, PostOutcome};
use super::environment::EnvironmentSampler;
use super::environment_mapping::performance_hint_mode_of;
use super::journal_time::{JournalTime, JournalTimeAttachment};
use super::launch::FlightRecorderLaunch;
use super::recording_journal::RecordingJournal;
use super::start_environment::StartEnvironmentSource;
use super::thermal::ThermalJournal;
use crate::runtime_config::{BuildType, RuntimeConfig};

#[cfg(not(target_os = "android"))]
#[path = "run_journal.rs"]
mod run_journal;
#[cfg(not(target_os = "android"))]
pub(crate) use run_journal::RunCoverage;
#[cfg(not(target_os = "android"))]
pub use run_journal::RunJournalRefusal;

/// Страховка от зависшего служебного потока в пошаговом режиме; на результат прогона не влияет.
const STEPPED_SERVICE_WAIT: Duration = Duration::from_secs(30);
const LOG_TARGET: &str = "fasticamera::flight_recorder";

/// Кто записывает: сборка приложения и телефон. Попадает в заголовок каждого журнала записи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecorderIdentity {
    pub app: AppInfo,
    pub device: DeviceInfo,
    /// Ревизия сборки (git): служба кладёт её в заголовок каждого файла журнала (`header.app.revision`, схема 3), чтобы
    /// по любому журналу было видно, каким кодом он снят. `None` — сборка без ревизии (на ПК; поле в заголовке не пишется).
    pub build_revision: Option<String>,
    /// Прогон симулятора (`header.simulator`): настольная сборка задаёт его перед стартом журнала. `None` — камера
    /// настоящая (так всегда на Android), заголовок прежний.
    pub simulator: Option<SimulatorRun>,
}

impl RecorderIdentity {
    /// Кто записывает, по конфигу запуска: версия crate-а, тип сборки (`debug`/`release`) и модель телефона
    /// (Kotlin присылает её секцией `device`; нет секции — честное `unknown`, а не выдуманное значение).
    pub fn from_config(config: &RuntimeConfig) -> Self {
        let build_type = match config.build_type() {
            BuildType::Debug => "debug",
            BuildType::Release => "release",
        };
        Self {
            app: AppInfo {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                build_type: build_type.to_owned(),
            },
            device: DeviceInfo {
                model: config.device().model.clone().unwrap_or_else(|| "unknown".to_owned()),
            },
            build_revision: crate::build_info::BuildInfo::current().git_revision.map(str::to_owned),
            simulator: None,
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
    /// Нагрев, питание и режим подсказки для заголовков записей; части подключаются позже журнала
    /// (`attach_thermal_policy`, `attach_battery_source`, `attach_performance_hint`).
    environment: StartEnvironmentSource,
    /// Ток и напряжение батареи раз в секунду; источник подключается позже журнала (`attach_battery_current`).
    battery_current: BatteryCurrentSampler,
    /// Часы меток службы; часы приложения привязываются сборкой (`attach_time`).
    time: JournalTime,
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

    /// Привязывает часы приложения: все метки записей (и границы, и пакеты файла) идут с той же шкалы, что и кадры.
    /// Зовёт общая сборка приложения первым шагом; повторная привязка отклоняется и пишется в лог.
    pub fn attach_time(&self, time: SharedTimeSource) -> JournalTimeAttachment {
        let LinkState::Running(running) = &*self.state else {
            return JournalTimeAttachment::Unavailable;
        };
        let attachment = running.time.attach(time);
        if attachment == JournalTimeAttachment::AlreadyAttached {
            tracing::warn!(target: LOG_TARGET, "часы журнала уже привязаны: новые не взяты, шкала меток прежняя");
        }
        attachment
    }

    /// Передаёт журналу группу настроек Debug целиком (тумблер, слои, сетка): желаемое состояние = настройки с учётом
    /// переопределений запуска (`launch_override`, слои и сетка из конфига запуска сильнее настроек). Не ждёт:
    /// просьба уходит управляющему потоку (см. `control.rs`).
    pub fn post_debug_settings(&self, settings: DebugSettings) -> PostOutcome {
        match &*self.state {
            LinkState::Running(running) => {
                let outcome = running.control.post_desired(running.launch.desired_for(settings));
                self.finish_posted_in_stepped_mode();
                outcome
            }
            LinkState::Unavailable { .. } => PostOutcome::Unavailable,
        }
    }

    /// Просит очистить закрытые журналы (открытый не трогается). Не ждёт; исход — в логе и в `drain_outcomes`.
    pub fn post_clear(&self) -> PostOutcome {
        match &*self.state {
            LinkState::Running(running) => {
                let outcome = running.control.post_clear();
                self.finish_posted_in_stepped_mode();
                outcome
            }
            LinkState::Unavailable { .. } => PostOutcome::Unavailable,
        }
    }

    /// Пошаговый режим: участник дожидается служебного потока внутри своего хода. Иначе журнал включился бы в
    /// случайный момент прогона и состав записей зависел бы от загрузки ПК. На телефоне — ничего.
    fn finish_posted_in_stepped_mode(&self) {
        if turns::driven_by_steps() && !self.wait_until_idle(STEPPED_SERVICE_WAIT) {
            tracing::error!(target: LOG_TARGET, "служебный поток журнала не закончил за срок: прогон недетерминирован");
        }
    }

    /// Ждёт, пока управляющий поток исполнит все принятые просьбы, а поток чтения батареи обработает принятые
    /// показания (тесты, остановка). Недоступный журнал — `true`.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        match &*self.state {
            LinkState::Running(running) => {
                running.control.wait_until_idle(timeout) && running.environment.power.flush(timeout)
            }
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
                running.environment.clone(),
                running.time.clone(),
            ),
            LinkState::Unavailable { .. } => RecordingJournal::off(),
        }
    }

    /// Подключает тепловую политику (владельца показаний): рекордер видео берёт у неё уровень нагрева на старте
    /// записи для заголовка. Политика создаётся позже журнала, поэтому подключается отдельно и один раз; копии
    /// показаний журнал не держит. `false` — журнала нет или политика уже подключена.
    pub fn attach_thermal_policy(&self, policy: Arc<ThermalPolicy>) -> bool {
        match &*self.state {
            LinkState::Running(running) => running.environment.thermal.attach(policy),
            LinkState::Unavailable { .. } => false,
        }
    }

    /// Подключает источник состояния батареи: с этого момента каждое показание монитора нагрева даёт `power_sample`
    /// (на потоке `fasticamera-journal-power`), а заголовок записи получает `power_at_start`. Источник создаётся
    /// вместе с оболочкой, позже журнала, поэтому подключается отдельно и один раз. `monitor_period` — период
    /// монитора нагрева: от него (и от `flight_recorder.environment` конфига запуска) зависит, как долго кэш батареи
    /// годится для заголовка. `false` — журнала нет, источник уже
    /// подключён или поток чтения не создан.
    pub fn attach_battery_source(&self, source: Arc<dyn BatteryStateSource>, monitor_period: Duration) -> bool {
        match &*self.state {
            LinkState::Running(running) => running
                .environment
                .power
                .attach_source(source, running.launch.environment().settings_for(monitor_period)),
            LinkState::Unavailable { .. } => false,
        }
    }

    /// Подключает источник тока батареи: пока журнал включён, раз в период (`flight_recorder.battery_current`) в него
    /// попадает `battery_current`. Источник — одно чтение «сейчас» без заявки на датчик, поэтому сценарии замера тока
    /// не мешают журналу и журнал не мешает им. Единица и знак тока — правила устройства (`convention`). Подключается
    /// отдельно и один раз, как и остальные части оболочки. `false` — журнала нет или источник уже подключён.
    pub fn attach_battery_current(
        &self,
        source: Arc<dyn BatterySampleSource>,
        convention: DeviceCurrentConvention,
    ) -> bool {
        match &*self.state {
            LinkState::Running(running) => running.battery_current.attach_source(
                source,
                BatteryCurrentSettings {
                    period: running.launch.battery_current().period(),
                    convention,
                    warn_every: running.launch.environment().failure_log_every(),
                },
            ),
            LinkState::Unavailable { .. } => false,
        }
    }

    /// Счётчики чтения тока батареи (диагностика и тесты); у недоступного журнала — нули.
    pub fn battery_current_counters(&self) -> BatteryCurrentCounters {
        match &*self.state {
            LinkState::Running(running) => running.battery_current.counters(),
            LinkState::Unavailable { .. } => BatteryCurrentCounters::default(),
        }
    }

    /// Фиксирует режим подсказки системе (ADPF) на эту сборку по тому же переключателю, что читает рендер
    /// (`render.video_path_ab.performance_hint`): режим попадает в заголовок каждой записи, чтобы инструмент
    /// отличал «подсказка выключена» от «слой выключен». `false` — журнала нет или режим уже зафиксирован.
    pub fn attach_performance_hint(&self, hint: VideoPerformanceHint) -> bool {
        match &*self.state {
            LinkState::Running(running) => running
                .environment
                .attach_performance_hint(performance_hint_mode_of(hint)),
            LinkState::Unavailable { .. } => false,
        }
    }

    /// Журнал показаний монитора нагрева для маршрутизатора событий: `thermal_changed` на смену уровня и
    /// `power_sample` на каждое показание. Недоступный журнал даёт «выключенный».
    pub fn thermal_journal(&self) -> ThermalJournal {
        match &*self.state {
            LinkState::Running(running) => ThermalJournal::new(running.sink.clone(), running.environment.power.clone()),
            LinkState::Unavailable { .. } => ThermalJournal::default(),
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
        // Ревизия — свойство процесса: задаётся службе один раз, а не каждому старту записи.
        let service = match &identity.build_revision {
            Some(revision) => service.with_build_revision(revision.clone()),
            None => service,
        };
        let service = match &identity.simulator {
            Some(run) => service.with_simulator_run(run.clone()),
            None => service,
        };
        // Пошаговый прогон: состав журнала не должен зависеть от того, успел ли поток записи освободить очередь.
        let service = if turns::driven_by_steps() {
            service.with_producers_waiting_for_room()
        } else {
            service
        };
        // Часы меток — связка: приложение привяжет к ней свои часы позже (`FlightRecorderLink::attach_time`).
        let time = JournalTime::default();
        let service = Arc::new(service.with_clock(Arc::new(time.clone())));
        let sink = service.sink();
        let environment = StartEnvironmentSource::new(EnvironmentSampler::new(sink.clone()));
        // Журнал включился (желаемое состояние применено) — выборка питания греет кэш батареи на СВОЁМ потоке: так
        // старт записи берёт готовое состояние и не ждёт чтения (E10). Не включился — вызов ничего не делает.
        let power = environment.power.clone();
        // Тот же момент запускает чтение тока (поток чтения сам выйдет, когда журнал выключат).
        let battery_current = BatteryCurrentSampler::new(sink.clone());
        let battery_current_hook = battery_current.clone();
        let control = JournalControl::spawn(
            Arc::clone(&service),
            Box::new(move || {
                power.note_journal_enabled();
                battery_current_hook.note_journal_active();
            }),
        )
        .map_err(|error| format!("поток управления журналом не запущен: {error}"))?;
        let running = Running {
            service,
            control: control.handle(),
            environment,
            battery_current,
            sink,
            identity,
            launch: launch.clone(),
            time,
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
