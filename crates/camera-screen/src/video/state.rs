//! Состояние режима `VIDEO` и `QuickTake` внутри [`crate::ScreenState`].

use shell_contract::clock::MonotonicNanos;
use video_contract::{RecordingState, VideoAssistantFlags};

use super::facts::VideoFacts;

/// Текущая фаза жеста `QuickTake` из режима `PHOTO` (`A4`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum QuickTakePhase {
    /// QuickTake не активен.
    #[default]
    Inactive,
    /// Пользователь удерживает кнопку затвора в `PHOTO`; сдвиг вправо `drag_x_pt` ведёт к замку.
    HoldingTouch { started_at: MonotonicNanos, drag_x_pt: f64 },
    /// Пользователь удерживает кнопку громкости в `PHOTO` (до отпускания клавиши).
    HoldingVolumeKey { started_at: MonotonicNanos },
    /// Запись зафиксирована сдвигом на замок (`ShutterState::RecordingLocked`).
    Locked { started_at: MonotonicNanos },
}

impl QuickTakePhase {
    /// Идёт ли сейчас запись QuickTake (по удержанию или уже на замке).
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Inactive)
    }

    /// Показывается ли дорожка замка справа от затвора.
    pub const fn shows_lock_track(self) -> bool {
        matches!(self, Self::HoldingTouch { .. })
    }
}

/// Внутреннее состояние видео-экрана.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoScreenState {
    pub(crate) facts: VideoFacts,
    pub(crate) quicktake: QuickTakePhase,
    /// Локальные часы активной записи для плавного тика `00:00:00`, пока рекордер не прислал свежую телеметрию.
    pub(crate) local_started_at: Option<MonotonicNanos>,
    pub(crate) local_accumulated_us: u64,
    pub(crate) local_paused_at: Option<MonotonicNanos>,
    /// Выбрана ли ручная выдержка по правилу `180°` (автопересчёт при смене FPS по `A3`).
    pub(crate) shutter_preset_180_locked: bool,
    /// Слоты видео-помощников `VA6` (`MF / Zebra / Peaking`), не блокируемые `View Assist` и `ACEScct`.
    pub(crate) assistant_overlays: VideoAssistantFlags,
}

impl Default for VideoScreenState {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoScreenState {
    pub fn new() -> Self {
        Self {
            facts: VideoFacts::default(),
            quicktake: QuickTakePhase::Inactive,
            local_started_at: None,
            local_accumulated_us: 0,
            local_paused_at: None,
            shutter_preset_180_locked: false,
            assistant_overlays: VideoAssistantFlags::default(),
        }
    }

    pub fn facts(&self) -> &VideoFacts {
        &self.facts
    }

    pub const fn quicktake(&self) -> QuickTakePhase {
        self.quicktake
    }

    pub const fn shutter_preset_180_locked(&self) -> bool {
        self.shutter_preset_180_locked
    }

    /// Зарезервированные флаги видео-помощников (`VA6`).
    pub const fn assistant_overlays(&self) -> VideoAssistantFlags {
        self.assistant_overlays
    }

    pub(crate) fn start_local_timer(&mut self, at: MonotonicNanos) {
        self.local_started_at = Some(at);
        self.local_accumulated_us = 0;
        self.local_paused_at = None;
    }

    pub(crate) fn pause_local_timer(&mut self, at: MonotonicNanos) {
        if let Some(started) = self.local_started_at
            && self.local_paused_at.is_none()
        {
            let delta_ns = at.as_nanos().saturating_sub(started.as_nanos()) as u64;
            self.local_accumulated_us = self.local_accumulated_us.saturating_add(delta_ns / 1_000);
            self.local_paused_at = Some(at);
        }
    }

    pub(crate) fn resume_local_timer(&mut self, at: MonotonicNanos) {
        if self.local_paused_at.is_some() {
            self.local_started_at = Some(at);
            self.local_paused_at = None;
        }
    }

    pub(crate) fn reset_local_timer(&mut self) {
        self.local_started_at = None;
        self.local_accumulated_us = 0;
        self.local_paused_at = None;
    }

    /// Длительность активной записи для таймера `00:00:00`, мкс.
    pub fn displayed_duration_us(&self, now: MonotonicNanos) -> u64 {
        let local_us = match (self.local_started_at, self.local_paused_at) {
            (Some(_started), Some(_paused)) => self.local_accumulated_us,
            (Some(started), None) => {
                let delta_ns = now.as_nanos().saturating_sub(started.as_nanos()) as u64;
                self.local_accumulated_us.saturating_add(delta_ns / 1_000)
            }
            (None, _) => 0,
        };
        self.facts.recorded_duration_us.max(local_us)
    }

    /// Внешнее состояние рекордера (для диагностики).
    pub const fn recorder_state(&self) -> &RecordingState {
        &self.facts.recording_state
    }
}
