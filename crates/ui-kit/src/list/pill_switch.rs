//! Механика переключателя-«пилюли»: состояние и анимированное положение ползунка.
//!
//! Физики нет: это [`SpringProgress`] из `ui-core` и пружина-токен `snappy` (как у нажатия кнопки).
//! Перелёт пружины гасится зажимом 0..1 (ползунок не выходит за дорожку); Reduce Motion (`MotionPreference::
//! Reduced`) здесь — не «пружина без перелёта», а прыжок: ползунок встаёт на место в том же кадре (решение
//! владельца сессии 16). Перетаскивание ползунка не поддерживается — переключает тап по строке.

use ui_core::time::{MonotonicNanos, MotionPreference};

use super::accessory::SwitchState;
use super::error::ListError;
use crate::environment::ElementEnvironment;
use crate::progress::{SpringProgress, SpringSource};
use crate::tokens::MotionToken;

/// Переключатель: объявленное состояние и положение ползунка во времени.
#[derive(Debug, Clone)]
pub struct PillSwitch {
    springs: SpringSource,
    motion: MotionPreference,
    state: SwitchState,
    /// 0 — ползунок слева (выключено), 1 — справа (включено).
    knob: SpringProgress,
}

impl PillSwitch {
    const KNOB_SPRING: MotionToken = MotionToken::Snappy;

    /// Переключатель в покое в состоянии `state` с момента `now`.
    pub fn new(
        state: SwitchState,
        environment: &ElementEnvironment<'_>,
        now: MonotonicNanos,
    ) -> Result<Self, ListError> {
        environment.tokens.validate()?;
        let springs = SpringSource::new(&environment.tokens.motion, environment.motion);
        let knob = SpringProgress::at_rest(state.knob_target(), springs.spring(Self::KNOB_SPRING)?, now)?;
        Ok(Self {
            springs,
            motion: environment.motion,
            state,
            knob,
        })
    }

    /// Объявленное (целевое) состояние.
    pub fn state(&self) -> SwitchState {
        self.state
    }

    /// Задать состояние (программно или после подтверждения владельцем значения). Событий не порождает.
    ///
    /// То же состояние — ничего не делает (идущая анимация не перезапускается). Иначе: при Reduce Motion
    /// ползунок прыгает на место сразу, иначе пружина едет к новой цели, унаследовав положение и скорость.
    pub fn set_state(&mut self, state: SwitchState, now: MonotonicNanos) -> Result<(), ListError> {
        if state == self.state {
            return Ok(());
        }
        self.state = state;
        let spring = self.springs.spring(Self::KNOB_SPRING)?;
        match self.motion {
            MotionPreference::Reduced => {
                self.knob = SpringProgress::at_rest(state.knob_target(), spring, now)?;
            }
            _ => self.knob.retarget(spring, state.knob_target(), now)?,
        }
        Ok(())
    }

    /// Положение ползунка в момент `now`, строго в 0..1. В покое — ровно 0 или 1 (без остатка пружины).
    pub fn knob_progress(&self, now: MonotonicNanos) -> f32 {
        if !self.knob.is_moving(now) {
            return self.knob.target() as f32;
        }
        self.knob.value(now).clamp(0.0, 1.0) as f32
    }

    /// Ползунок ещё едет: экрану нужен следующий кадр.
    pub fn is_animating(&self, now: MonotonicNanos) -> bool {
        self.knob.is_moving(now)
    }

    /// Reduce Motion включили или выключили на лету; действует на следующие переключения.
    pub fn set_motion(&mut self, motion: MotionPreference) {
        self.motion = motion;
        self.springs.set_motion(motion);
    }
}
