//! Вывод сценариев для теста: собирает стадии и итог так, как их читает человек у logcat телефона.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use fasticamera::scenario::ScenarioReport;
use fasticamera::scenario::observing::{RepeatOutcome, ScenarioOutput, StageLine};
use serde_json::Value;

/// Итог сценария глазами теста: JSON отчёта (`status`, `scenario`, `report`/`error`).
pub type ReportJson = Value;

/// Приёмник вывода сценариев. Отдаётся приложению как `scenario_output`; тест держит читающую половину.
pub struct CollectingOutput {
    stages: Arc<Mutex<Vec<Value>>>,
    results: Sender<ReportJson>,
}

/// Читающая половина: то, что приложение вывело наружу.
pub struct OutputReader {
    stages: Arc<Mutex<Vec<Value>>>,
    results: Receiver<ReportJson>,
}

/// Пара «писатель — читатель»: писатель уходит в приложение, читатель остаётся в тесте.
pub fn collecting_output() -> (CollectingOutput, OutputReader) {
    let stages = Arc::new(Mutex::new(Vec::new()));
    let (results_sender, results_receiver) = mpsc::channel();
    (
        CollectingOutput {
            stages: Arc::clone(&stages),
            results: results_sender,
        },
        OutputReader {
            stages,
            results: results_receiver,
        },
    )
}

impl ScenarioOutput for CollectingOutput {
    fn stage(&mut self, line: StageLine) {
        let json = serde_json::to_value(line).expect("стадия сериализуется");
        self.stages.lock().unwrap_or_else(PoisonError::into_inner).push(json);
    }

    fn result(&mut self, report: ScenarioReport) {
        let json = serde_json::to_value(report).expect("итог сериализуется");
        // Читателя уже нет — итог никому не нужен (тест закончился раньше приложения).
        let _reader_gone = self.results.send(json);
    }

    fn repeat_last_result(&mut self) -> RepeatOutcome {
        // Повтор итога тесту не нужен: он ждёт ровно один.
        RepeatOutcome::NothingToRepeat
    }
}

impl OutputReader {
    /// Ждёт итог сценария. `Err` — текст о том, чего именно не дождались (с последними стадиями).
    pub fn wait_result(&self, timeout: Duration) -> Result<ReportJson, String> {
        match self.results.recv_timeout(timeout) {
            Ok(report) => Ok(report),
            Err(RecvTimeoutError::Timeout) => Err(format!(
                "итога сценария нет за {timeout:?}; стадии: {:?}",
                self.stage_names()
            )),
            Err(RecvTimeoutError::Disconnected) => Err("приложение закрыло вывод, не дав итога".to_owned()),
        }
    }

    /// Итог, если он уже пришёл (без ожидания).
    pub fn try_result(&self) -> Option<ReportJson> {
        self.results.try_recv().ok()
    }

    /// Имена стадий по порядку.
    pub fn stage_names(&self) -> Vec<String> {
        self.stages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|stage| stage["stage"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
}
