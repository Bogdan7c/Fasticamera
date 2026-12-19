//! Действия сценария `video-budget`, которые меняют задний объектив посреди записи и возвращают его (sim-04c).
//!
//! Дорог у смены объектива две, и для потока кадров они разные:
//! * [`BudgetAction::LensTap`] — тап по кнопке `.6`, потом по `1`: соседняя камера не прогрета, поэтому движок закрывает
//!   одну камеру и открывает другую, поток кончается и начинается заново (как переворот);
//! * [`BudgetAction::LensPinch`] — щипок: пока пальцы на экране, движок держит соседнюю камеру тёплой и меняет их местами
//!   без остановки потока. Действие ждёт готовности тёплой камеры и проверяет, что обмен действительно был. В RAW-сцене
//!   на высокой частоте соседняя камера холодная ([`NeighbourCamera::Cold`]): тот же щипок обязан пройти без обмена.
//!
//! Зум `2×` (действие `zoom`) объектив не меняет: у этого телефона это кроп основного сенсора.

use std::time::Instant;

use camera_contract::ids::LensRole;
use camera_core::standby_status::StandbySlotState;
use camera_screen::ScreenAction;

use super::video_budget_actions::ActionPoll;
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::Cmds;
use super::video_ui_smoke_steps_record::FRONT_HOLD;
use super::zoom_plan::nearest_stop;
use crate::video_budget_config::BudgetAction;

/// Коэффициенты кнопок ленты: сверхширик и основная камера.
const ULTRA_WIDE_STOP: f32 = 0.6;
const MAIN_STOP: f32 = 1.0;
/// Масштаб щипка, уводящий с `1×` за кнопку `.6`: экран сам зажимает коэффициент в пределы шкалы.
const PINCH_TO_ULTRA_WIDE: f64 = 0.5;
/// Масштаб того же щипка, возвращающий на основную камеру: `1,2×`. Ровно на `1×` холодная основная не включится — движок
/// ждёт запаса 5 % (`zoom.switch_up_hysteresis`), чтобы камеры не мигали у границы.
const PINCH_BACK: f64 = 1.2;

/// Какой должна быть соседняя камера во время щипка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeighbourCamera {
    /// Движок греет её, смена — обменом.
    Warm,
    /// Греть её запрещено: смена — с закрытием и открытием камеры.
    Cold,
}

/// Какой дорогой меняется объектив.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Tap,
    Pinch,
}

/// Стадия действия.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Begin,
    /// Щипок начат: ждём, пока соседняя камера прогреется.
    WaitWarm,
    WaitUltraWide,
    /// На сверхширике с этого момента.
    Held {
        since: Instant,
    },
    WaitMain,
}

/// Исполнение смены объектива туда и обратно.
#[derive(Debug)]
pub struct LensRun {
    way: Way,
    neighbour: NeighbourCamera,
    phase: Phase,
    /// Счётчик обменов с тёплой камерой до действия.
    promotions_before: u64,
}

impl LensRun {
    /// `None` — действие объектив не меняет.
    pub fn for_action(action: BudgetAction, neighbour: NeighbourCamera) -> Option<Self> {
        let way = match action {
            BudgetAction::LensTap => Way::Tap,
            BudgetAction::LensPinch => Way::Pinch,
            _ => return None,
        };
        Some(Self {
            way,
            neighbour,
            phase: Phase::Begin,
            promotions_before: 0,
        })
    }

    /// Имя стадии для причины таймаута шага.
    pub fn phase_name(&self) -> &'static str {
        match self.phase {
            Phase::Begin => "Begin",
            Phase::WaitWarm => "WaitWarm",
            Phase::WaitUltraWide => "WaitUltraWide",
            Phase::Held { .. } => "Held",
            Phase::WaitMain => "WaitMain",
        }
    }

    /// Один опрос: объектив считается сменённым, когда движок завершил смену на нужной роли, а не по экрану.
    pub fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> ActionPoll {
        let role = obs.engine.standby.steady_role;
        let promotions = obs.engine.standby.standby_counters.promotions;
        match self.phase {
            Phase::Begin => {
                if role != Some(LensRole::Wide) {
                    return ActionPoll::Fail(format!(
                        "смена объектива начинается с основной камеры, а сейчас {role:?}"
                    ));
                }
                self.promotions_before = promotions;
                return match self.way {
                    Way::Tap => self.tap_stop(obs, cmds, ULTRA_WIDE_STOP, Phase::WaitUltraWide),
                    Way::Pinch => {
                        cmds.actions.push(ScreenAction::ZoomPinchBegan { at: obs.ts });
                        self.phase = Phase::WaitWarm;
                        ActionPoll::Running
                    }
                };
            }
            Phase::WaitWarm => {
                let neighbour_is_warm = obs
                    .engine
                    .standby
                    .slots
                    .iter()
                    .any(|slot| matches!(slot.state, StandbySlotState::Ready));
                if neighbour_is_warm || self.neighbour == NeighbourCamera::Cold {
                    cmds.actions.push(pinch(PINCH_TO_ULTRA_WIDE, obs));
                    self.phase = Phase::WaitUltraWide;
                }
            }
            Phase::WaitUltraWide => {
                if role == Some(LensRole::UltraWide) {
                    self.phase = Phase::Held { since: obs.now };
                }
            }
            Phase::Held { since } => {
                if obs.now.saturating_duration_since(since) >= FRONT_HOLD {
                    if self.way == Way::Tap {
                        return self.tap_stop(obs, cmds, MAIN_STOP, Phase::WaitMain);
                    }
                    cmds.actions.push(pinch(PINCH_BACK, obs));
                    self.phase = Phase::WaitMain;
                }
            }
            Phase::WaitMain => {
                if role == Some(LensRole::Wide) {
                    if self.way == Way::Pinch {
                        cmds.actions.push(ScreenAction::ZoomPinchEnded { at: obs.ts });
                    }
                    return self.verdict(promotions.saturating_sub(self.promotions_before));
                }
            }
        }
        ActionPoll::Running
    }

    /// Обе смены прошли; обмены с тёплой камерой говорят, той ли дорогой.
    fn verdict(&self, promotions: u64) -> ActionPoll {
        match (self.way, promotions) {
            (Way::Pinch, 0) if self.neighbour == NeighbourCamera::Cold => {
                ActionPoll::Done("сверхширик и обратно щипком: обе смены с переоткрытием камеры".to_owned())
            }
            (Way::Pinch, _) if self.neighbour == NeighbourCamera::Cold => ActionPoll::Fail(format!(
                "соседняя камера была тёплой (обменов {promotions}), хотя на этой частоте сцена её греть запрещает"
            )),
            (Way::Tap, 0) => ActionPoll::Done("сверхширик и обратно: обе смены с переоткрытием камеры".to_owned()),
            (Way::Tap, _) => ActionPoll::Done(format!("сверхширик и обратно; обменов с тёплой камерой {promotions}")),
            (Way::Pinch, 2..) => ActionPoll::Done(format!("сверхширик и обратно щипком, обменов {promotions}")),
            (Way::Pinch, _) => ActionPoll::Fail(format!(
                "щипок сменил объектив без тёплой камеры (обменов {promotions}, ждали 2): проверялась не та дорога"
            )),
        }
    }

    fn tap_stop(&mut self, obs: &TickObs, cmds: &mut Cmds, ratio: f32, next: Phase) -> ActionPoll {
        let Some((stop, _)) = obs
            .engine
            .catalog
            .back
            .as_ref()
            .and_then(|group| nearest_stop(group, ratio))
        else {
            return ActionPoll::Fail(format!("на ленте зума нет кнопки {ratio}×"));
        };
        cmds.actions.push(ScreenAction::ZoomStopTapped { stop, at: obs.ts });
        self.phase = next;
        ActionPoll::Running
    }
}

fn pinch(scale: f64, obs: &TickObs) -> ScreenAction {
    ScreenAction::ZoomPinchChanged { scale, at: obs.ts }
}

#[cfg(test)]
#[path = "video_budget_lens_tests.rs"]
mod tests;
