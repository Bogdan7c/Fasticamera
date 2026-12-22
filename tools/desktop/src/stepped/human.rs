//! Человек сцены: его записанные действия, разложенные по кадрам, на которых он их совершил.
//!
//! Место действия — метка сенсора кадра, ПОСЛЕ которого оно случилось: общая шкала обеих камер, поэтому неважно,
//! кадр какой камеры подаётся следующим. Действие совершается перед первым кадром, снятым позже этой метки.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use camera_source::stepping::MaterialFrame;
use desktop_platform::stepping::HumanInput;
use fasticamera::scene_replay::{
    ActionOutcome, HumanAction, HumanActionPort, RecordOrigin, SceneActionsError, ScheduledAction, scheduled_actions,
};
use scene_inputs::{JournalInputsState, SceneInputs};
use serde::Serialize;

use super::args::{RecordedActions, VideoRecord};

/// Почему действия человека не прочитались.
#[derive(Debug, thiserror::Error)]
pub enum HumanError {
    /// Сцена или размещение действий среди кадров.
    #[error(transparent)]
    Scene(#[from] SceneActionsError),
    /// Журнал при сцене есть, но прочитать его нельзя.
    #[error("{0}; сыграть без действий человека: --actions none")]
    Journal(String),
}

/// Что вышло из одного записанного действия.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepeatedAction {
    /// Вид, как в журнале.
    pub kind: &'static str,
    /// Номер записи в журнале сцены.
    pub scene_n: u64,
    /// Кадр материала, перед которым действие совершено; `null` — ещё в подготовке.
    pub before_frame: Option<u64>,
    /// Почему не подано; `null` — отдано владельцу. Что владелец решил, говорит журнал прогона (`origin: recorded`):
    /// движок вправе отвергнуть команду, которую камера не умеет.
    pub refused: Option<String>,
}

/// Руки сцены: очередь несовершённых действий и отчёт о совершённых.
pub struct SceneHuman {
    port: HumanActionPort,
    state: Mutex<HumanState>,
}

#[derive(Default)]
struct HumanState {
    ahead: VecDeque<ScheduledAction>,
    done: Vec<RepeatedAction>,
}

/// Читает действия сцены и оставляет те, что просил агент. Сцена без записей-входов (старая схема журнала) — не
/// ошибка: повторять в ней нечего, и итог говорит об этом пустым списком.
///
/// # Errors
/// Сцена не читается.
pub fn recorded_actions(
    scene: &Path,
    chosen: &RecordedActions,
    video: VideoRecord,
) -> Result<Vec<ScheduledAction>, HumanError> {
    if *chosen == RecordedActions::Nobody || !has_recorded_inputs(scene)? {
        return Ok(Vec::new());
    }
    Ok(scheduled_actions(scene)?
        .into_iter()
        .filter(|scheduled| {
            chosen.keeps(scheduled.kind) && !(video == VideoRecord::WholeRun && is_record_button(&scheduled.action))
        })
        .collect())
}

/// Есть ли в сцене записи-входы. Журнал, который есть, но не читается, — ошибка: молча сыграть такую сцену без
/// человека значило бы соврать.
fn has_recorded_inputs(scene: &Path) -> Result<bool, HumanError> {
    let inputs = SceneInputs::open(scene).map_err(SceneActionsError::Scene)?;
    match inputs.journal() {
        JournalInputsState::Available(_) => Ok(true),
        JournalInputsState::PredatesInputs { .. } | JournalInputsState::Absent(_) => Ok(false),
        JournalInputsState::Unreadable(problem) => Err(HumanError::Journal(problem.to_string())),
    }
}

/// Когда запись ведёт прогон, записанные «старт» и «стоп» оборвали бы её вместе с журналом.
fn is_record_button(action: &HumanAction) -> bool {
    matches!(action, HumanAction::RecordStart | HumanAction::RecordStop)
}

impl SceneHuman {
    /// Человек с этими действиями впереди.
    pub fn new(port: HumanActionPort, actions: Vec<ScheduledAction>) -> Arc<Self> {
        Arc::new(Self {
            port,
            state: Mutex::new(HumanState {
                ahead: actions.into(),
                done: Vec::new(),
            }),
        })
    }

    /// Совершает всё, что человек сделал до кадра `first`, снятого в `first_scene_ns`: отрезок начинается с того
    /// состояния, до которого он довёл приложение. Возвращает, сколько действий было.
    pub fn catch_up(&self, first_scene_ns: i64) -> usize {
        self.act_until(first_scene_ns, None)
    }

    /// Что вышло из совершённых действий, по порядку.
    pub fn report(&self) -> Vec<RepeatedAction> {
        self.lock().done.clone()
    }

    fn act_until(&self, scene_ns: i64, before_frame: Option<u64>) -> usize {
        let mut acted = 0;
        loop {
            let next = {
                let mut state = self.lock();
                let due = state
                    .ahead
                    .front()
                    .is_some_and(|action| action.after_sensor_ns.is_none_or(|after| after < scene_ns));
                due.then(|| state.ahead.pop_front()).flatten()
            };
            let Some(next) = next else { return acted };
            // Замок отпущен: порт берёт замки приложения.
            let refused = match self.port.apply(RecordOrigin::Recorded, &next.action) {
                ActionOutcome::Applied => None,
                ActionOutcome::Refused { reason } | ActionOutcome::NotRepeatable { reason } => Some(reason),
            };
            acted += usize::from(refused.is_none());
            self.lock().done.push(RepeatedAction {
                kind: next.kind,
                scene_n: next.n,
                before_frame,
                refused,
            });
        }
    }

    fn lock(&self) -> MutexGuard<'_, HumanState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl HumanInput for SceneHuman {
    fn act_before(&self, upcoming: MaterialFrame) -> usize {
        self.act_until(upcoming.scene_ns, Some(upcoming.index))
    }
}
