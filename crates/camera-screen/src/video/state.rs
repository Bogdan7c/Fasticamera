//! Состояние режима `VIDEO` и `QuickTake` внутри [`crate::ScreenState`].

use shell_contract::clock::MonotonicNanos;
use video_contract::{RecordingState, VideoAssistantFlags};

use super::arming::PreviewArmingLedger;
use super::facts::VideoFacts;
use super::ledger::VideoCommandLedger;
use super::raw_scene::{RawSceneFacts, RawScenePhase};
use super::shutter_wish::ClippedShutterWish;
use crate::level_horizon::HorizonLevelTracker;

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
    /// Ручная выдержка человека, урезанная пределом кадра: возвращается, когда предел позволит (решение 19.12).
    pub(crate) clipped_shutter_wish: ClippedShutterWish,
    /// Слоты видео-помощников `VA6` (`MF / Zebra / Peaking`), не блокируемые `View Assist` и `ACEScct`.
    pub(crate) assistant_overlays: VideoAssistantFlags,
    /// Отправленные рекордеру команды затвора и ожидаемый старт (порог свежести снимков).
    pub(crate) commands: VideoCommandLedger,
    /// Какой взвод превью видео экран попросил у службы и ждёт ли исхода (D1, P2).
    pub(crate) preview_arming: PreviewArmingLedger,
    /// Дебаунс индикатора уровня в VIDEO Horizon и последние факты стабилизатора (владелец — `level_horizon`).
    pub(crate) horizon_level: HorizonLevelTracker,
    /// Когда принят последний снимок фактов: от этой метки экран досчитывает остаток разгона и полезной части сцены
    /// между снимками (десятые доли секунды разгона не должны зависеть от частоты снимков службы).
    pub(crate) facts_accepted_at: Option<MonotonicNanos>,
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
            clipped_shutter_wish: ClippedShutterWish::NothingClipped,
            assistant_overlays: VideoAssistantFlags::default(),
            commands: VideoCommandLedger::default(),
            preview_arming: PreviewArmingLedger::default(),
            horizon_level: HorizonLevelTracker::new(),
            facts_accepted_at: None,
        }
    }

    /// Принимает снимок фактов целиком и запоминает момент приёма (для досчёта времени сцены между снимками).
    pub(crate) fn accept_facts(&mut self, facts: VideoFacts, at: MonotonicNanos) {
        self.facts = facts;
        self.facts_accepted_at = Some(at);
    }

    /// Несут ли факты сцену: служба прислала факты идущей сцены ИЛИ кнопка записи взведена на сцену. Затвор здесь не
    /// виден, поэтому «идёт ли сцена сейчас» отвечает `ScreenState::raw_scene_in_progress`, а не этот метод.
    pub(crate) fn facts_describe_a_scene(&self) -> bool {
        self.facts.raw_scene.is_some() || self.facts.raw_scene_readiness.is_armed()
    }

    /// Факты идущей сцены на момент `now`: последний снимок службы, досчитанный от его приёма. `None` — сцена не идёт
    /// (или старт ещё не подтверждён фактами). На паузе время стоит; сам этап (разгон → полезная часть) меняет только
    /// служба новым снимком: досчёт не опускает остаток ниже нуля и этап не переключает.
    pub fn raw_scene_at(&self, now: MonotonicNanos) -> Option<RawSceneFacts> {
        let facts = self.facts.raw_scene?;
        let time_stands = matches!(self.facts.recording_state, RecordingState::Paused);
        let accepted_at = match self.facts_accepted_at {
            Some(at) if !time_stands => at,
            _ => return Some(facts),
        };
        // Часы не идут назад: кадр «из прошлого» не должен превратить остаток в огромное число.
        let elapsed_us = (now.as_nanos().saturating_sub(accepted_at.as_nanos()).max(0) / 1_000) as u64;
        Some(match facts.phase {
            RawScenePhase::WarmingUp { remaining_us } => RawSceneFacts {
                phase: RawScenePhase::WarmingUp {
                    remaining_us: remaining_us.saturating_sub(elapsed_us),
                },
                ..facts
            },
            RawScenePhase::Recording => RawSceneFacts {
                useful_remaining_us: facts.useful_remaining_us.saturating_sub(elapsed_us),
                ..facts
            },
        })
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

    /// Урезанная пределом кадра ручная выдержка человека (для диагностики и тестов).
    pub const fn clipped_shutter_wish(&self) -> ClippedShutterWish {
        self.clipped_shutter_wish
    }

    /// Человек сам выбрал выдержку (шкала, чип, `Auto`, долгий сброс): всё, что экран помнил об урезанном,
    /// устарело. `preset_180_locked` — выбран ли при этом чип `180°`.
    pub(crate) fn human_chose_shutter(&mut self, preset_180_locked: bool) {
        self.shutter_preset_180_locked = preset_180_locked;
        self.clipped_shutter_wish = ClippedShutterWish::NothingClipped;
    }

    /// Забывает урезанное желаемое без смены правила `180°` (смена режима съёмки, где выдержка общая).
    pub(crate) fn forget_clipped_shutter_wish(&mut self) {
        self.clipped_shutter_wish = ClippedShutterWish::NothingClipped;
    }

    /// Зарезервированные флаги видео-помощников (`VA6`).
    pub const fn assistant_overlays(&self) -> VideoAssistantFlags {
        self.assistant_overlays
    }

    /// Учёт взвода превью видео (для диагностики и тестов).
    pub const fn preview_arming(&self) -> PreviewArmingLedger {
        self.preview_arming
    }

    /// Дебаунс индикатора уровня в VIDEO Horizon (для виджета, диагностики и тестов).
    pub const fn horizon_level(&self) -> &HorizonLevelTracker {
        &self.horizon_level
    }

    /// Ждёт ли экран подтверждения старта записи от рекордера: затвор уже «запускается», а таймер ещё стоит.
    pub const fn is_start_pending(&self) -> bool {
        self.commands.is_start_pending()
    }

    pub(crate) fn start_local_timer(&mut self, at: MonotonicNanos) {
        self.local_started_at = Some(at);
        self.local_accumulated_us = 0;
        self.local_paused_at = None;
    }

    /// Ставит локальные часы на паузу. Если часы ещё не запускались (пауза нажата раньше подтверждения старта),
    /// пауза всё равно запоминается: по ней [`Self::displayed_duration_us`] знает, что время надо брать у рекордера.
    pub(crate) fn pause_local_timer(&mut self, at: MonotonicNanos) {
        if self.local_paused_at.is_some() {
            return;
        }
        if let Some(started) = self.local_started_at {
            let delta_ns = at.as_nanos().saturating_sub(started.as_nanos()) as u64;
            self.local_accumulated_us = self.local_accumulated_us.saturating_add(delta_ns / 1_000);
        }
        self.local_paused_at = Some(at);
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
            // Запись на паузе, а локальные часы так и не запускались (пауза нажата раньше подтверждения старта):
            // время берём у рекордера — он уже знает, сколько записано. Метка паузы есть только у живой записи
            // (стоп сбрасывает часы), поэтому остаток прошлого ролика в снимке сюда не попадает.
            (None, Some(_paused)) if matches!(self.facts.recording_state, RecordingState::Paused) => {
                return self.facts.recorded_duration_us;
            }
            // Часы экрана не идут (покой или старт ещё не подтверждён): показываем ноль, даже если в последнем
            // снимке осталась длительность прошлой записи.
            (None, _) => return 0,
        };
        self.facts.recorded_duration_us.max(local_us)
    }

    /// Внешнее состояние рекордера (для диагностики).
    pub const fn recorder_state(&self) -> &RecordingState {
        &self.facts.recording_state
    }
}
