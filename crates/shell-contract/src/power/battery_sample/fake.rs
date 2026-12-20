//! Подставной источник полного показания батареи: тест кладёт очередь ответов и читает счётчик чтений.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{BatterySample, BatterySampleSource, BatteryStateError, CurrentNowUnit};

#[derive(Debug, Default)]
struct FakeState {
    /// Ответы по порядку чтений; когда очередь пуста, отвечает `steady`.
    scripted: VecDeque<Result<BatterySample, BatteryStateError>>,
    /// Ответ, когда очередь пуста (`None` — «платформа не подключена»).
    steady: Option<Result<BatterySample, BatteryStateError>>,
    reads: u64,
    /// Единица, которую запросило последнее чтение (тест проверяет, что потребитель передал единицу из конфига).
    last_unit: Option<CurrentNowUnit>,
}

/// Fake-источник: считает чтения, отвечает по сценарию.
#[derive(Debug, Default)]
pub struct FakeBatterySampleSource {
    state: Mutex<FakeState>,
}

impl FakeBatterySampleSource {
    /// Источник, который на каждое чтение отвечает `sample`.
    pub fn always(sample: BatterySample) -> Self {
        let source = Self::default();
        source.lock().steady = Some(Ok(sample));
        source
    }

    /// Источник, который на каждое чтение отвечает ошибкой `error`.
    pub fn always_failing(error: BatteryStateError) -> Self {
        let source = Self::default();
        source.lock().steady = Some(Err(error));
        source
    }

    /// Следующее чтение вернёт `answer` (по порядку вызовов, затем — постоянный ответ).
    pub fn push_answer(&self, answer: Result<BatterySample, BatteryStateError>) {
        self.lock().scripted.push_back(answer);
    }

    /// Новый постоянный ответ для чтений, когда очередь пуста.
    pub fn set_steady(&self, answer: Result<BatterySample, BatteryStateError>) {
        self.lock().steady = Some(answer);
    }

    /// Сколько раз источник читали с начала жизни.
    pub fn reads(&self) -> u64 {
        self.lock().reads
    }

    /// Единица тока, которую запросило последнее чтение; `None` — ещё ни разу не читали.
    pub fn last_requested_unit(&self) -> Option<CurrentNowUnit> {
        self.lock().last_unit
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        // Под замком только счётчик и очередь: паника там невозможна, чужая паника состояние не портит.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BatterySampleSource for FakeBatterySampleSource {
    fn battery_sample_now(&self, current_now_unit: CurrentNowUnit) -> Result<BatterySample, BatteryStateError> {
        let mut state = self.lock();
        state.reads += 1;
        state.last_unit = Some(current_now_unit);
        if let Some(answer) = state.scripted.pop_front() {
            return answer;
        }
        state.steady.clone().unwrap_or(Err(BatteryStateError::NotAttached))
    }
}
