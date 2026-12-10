//! Вид состояния видеорекордера для снимка экрана: «пишет», «на паузе», «останавливается», «упал» — разными
//! значениями, а не одним признаком «пишет ли».
//!
//! Зачем: рекордер на паузе законно не пишет. Наблюдатель, у которого есть только признак «пишет», путает паузу
//! с обрывом записи (так сценарий `video-budget` провалился на первом же действии `pause_resume`).

use serde::Serialize;
use video_contract::RecordingState;

/// Фактическое состояние бэкенд-рекордера глазами наблюдателя (без причины отказа: она в плашке проблемы).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum VideoRecorderPhase {
    /// Запись не ведётся.
    Idle,
    /// Идёт активная запись.
    Recording,
    /// Запись поставлена на паузу (законно не пишет).
    Paused,
    /// Контейнер финализируется после стопа.
    Stopping,
    /// Запись завершилась отказом или аварийным сохранением.
    Failed,
}

impl VideoRecorderPhase {
    /// Вид состояния рекордера из контракта.
    pub fn of(state: &RecordingState) -> Self {
        match state {
            RecordingState::Idle => Self::Idle,
            RecordingState::Recording => Self::Recording,
            RecordingState::Paused => Self::Paused,
            RecordingState::Stopping => Self::Stopping,
            RecordingState::Failed(_) => Self::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_contract_state_maps_to_its_own_phase() {
        use video_contract::VideoStopReason;
        let cases = [
            (RecordingState::Idle, VideoRecorderPhase::Idle),
            (RecordingState::Recording, VideoRecorderPhase::Recording),
            (RecordingState::Paused, VideoRecorderPhase::Paused),
            (RecordingState::Stopping, VideoRecorderPhase::Stopping),
            (
                RecordingState::Failed(VideoStopReason::UserStopped),
                VideoRecorderPhase::Failed,
            ),
        ];
        for (state, phase) in cases {
            assert_eq!(VideoRecorderPhase::of(&state), phase);
        }
    }
}
