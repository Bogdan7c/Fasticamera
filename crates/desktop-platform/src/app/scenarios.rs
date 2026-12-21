//! Наблюдающие сценарии приложения по просьбе агента (`sim-08`): тот же сценарий, что на телефоне запускают из adb.
//!
//! Строки сценариев по-прежнему уходят в журнал процесса (как в logcat), а сборка вдобавок их копит: агент
//! получает стадии и итог ответом на команду.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use fasticamera::app_assembly::AssembledApp;
use fasticamera::event_router::LogcatScenarioOutput;
use fasticamera::scenario::observing::{RepeatOutcome, ScenarioOutput, StageLine};
use fasticamera::scenario::{Scenario, ScenarioError, ScenarioReport};
use serde_json::Value;

/// Приложение настольной сборки, общее для владельца и тех, кто запускает в нём сценарии; `None` — остановлено.
pub type SharedApp = Arc<Mutex<Option<AssembledApp>>>;

/// Что вывел последний запущенный сценарий.
#[derive(Debug, Default)]
struct Collected {
    /// Имя ожидаемого сценария.
    scenario: String,
    stages: Vec<Value>,
    report: Option<Value>,
}

/// Общий сборщик строк сценариев.
#[derive(Debug, Default)]
pub struct ScenarioRecord {
    collected: Mutex<Collected>,
    finished: Condvar,
}

/// Вывод сценариев настольной сборки.
pub struct DesktopScenarioOutput {
    log: LogcatScenarioOutput,
    record: Arc<ScenarioRecord>,
}

impl DesktopScenarioOutput {
    pub fn new(record: Arc<ScenarioRecord>) -> Self {
        Self {
            log: LogcatScenarioOutput::default(),
            record,
        }
    }
}

impl ScenarioOutput for DesktopScenarioOutput {
    fn stage(&mut self, line: StageLine) {
        let mut collected = self.record.collected.lock().unwrap_or_else(PoisonError::into_inner);
        if collected.scenario == line.scenario {
            match serde_json::to_value(&line) {
                Ok(json) => collected.stages.push(json),
                Err(error) => tracing::warn!(%error, stage = line.stage, "стадия сценария не сериализована"),
            }
        }
        drop(collected);
        self.log.stage(line);
    }

    fn result(&mut self, report: ScenarioReport) {
        let mut collected = self.record.collected.lock().unwrap_or_else(PoisonError::into_inner);
        if collected.scenario == report.scenario {
            match serde_json::to_value(&report) {
                Ok(json) => {
                    collected.report = Some(json);
                    self.record.finished.notify_all();
                }
                Err(error) => tracing::warn!(%error, "итог сценария не сериализован"),
            }
        }
        drop(collected);
        self.log.result(report);
    }

    fn repeat_last_result(&mut self) -> RepeatOutcome {
        self.log.repeat_last_result()
    }
}

/// Итог запуска сценария.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenarioRun {
    /// Отчёт сценария (`status`, `scenario`, `report` или `error`).
    pub report: Value,
    /// Стадии по порядку.
    pub stages: Vec<Value>,
}

/// Почему сценарий не дал итога.
#[derive(Debug, thiserror::Error)]
pub enum ScenarioRunError {
    #[error(transparent)]
    Unknown(#[from] ScenarioError),
    #[error("сценарий {0} не наблюдающий: в запущенном приложении его не исполнить")]
    NotObserving(String),
    #[error("приложение остановлено")]
    Stopped,
    #[error("маршрутизатор не принял сценарий: {0}")]
    Refused(String),
    #[error("итога сценария {name} нет за {timeout:?}")]
    Timeout { name: String, timeout: Duration },
}

/// Запуск сценариев в приложении.
#[derive(Clone)]
pub struct ScenarioRunner {
    app: SharedApp,
    record: Arc<ScenarioRecord>,
    /// Сценарии идут по одному: сборщик держит строки одного запуска.
    turn: Arc<Mutex<()>>,
}

impl ScenarioRunner {
    pub fn new(app: SharedApp, record: Arc<ScenarioRecord>) -> Self {
        Self {
            app,
            record,
            turn: Arc::default(),
        }
    }

    /// Запускает сценарий `name` и ждёт его итог не дольше `timeout`.
    pub fn run(&self, name: &str, timeout: Duration) -> Result<ScenarioRun, ScenarioRunError> {
        let scenario = Scenario::parse(name)?
            .observing()
            .ok_or_else(|| ScenarioRunError::NotObserving(name.to_owned()))?;
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        *self.record.collected.lock().unwrap_or_else(PoisonError::into_inner) = Collected {
            scenario: name.to_owned(),
            ..Collected::default()
        };
        match &*self.app.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(app) => app.start_observing(scenario).map_err(ScenarioRunError::Refused)?,
            None => return Err(ScenarioRunError::Stopped),
        }
        let deadline = Instant::now() + timeout;
        let mut collected = self.record.collected.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(report) = collected.report.take() {
                return Ok(ScenarioRun {
                    report,
                    stages: std::mem::take(&mut collected.stages),
                });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ScenarioRunError::Timeout {
                    name: name.to_owned(),
                    timeout,
                });
            }
            collected = self
                .record
                .finished
                .wait_timeout(collected, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}
