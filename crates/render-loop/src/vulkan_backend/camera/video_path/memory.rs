//! Память видеопути на уровне бэкенда: переживает пересоздание рисовальщика камеры (новая surface, смена
//! формата цели). Сессия показа пересоздаётся вместе с пайплайнами, и без этой памяти терялись бы взвод и
//! `View Assist` (дефект: режим ассистента пропадал после пересоздания).

use video_stabilization::VideoOrientationHint;

use crate::viewfinder::{VideoArmSpec, VideoProbeCommandKind, VideoProbeCommandOutcome, VideoViewAssistMode};

/// Что заново применить к новой сессии показа камеры.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VideoPathMemory {
    /// Последняя принятая спецификация взвода (`None` — путь снят).
    armed: Option<VideoArmSpec>,
    /// Последний принятый режим `View Assist`.
    view_assist: VideoViewAssistMode,
    /// Последняя принятая живая ориентация (`SetLiveOrientation`) поверх ориентации взвода: телефон мог повернуться
    /// после `Arm`, а новая сессия обязана подняться уже с актуальным «верхом» (в том числе принятым, но отложенным
    /// на время записи).
    live_orientation: Option<VideoOrientationHint>,
}

/// Что из команды нужно памяти (команда уходит в обработчик по значению).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RememberedCommand {
    /// Взвод с этой спецификацией.
    Arm(VideoArmSpec),
    /// Снятие взвода.
    Disarm,
    /// Режим ассистента.
    ViewAssist(VideoViewAssistMode),
    /// Живая ориентация телефона.
    LiveOrientation(VideoOrientationHint),
    /// Остальное память не меняет.
    Other(VideoProbeCommandKind),
}

impl VideoPathMemory {
    /// Учитывает команду, принятую сессией (`Applied`, а для ориентации ещё и `DeferredWhileRecording`: принятое, но
    /// отложенное значение тоже должно пережить пересоздание); отказ ничего не меняет.
    pub fn note(&mut self, command: RememberedCommand, outcome: &VideoProbeCommandOutcome) {
        let accepted = matches!(
            outcome,
            VideoProbeCommandOutcome::Applied | VideoProbeCommandOutcome::DeferredWhileRecording
        );
        if !accepted {
            return;
        }
        match command {
            RememberedCommand::Arm(spec) => {
                self.armed = Some(spec);
                // Новая спецификация несёт собственную актуальную ориентацию.
                self.live_orientation = None;
            }
            RememberedCommand::Disarm if *outcome == VideoProbeCommandOutcome::Applied => {
                self.armed = None;
                self.live_orientation = None;
            }
            RememberedCommand::ViewAssist(mode) if *outcome == VideoProbeCommandOutcome::Applied => {
                self.view_assist = mode;
            }
            RememberedCommand::LiveOrientation(orientation) => self.live_orientation = Some(orientation),
            RememberedCommand::Disarm | RememberedCommand::ViewAssist(_) | RememberedCommand::Other(_) => {}
        }
    }

    /// Спецификация взвода, которую надо восстановить: с последней принятой живой ориентацией.
    pub fn armed(&self) -> Option<VideoArmSpec> {
        let spec = self.armed?;
        Some(match self.live_orientation {
            Some(orientation) => spec.with_orientation_hint(orientation),
            None => spec,
        })
    }

    /// Режим `View Assist`, который надо восстановить.
    pub fn view_assist(&self) -> VideoViewAssistMode {
        self.view_assist
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_applied_commands_change_memory() {
        let mut memory = VideoPathMemory::default();
        memory.note(
            RememberedCommand::ViewAssist(VideoViewAssistMode::Rec709Preview),
            &VideoProbeCommandOutcome::Rejected {
                reason: "test".to_owned(),
            },
        );
        assert_eq!(memory.view_assist(), VideoViewAssistMode::FlatLog);
        memory.note(
            RememberedCommand::ViewAssist(VideoViewAssistMode::Rec709Preview),
            &VideoProbeCommandOutcome::Applied,
        );
        assert_eq!(memory.view_assist(), VideoViewAssistMode::Rec709Preview);
        memory.note(RememberedCommand::Disarm, &VideoProbeCommandOutcome::Applied);
        assert_eq!(memory.armed(), None);
        assert_eq!(
            memory.view_assist(),
            VideoViewAssistMode::Rec709Preview,
            "ассистент переживает снятие"
        );
    }
}
