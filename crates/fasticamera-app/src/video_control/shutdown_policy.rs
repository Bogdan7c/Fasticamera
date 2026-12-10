//! Что служба видеозаписи делает с командами, дошедшими до неё уже при выключении.
//!
//! Выключение просит поток доисполнить очередь и сохранить идущую запись. Но команды, которые НАЧИНАЮТ работу
//! (взвести превью, начать запись, снять фото), исполнять уже незачем: они держали бы поток минутами
//! (подтверждение рендера и камеры до 2–3 с на каждую) и могли бы открыть новый файл посреди закрытия. Остальные
//! команды (стоп, пауза, возобновление, снятие взвода, настройки) дёшевы и продолжают исполняться по порядку.

use camera_screen::{VideoCommandOutcome, VideoCommandProblem, VideoScreenIntent};

/// Отказ командам, которые начинают работу, пока служба выключается. `None` — команда исполняется как обычно.
pub(super) fn refusal_during_shutdown(intent: &VideoScreenIntent) -> Option<VideoCommandOutcome> {
    match intent {
        VideoScreenIntent::StartRecording(_)
        | VideoScreenIntent::ArmPreview(_)
        | VideoScreenIntent::CaptureVideoStill => Some(VideoCommandOutcome::Refused(VideoCommandProblem::ShuttingDown)),
        VideoScreenIntent::PauseRecording
        | VideoScreenIntent::ResumeRecording
        | VideoScreenIntent::StopRecording(_)
        | VideoScreenIntent::DisarmPreview
        | VideoScreenIntent::SetViewAssist(_)
        | VideoScreenIntent::SetTorch(_)
        | VideoScreenIntent::SetAssistantOverlays(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use camera_screen::VideoRecordingKind;
    use camera_screen::video::PreviewArmCause;
    use video_contract::VideoStopReason;

    use super::*;

    #[test]
    fn work_starting_commands_are_refused_and_stop_still_runs() {
        let shutting_down = Some(VideoCommandOutcome::Refused(VideoCommandProblem::ShuttingDown));
        for intent in [
            VideoScreenIntent::StartRecording(VideoRecordingKind::Standard),
            VideoScreenIntent::StartRecording(VideoRecordingKind::QuickTake),
            VideoScreenIntent::ArmPreview(PreviewArmCause::EnteredVideo),
            VideoScreenIntent::CaptureVideoStill,
        ] {
            assert_eq!(refusal_during_shutdown(&intent), shutting_down, "{intent:?}");
        }
        for intent in [
            VideoScreenIntent::StopRecording(VideoStopReason::UserStopped),
            VideoScreenIntent::PauseRecording,
            VideoScreenIntent::ResumeRecording,
            VideoScreenIntent::DisarmPreview,
        ] {
            assert_eq!(refusal_during_shutdown(&intent), None, "{intent:?}");
        }
    }
}
