//! Подставной источник состояния батареи: тест кладёт очередь ответов и читает счётчик чтений.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{BatteryState, BatteryStateError, BatteryStateSource};

#[derive(Debug, Default)]
struct FakeState {
    /// Ответы по порядку чтений; когда очередь пуста, отвечает `steady`.
    scripted: VecDeque<Result<BatteryState, BatteryStateError>>,
    /// Ответ, когда очередь пуста (`None` — «платформа не подключена»).
    steady: Option<Result<BatteryState, BatteryStateError>>,
    reads: u64,
}

/// Fake-источник: считает чтения, отвечает по сценарию.
#[derive(Debug, Default)]
pub struct FakeBatteryStateSource {
    state: Mutex<FakeState>,
}

impl FakeBatteryStateSource {
    /// Источник, который на каждое чтение отвечает `state`.
    pub fn always(state: BatteryState) -> Self {
        let source = Self::default();
        source.lock().steady = Some(Ok(state));
        source
    }

    /// Источник, который на каждое чтение отвечает ошибкой `error`.
    pub fn always_failing(error: BatteryStateError) -> Self {
        let source = Self::default();
        source.lock().steady = Some(Err(error));
        source
    }

    /// Следующее чтение вернёт `answer` (по порядку вызовов, затем — постоянный ответ).
    pub fn push_answer(&self, answer: Result<BatteryState, BatteryStateError>) {
        self.lock().scripted.push_back(answer);
    }

    /// Новый постоянный ответ для чтений, когда очередь пуста.
    pub fn set_steady(&self, answer: Result<BatteryState, BatteryStateError>) {
        self.lock().steady = Some(answer);
    }

    /// Сколько раз источник читали с начала жизни.
    pub fn reads(&self) -> u64 {
        self.lock().reads
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        // Под замком только счётчик и очередь: паника там невозможна, чужая паника состояние не портит.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BatteryStateSource for FakeBatteryStateSource {
    fn battery_state_now(&self) -> Result<BatteryState, BatteryStateError> {
        let mut state = self.lock();
        state.reads += 1;
        if let Some(answer) = state.scripted.pop_front() {
            return answer;
        }
        state.steady.clone().unwrap_or(Err(BatteryStateError::NotAttached))
    }
}
