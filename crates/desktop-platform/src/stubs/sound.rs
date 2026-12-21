//! Звук затвора и записи видео: звуковой службы Android на ПК нет, команда честно отклоняется.

use shell_contract::commands::{CommandOutcome, PlatformCommand};
use shell_contract::still_media::ShutterSoundService;

use super::refusal::CommandRefusals;
use crate::run_journal::StubService;

const REASON: &str = "системных звуков затвора на ПК нет";

/// Заглушка `ShutterSoundService`: `Queued` и следом `PlatformCommandFailed` с причиной.
pub struct DesktopShutterSound {
    refusals: CommandRefusals,
}

impl DesktopShutterSound {
    pub fn new(refusals: CommandRefusals) -> Self {
        Self { refusals }
    }
}

impl ShutterSoundService for DesktopShutterSound {
    fn play_shutter_sound(&self) -> CommandOutcome {
        self.refusals.refuse(
            StubService::ShutterSound,
            "play_shutter_sound",
            "",
            PlatformCommand::PlayShutterSound,
            REASON,
        )
    }

    fn play_video_start_sound(&self) -> CommandOutcome {
        self.refusals.refuse(
            StubService::ShutterSound,
            "play_video_start_sound",
            "",
            PlatformCommand::PlayVideoStartSound,
            REASON,
        )
    }

    fn play_video_stop_sound(&self) -> CommandOutcome {
        self.refusals.refuse(
            StubService::ShutterSound,
            "play_video_stop_sound",
            "",
            PlatformCommand::PlayVideoStopSound,
            REASON,
        )
    }
}
