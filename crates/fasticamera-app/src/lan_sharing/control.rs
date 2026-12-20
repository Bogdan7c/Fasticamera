//! Общее состояние владельца раздачи: что хочет человек, на экране ли приложение, что с сервером и что сказать
//! экрану. Всё под ОДНИМ замком, поэтому факт для экрана всегда следует за последним намерением.
//!
//! # Инварианты
//! * Сервер нужен, только когда намерение «вкл» И приложение на экране И владелец не закрыт ([`State::wanted`]).
//! * Любая смена желаемого (намерение, видимость, закрытие) двигает `generation`. Факт для экрана публикуется
//!   только от имени ТЕКУЩЕГО поколения ([`Control::publish`]): запоздавший результат прежнего включения не
//!   перекрывает последний факт («вкл → выкл → вкл» не показывает адрес первого включения).
//! * Замок держится только на чтение и запись полей: запуск и остановка сервера (сеть, потоки) идут без него.
//! * Сервер закрывается ТОЛЬКО потоком владельца ([`Control::close_server`]); вызывающие потоки (рендер, маршрутизатор
//!   событий) лишь меняют желаемое и, на паузе приложения, ограниченно ждут закрытия порта.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};
use lan_share::{LanShareServer, SceneShelf, ShareIdentity, ShelfReadiness, StartError};
use thiserror::Error;

use super::addresses::NetworkAddresses;
use super::runner;
use super::section::SharingSettings;
use super::services::build_services;
use super::sigpipe::ensure_sigpipe_ignored;
use super::telemetry::{SharingPhase, SharingTelemetry};

const LOG_TARGET: &str = "fasticamera::lan_sharing";

/// Всё, что владельцу раздачи нужно извне.
pub struct SharingParts {
    /// Полка сцен (каталог приложения).
    pub shelf: Arc<dyn SceneShelf>,
    /// Кто мы: поля ответа `/v1/info`.
    pub identity: ShareIdentity,
    /// Настройки сервера и сроки владельца.
    pub settings: SharingSettings,
    /// Откуда берётся адрес Wi-Fi.
    pub addresses: Arc<dyn NetworkAddresses>,
}

/// Состояние нити владельца.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerSlot {
    /// Нити нет: выключено, ни потока, ни порта.
    Absent,
    /// Нить работает (запускает, обслуживает или останавливает сервер).
    Alive,
}

/// Состояние сервера.
enum ServerSlot {
    /// Порта нет.
    Closed,
    /// Нить запускает сервер (замок отпущен на время запуска).
    Starting,
    /// Сервер работает.
    Running(LanShareServer),
    /// Нить останавливает сервер (замок отпущен на время остановки).
    Stopping,
}

impl ServerSlot {
    fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

struct State {
    intent: SceneSharingSwitch,
    visible: bool,
    terminated: bool,
    generation: u64,
    runner: RunnerSlot,
    server: ServerSlot,
    status: SceneSharingStatus,
}

impl State {
    /// Нужен ли сейчас работающий сервер.
    fn wanted(&self) -> bool {
        self.intent.is_on() && self.visible && !self.terminated
    }
}

/// Почему сервер не запустился.
#[derive(Debug, Error)]
pub(super) enum StartFailure {
    /// Не удалось игнорировать `SIGPIPE`: без него обрыв клиента может убить процесс.
    #[error("не удалось игнорировать SIGPIPE: {0}")]
    Signal(#[source] std::io::Error),
    /// Сервер не запустился (порт занят, сбой сокета).
    #[error("{0}")]
    Server(#[source] StartError),
}

/// Итог попытки запуска.
pub(super) enum StartOutcome {
    /// Сервер слушает этот порт.
    Started { port: u16 },
    /// Пока запускали, желаемое поменялось: сервер не оставлен.
    Superseded,
    /// Не запустился.
    Failed(StartFailure),
}

/// Общее состояние раздачи: его держат ручка приложения и нить владельца.
pub(super) struct Control {
    deps: SharingParts,
    state: Mutex<State>,
    /// Нить владельца ждёт на нём перемен желаемого.
    changed: Condvar,
    /// Ждущие закрытия порта и выхода нити (пауза приложения, закрытие владельца).
    settled: Condvar,
    /// Растёт при каждой смене факта для экрана: экран сверяется с ним без замка.
    status_version: AtomicU64,
}

impl Control {
    pub(super) fn new(deps: SharingParts, initial_intent: SceneSharingSwitch) -> Arc<Self> {
        let control = Arc::new(Self {
            deps,
            state: Mutex::new(State {
                intent: initial_intent,
                // Владелец собирается при старте приложения, то есть на экране; смену видимости сообщает маршрутизатор
                // событий (`Paused` и `Resumed`).
                visible: true,
                terminated: false,
                generation: 0,
                runner: RunnerSlot::Absent,
                server: ServerSlot::Closed,
                status: SceneSharingStatus::Off,
            }),
            changed: Condvar::new(),
            settled: Condvar::new(),
            status_version: AtomicU64::new(0),
        });
        {
            let mut state = control.lock();
            Self::apply_wish_change(&control, &mut state);
        }
        control
    }

    pub(super) fn deps(&self) -> &SharingParts {
        &self.deps
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ---- Что хочет приложение ---------------------------------------------------------------------------------

    /// Намерение человека (тумблер). Не блокирует: меняет желаемое и будит нить.
    pub(super) fn set_intent(self: &Arc<Self>, switch: SceneSharingSwitch) {
        let mut state = self.lock();
        if state.intent == switch {
            return;
        }
        state.intent = switch;
        Self::apply_wish_change(self, &mut state);
    }

    /// Приложение на экране или ушло с него. Не блокирует.
    pub(super) fn set_visible(self: &Arc<Self>, visible: bool) {
        let mut state = self.lock();
        if state.visible == visible {
            return;
        }
        state.visible = visible;
        Self::apply_wish_change(self, &mut state);
    }

    /// Владелец закрывается: сервер не нужен больше никогда. Ждёт, пока порт закроется и нить выйдет, но не дольше
    /// `timeout` (остановка сервера ограничена по времени и снаружи).
    pub(super) fn terminate(self: &Arc<Self>, timeout: Duration) {
        {
            let mut state = self.lock();
            if state.terminated {
                return;
            }
            state.terminated = true;
            Self::apply_wish_change(self, &mut state);
        }
        let state = self.lock();
        let (_state, wait) = self
            .settled
            .wait_timeout_while(state, timeout, |state| {
                !state.server.is_closed() || state.runner != RunnerSlot::Absent
            })
            .unwrap_or_else(PoisonError::into_inner);
        if wait.timed_out() {
            tracing::warn!(target: LOG_TARGET, "владелец раздачи закрыт, но нить не вышла в срок");
        }
    }

    /// Ждёт закрытия порта не дольше `timeout`; `false` — срок вышел (остановка продолжается в фоне).
    pub(super) fn wait_until_port_closed(&self, timeout: Duration) -> bool {
        let state = self.lock();
        let (_state, wait) = self
            .settled
            .wait_timeout_while(state, timeout, |state| !state.server.is_closed())
            .unwrap_or_else(PoisonError::into_inner);
        !wait.timed_out()
    }

    /// Желаемое изменилось: новое поколение, новый факт для экрана, нить разбужена (и запущена, если её не было).
    fn apply_wish_change(this: &Arc<Self>, state: &mut State) {
        state.generation += 1;
        // До ответа нити: «запускается», если сервер нужен; иначе порт закрыт, и это тоже факт.
        let status = if state.wanted() {
            SceneSharingStatus::Starting
        } else {
            SceneSharingStatus::Off
        };
        this.store_status(state, status);
        this.changed.notify_all();
        if state.wanted() && state.runner == RunnerSlot::Absent {
            state.runner = RunnerSlot::Alive;
            if let Err(error) = runner::spawn(Arc::clone(this)) {
                state.runner = RunnerSlot::Absent;
                tracing::error!(target: LOG_TARGET, %error, "поток владельца раздачи не запустился");
                this.store_status(state, SceneSharingStatus::Failed);
            }
        }
    }

    fn store_status(&self, state: &mut State, status: SceneSharingStatus) {
        if state.status != status {
            state.status = status;
            self.status_version.fetch_add(1, Ordering::Release);
        }
    }

    // ---- Что видит экран и журнал -----------------------------------------------------------------------------

    /// Текущее поколение желаемого (для проверки, что устаревшие факты отвергаются).
    #[cfg(test)]
    pub(super) fn generation_for_tests(&self) -> u64 {
        self.lock().generation
    }

    /// Ни нити, ни порта (проверка «выключено — ничего не работает»).
    #[cfg(test)]
    pub(super) fn is_idle(&self) -> bool {
        let state = self.lock();
        state.runner == RunnerSlot::Absent && state.server.is_closed()
    }

    pub(super) fn intent(&self) -> SceneSharingSwitch {
        self.lock().intent
    }

    /// Номер последнего факта для экрана (без замка).
    pub(super) fn status_version(&self) -> u64 {
        self.status_version.load(Ordering::Acquire)
    }

    /// Номер и текст последнего факта, прочитанные вместе.
    pub(super) fn status_snapshot(&self) -> (u64, SceneSharingStatus) {
        let state = self.lock();
        (self.status_version.load(Ordering::Acquire), state.status.clone())
    }

    pub(super) fn telemetry(&self) -> SharingTelemetry {
        let state = self.lock();
        let ServerSlot::Running(server) = &state.server else {
            return SharingTelemetry::OFF;
        };
        let stats = server.stats();
        let phase = match self.deps.shelf.readiness() {
            ShelfReadiness::Ready => SharingPhase::Serving,
            ShelfReadiness::WaitingForRecording => SharingPhase::WaitingForRecording,
        };
        SharingTelemetry {
            phase,
            connections: stats.active_connections,
            bytes_sent: stats.bytes_sent,
        }
    }

    // ---- Для нити владельца -----------------------------------------------------------------------------------

    /// Начало круга: поколение, для которого нужен сервер; `None` — сервер больше не нужен, и нить вышла
    /// (решение принято под замком, поэтому новый запрос запустит новую нить, а не потеряется).
    pub(super) fn begin_cycle(&self) -> Option<u64> {
        let mut state = self.lock();
        if state.wanted() {
            return Some(state.generation);
        }
        state.runner = RunnerSlot::Absent;
        self.settled.notify_all();
        None
    }

    /// Нужен ли ещё сервер для этого поколения.
    pub(super) fn is_current(&self, generation: u64) -> bool {
        let state = self.lock();
        state.generation == generation && state.wanted()
    }

    /// Публикует факт для экрана от имени поколения; `false` — поколение устарело, факт не принят.
    pub(super) fn publish(&self, generation: u64, status: SceneSharingStatus) -> bool {
        let mut state = self.lock();
        if state.generation != generation || !state.wanted() {
            return false;
        }
        self.store_status(&mut state, status);
        true
    }

    /// Ждёт перемены желаемого не дольше `timeout`.
    pub(super) fn wait_for_change(&self, generation: u64, timeout: Duration) {
        let state = self.lock();
        let _ = self
            .changed
            .wait_timeout_while(state, timeout, |state| state.generation == generation)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Порт работающего сервера.
    pub(super) fn running_port(&self) -> Option<u16> {
        match &self.lock().server {
            ServerSlot::Running(server) => Some(server.port()),
            _ => None,
        }
    }

    /// Запускает сервер для поколения. Замок на время запуска отпущен: рендер и маршрутизатор не ждут сеть.
    pub(super) fn start_server(&self, generation: u64) -> StartOutcome {
        {
            let mut state = self.lock();
            if state.generation != generation || !state.wanted() || !state.server.is_closed() {
                return StartOutcome::Superseded;
            }
            state.server = ServerSlot::Starting;
        }
        let started = ensure_sigpipe_ignored().map_err(StartFailure::Signal).and_then(|()| {
            let services = build_services(&self.deps.shelf, &self.deps.identity);
            LanShareServer::start(self.deps.settings.server.clone(), services).map_err(StartFailure::Server)
        });
        let mut state = self.lock();
        match started {
            Ok(server) if state.generation == generation && state.wanted() => {
                let port = server.port();
                state.server = ServerSlot::Running(server);
                StartOutcome::Started { port }
            }
            Ok(server) => {
                // Желаемое сменилось, пока сервер запускался: он больше не нужен, закрываем без замка.
                state.server = ServerSlot::Stopping;
                drop(state);
                server.stop();
                self.finish_stop();
                StartOutcome::Superseded
            }
            Err(failure) => {
                state.server = ServerSlot::Closed;
                self.settled.notify_all();
                StartOutcome::Failed(failure)
            }
        }
    }

    /// Закрывает сервер, если он работает: порт закрыт, соединения оборваны (в пределах срока сервера). Замок на время
    /// остановки отпущен.
    pub(super) fn close_server(&self) {
        let server = {
            let mut state = self.lock();
            match std::mem::replace(&mut state.server, ServerSlot::Stopping) {
                ServerSlot::Running(server) => server,
                other => {
                    state.server = other;
                    return;
                }
            }
        };
        server.stop();
        self.finish_stop();
    }

    fn finish_stop(&self) {
        self.lock().server = ServerSlot::Closed;
        self.settled.notify_all();
    }
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
