//! Факты стабилизатора для индикатора уровня в VIDEO Horizon: приём фактов и жизнь дебаунса.
//!
//! Состоянием владеет [`crate::level_horizon::HorizonLevelTracker`]; здесь только маршрутизация действий.
//!
//! # Инварианты
//! * Вне «VIDEO + Horizon» ([`crate::ScreenState::is_horizon_level_mode`]) факты не копятся: дебаунс сброшен, а
//!   пришедшее действие игнорируется (поведение вне Horizon прежнее — гравитационный уровень).
//! * Выход из режима, смена стабилизации и `None` в фактах сбрасывают дебаунс: возврат начинается с «ровно».
//! * Время идёт и без фактов: после каждого принятого действия удержание досчитывается по последним фактам и
//!   последней известной метке времени экрана (`last_time`), поэтому состояние не «зависает» между кадрами.

use shell_contract::clock::MonotonicNanos;

use super::Ctx;
use crate::level_horizon::VideoHorizonFacts;
use crate::outcome::ActionOutcome;

/// Пришли факты (или `None` — фактов больше нет) в момент `at`.
pub(super) fn on_facts_changed(
    ctx: &mut Ctx<'_>,
    facts: Option<VideoHorizonFacts>,
    at: MonotonicNanos,
) -> ActionOutcome {
    let config = ctx.config.horizon_level;
    match facts {
        Some(facts) if ctx.state.is_horizon_level_mode() => {
            ctx.state.video.horizon_level.observe(&facts, at, &config);
        }
        // Нет фактов или режим не тот: ничего не помним.
        _ => ctx.state.video.horizon_level.reset(),
    }
    ActionOutcome::Applied
}

/// После каждого принятого действия: вне режима — сбросить дебаунс, в режиме — продвинуть время.
pub(super) fn sync_after_action(ctx: &mut Ctx<'_>) {
    if ctx.state.is_horizon_level_mode() {
        let config = ctx.config.horizon_level;
        let now = ctx.state.last_time;
        ctx.state.video.horizon_level.advance(now, &config);
    } else if ctx.state.video.horizon_level.has_facts() {
        ctx.state.video.horizon_level.reset();
    }
}
