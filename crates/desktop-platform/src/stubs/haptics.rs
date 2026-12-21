//! Вибромотор: у ПК его нет, паттерн честно отвечает `Unsupported` (фича узнаёт, что отклика не будет).

use std::sync::{Mutex, PoisonError};

use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticRecordingMode, HapticsService};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Заглушка хаптики. Режим записи хранит (трейт его спрашивает), но вибрировать нечем.
pub struct DesktopHaptics {
    journal: RunJournal,
    mode: Mutex<HapticRecordingMode>,
}

impl DesktopHaptics {
    pub fn new(journal: RunJournal) -> Self {
        Self {
            journal,
            mode: Mutex::new(HapticRecordingMode::Normal),
        }
    }
}

impl HapticsService for DesktopHaptics {
    fn play(&self, pattern: HapticPattern) -> HapticOutcome {
        self.journal
            .record(StubService::Haptics, "play", pattern.name(), StubOutcome::Unsupported);
        HapticOutcome::Unsupported
    }

    // Методы по умолчанию переопределены: иначе обращения прошли бы мимо журнала.
    fn set_recording_mode(&self, mode: HapticRecordingMode) {
        let detail = match mode {
            HapticRecordingMode::Normal => "normal",
            HapticRecordingMode::RecordingActive => "recording_active",
        };
        self.journal.record(
            StubService::Haptics,
            "set_recording_mode",
            detail,
            StubOutcome::Accepted,
        );
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner) = mode;
    }

    fn recording_mode(&self) -> HapticRecordingMode {
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
