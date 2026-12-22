//! Действия человека из каталога сцены по порядку записи, каждое — с местом среди кадров материала.

use std::path::Path;

use frame_journal::input_reader::InputLine;
use frame_journal::record::InputCause;
use scene_inputs::{InputPlacement, PlacedInput, PlacementError, SceneInputs, SceneItem, SceneReadError, SceneStream};

use super::action::HumanAction;
use super::decode::action_of;

/// Одно действие сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledAction {
    /// Подать перед кадром основного потока с этим номером (водитель — перед первым кадром не меньше него).
    /// Равно числу кадров, если действие было после последнего кадра.
    pub before_frame: u64,
    /// Метка сенсора кадра, после которого действие случилось (`None` — раньше первого кадра).
    pub after_sensor_ns: Option<i64>,
    /// Сквозной номер записи в журнале сцены: порядок действий.
    pub n: u64,
    /// Имя вида (`metering_point`): по нему инструмент отключает действия.
    pub kind: &'static str,
    pub action: HumanAction,
}

/// Почему действия сцены не прочитались.
#[derive(Debug, thiserror::Error)]
pub enum SceneActionsError {
    #[error("сцена не читается: {0}")]
    Scene(#[from] SceneReadError),
    #[error("действия сцены не разместить среди кадров: {0}")]
    Placement(#[from] PlacementError),
}

/// Действия человека сцены в порядке сквозного номера `n`. Состояния (повторы начала файла, `settings_state`,
/// `white_held`) действиями не являются и в список не входят.
///
/// # Errors
/// [`SceneActionsError`]: сцены нет, она испорчена или в её журнале нет записей-входов.
pub fn scheduled_actions(scene_directory: &Path) -> Result<Vec<ScheduledAction>, SceneActionsError> {
    let inputs = SceneInputs::open(scene_directory)?;
    let placed = inputs.placed_inputs()?;
    let mut main_frames = Vec::new();
    for item in inputs.stream_timeline(SceneStream::Main)? {
        if let SceneItem::Frame(frame) = item? {
            main_frames.push(frame.passport.sensor_timestamp.as_nanos());
        }
    }
    Ok(schedule(&placed, &main_frames))
}

/// `main_frames` — метки кадров основного потока по возрастанию.
pub(super) fn schedule(placed: &[PlacedInput], main_frames: &[i64]) -> Vec<ScheduledAction> {
    placed
        .iter()
        .filter_map(|input| {
            let PlacedInput { line, placement } = input;
            if scene_inputs::cause_of(&line.input) != InputCause::Command {
                return None;
            }
            let action = action_of(&line.input)?;
            Some(scheduled(line, *placement, action, main_frames))
        })
        .collect()
}

fn scheduled(line: &InputLine, placement: InputPlacement, action: HumanAction, main_frames: &[i64]) -> ScheduledAction {
    let after_sensor_ns = match placement {
        InputPlacement::OnFrame { frame, .. } => Some(frame.sensor_timestamp.as_nanos()),
        InputPlacement::BeforeFirstFrame => None,
        InputPlacement::BetweenFrames { key, .. } | InputPlacement::FrameNotInScene { key, .. } => Some(key.sensor_ns),
    };
    // Действие действует с первого кадра, снятого позже того, который владелец успел обработать.
    let before_frame = after_sensor_ns.map_or(0, |after| {
        let processed = main_frames.partition_point(|frame| *frame <= after);
        u64::try_from(processed).unwrap_or(u64::MAX)
    });
    ScheduledAction {
        before_frame,
        after_sensor_ns,
        n: line.n,
        kind: action.kind_name(),
        action,
    }
}
