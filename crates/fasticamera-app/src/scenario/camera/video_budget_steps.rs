//! Подготовительные шаги сценария `video-budget` — всё, что нужно до записи, ТОЛЬКО через настоящие страницы и
//! кнопки экрана: стабилизация из плана (страница `Settings → Video › Stabilization`, а `Horizon` — карточка `STAB`
//! экрана VIDEO по живому формату) и `Dual-Cam` (кнопка панели).
//!
//! Формат (разрешение/частота/цвет) выбирает общий `FormatPopover` с целью из плана, вход в режим — `EnterVideoMode`.

use camera_screen::ScreenAction;
use video_contract::{DualCamToggle, StabilizationMode};

use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::{Cmds, Poll, SmokeStep, armed_spec_verdict, need_probe, need_ui};
use super::video_ui_smoke_steps_record::DUAL_CAM_MAX_FPS;
use super::video_ui_smoke_steps_settings::SettingsDriver;

/// Шаг: выставить стабилизацию плана теми же страницами и карточкой, что нажимает человек, и дождаться перевзведённого
/// пути. Порядок шагов `video-budget` — сначала формат (`FormatPopover`), потом этот шаг: доступность `Horizon` судится
/// по живому формату, который к этому моменту уже выставлен.
pub struct PlanStabilization {
    target: StabilizationMode,
    driver: SettingsDriver,
}

impl PlanStabilization {
    pub fn new(target: StabilizationMode) -> Self {
        Self {
            target,
            driver: SettingsDriver::stabilization(target),
        }
    }
}

impl SmokeStep for PlanStabilization {
    fn name(&self) -> &'static str {
        "plan_stabilization"
    }

    fn stage(&self) -> String {
        format!("операция {}", self.driver.position())
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.driver.poll(obs, cmds) {
            Err(reason) => return Poll::Fail(reason),
            Ok(false) => return Poll::Wait,
            Ok(true) => {}
        }
        let (ui, probe) = match (need_ui(obs), need_probe(obs)) {
            (Ok(ui), Ok(probe)) => (ui, probe),
            (Err(reason), _) | (_, Err(reason)) => return Poll::Fail(reason),
        };
        if ui.live.stabilization.mode != self.target {
            return Poll::Fail(format!(
                "стабилизация {:?} не принята: живые настройки показывают {:?}",
                self.target, ui.live.stabilization.mode
            ));
        }
        // Смена стабилизации перевзводит видеопуть: пишем только когда он снова взведён и живой.
        match armed_spec_verdict(probe, ui, obs.stream_fps) {
            Ok(()) if obs.shows_live => Poll::Done(format!(
                "стабилизация {:?} выставлена страницей настроек, путь взведён {:?}",
                self.target, probe.extent
            )),
            _ => Poll::Wait,
        }
    }
}

/// Что делает шаг `Dual-Cam`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualCamAim {
    /// Включить (перед записью).
    Enable,
    /// Выключить (после записи, чтобы не оставлять телефон в `Dual-Cam`).
    Disable,
}

/// Шаг: переключить `Dual-Cam` кнопкой панели и дождаться согласия экрана, настроек и видоискателя.
pub struct PlanDualCam {
    aim: DualCamAim,
    pressed: bool,
}

impl PlanDualCam {
    pub fn new(aim: DualCamAim) -> Self {
        Self { aim, pressed: false }
    }
}

impl SmokeStep for PlanDualCam {
    fn name(&self) -> &'static str {
        match self.aim {
            DualCamAim::Enable => "plan_dual_cam_on",
            DualCamAim::Disable => "plan_dual_cam_off",
        }
    }

    fn stage(&self) -> String {
        if self.pressed {
            "ждём переключения"
        } else {
            "нажатие"
        }
        .to_owned()
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        let ui = match need_ui(obs) {
            Ok(ui) => ui,
            Err(reason) => return Poll::Fail(reason),
        };
        let wanted = match self.aim {
            DualCamAim::Enable => DualCamToggle::On,
            DualCamAim::Disable => DualCamToggle::Off,
        };
        if !self.pressed {
            cmds.actions.push(ScreenAction::DualCamToggled(wanted));
            self.pressed = true;
            return Poll::Wait;
        }
        let toggled = ui.live.dual_cam.enabled == wanted && ui.pip.enabled == (wanted == DualCamToggle::On);
        if !(toggled && obs.shows_live) {
            return Poll::Wait;
        }
        match self.aim {
            DualCamAim::Enable if ui.pip.center_surface_fraction.is_none() => Poll::Wait,
            DualCamAim::Enable if ui.pill.effective_fps.as_u32() > DUAL_CAM_MAX_FPS => Poll::Fail(format!(
                "в Dual-Cam плашка обещает {:?} к/с (> {DUAL_CAM_MAX_FPS})",
                ui.pill.effective_fps
            )),
            DualCamAim::Enable => {
                Poll::Done("Dual-Cam включён: карточка PiP на экране, частота в пределах потолка".to_owned())
            }
            DualCamAim::Disable => Poll::Done("Dual-Cam выключен: карточки PiP нет".to_owned()),
        }
    }
}

#[cfg(test)]
#[path = "video_budget_steps_tests.rs"]
mod tests;
